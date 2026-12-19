//! One-time links: how a browser tab gets the session token without the token ever being printed.
//!
//! `serve` (and `spine link`) print `http://127.0.0.1:PORT/#c=<code>`. The page posts the code to
//! `/api/pair` once and gets the session token back; the code is then spent. So a copy of the link
//! left behind in a process listing (the browser opener's argv) or in a log a harness saved is
//! worth nothing once the link has been opened, and an unopened one is worth nothing after
//! [`CODE_TTL`]. If someone else redeems a code first, the real tab is told the link was already
//! used, so a theft is loud, never silent.
//!
//! [`Links`] is the pure state machine (time is a parameter); [`Pairing`] is the shell around it
//! (randomness, the monotonic clock, the lock).

use crate::error::{Error, Result};
use crate::py::compare_digest;
use crate::sha256::digest;
use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long an unopened link stays redeemable.
pub const CODE_TTL: Duration = Duration::from_secs(10 * 60);

/// How many codes are remembered (issued, spent or expired); minting past this forgets the oldest.
pub const MAX_CODES: usize = 32;

/// A remembered code. Only its SHA-256 is kept, so the server never holds a redeemable code.
#[derive(Clone, Copy, Debug)]
struct Entry {
    digest: [u8; 32],
    minted: Instant,
    state: CodeState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodeState {
    Issued,
    Spent,
}

/// What redeeming a code did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Redemption {
    /// The code was live: it is now spent, and the caller hands out the token.
    Paired,
    /// Spent already, by this tab or another. Never redeemable again.
    AlreadyUsed,
    /// Issued, never redeemed, and older than [`CODE_TTL`].
    Expired,
    /// Never issued by this server, or forgotten (more than [`MAX_CODES`] newer codes).
    Unknown,
}

/// The codes a server has issued. Transitions: `mint` adds an `Issued` code; `redeem` moves a live
/// `Issued` code to `Spent` (the only path to [`Redemption::Paired`]); nothing moves a code back.
#[derive(Debug, Default)]
pub struct Links {
    entries: VecDeque<Entry>,
}

impl Links {
    pub fn new() -> Links {
        Links::default()
    }

    /// Remember a newly issued code, forgetting the oldest if [`MAX_CODES`] are remembered.
    pub fn mint(&mut self, code: &str, now: Instant) {
        if self.entries.len() == MAX_CODES {
            self.entries.pop_front();
        }
        self.entries.push_back(Entry {
            digest: digest(code.as_bytes()),
            minted: now,
            state: CodeState::Issued,
        });
    }

    /// Redeem `code` at `now`. Every remembered digest is compared in constant time.
    pub fn redeem(&mut self, code: &str, now: Instant) -> Redemption {
        let d = digest(code.as_bytes());
        let mut found = None;
        for (i, e) in self.entries.iter().enumerate() {
            if compare_digest(&e.digest, &d) {
                found = Some(i);
            }
        }
        let Some(e) = found.and_then(|i| self.entries.get_mut(i)) else {
            return Redemption::Unknown;
        };
        match e.state {
            CodeState::Spent => Redemption::AlreadyUsed,
            CodeState::Issued if now.saturating_duration_since(e.minted) >= CODE_TTL => {
                Redemption::Expired
            }
            CodeState::Issued => {
                e.state = CodeState::Spent;
                Redemption::Paired
            }
        }
    }
}

/// The link a person opens: the code rides in the fragment, which browsers never send.
pub fn one_time_link(base_url: &str, code: &str) -> String {
    format!("{base_url}/#c={code}")
}

/// The shell around [`Links`]: the session token, and the clock and randomness minting needs.
pub struct Pairing {
    token: String,
    links: Mutex<Links>,
}

impl Pairing {
    pub fn new(token: String) -> Pairing {
        Pairing {
            token,
            links: Mutex::new(Links::new()),
        }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// Issue a new code (see [`one_time_link`]).
    pub fn mint(&self) -> Result<String> {
        let code = random_urlsafe::<32>()?;
        self.lock()?.mint(&code, Instant::now());
        Ok(code)
    }

    /// Redeem a code; on [`Redemption::Paired`] the caller hands out [`Pairing::token`].
    pub fn redeem(&self, code: &str) -> Result<Redemption> {
        Ok(self.lock()?.redeem(code, Instant::now()))
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Links>> {
        self.links
            .lock()
            .map_err(|_| Error::invariant("one-time link table poisoned by a panic"))
    }
}

/// `N` random bytes from `/dev/urandom`, URL-safe base64 without padding (`secrets.token_urlsafe`).
pub fn random_urlsafe<const N: usize>() -> Result<String> {
    let mut bytes = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| Error::io_at(&e, Path::new("/dev/urandom")))?;
    Ok(spine_wire::base64(&bytes)
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    #[test]
    fn a_code_pairs_once() {
        let t = Instant::now();
        let mut l = Links::new();
        l.mint("a", t);
        assert_eq!(l.redeem("a", t), Redemption::Paired);
        assert_eq!(l.redeem("a", t), Redemption::AlreadyUsed);
        assert_eq!(l.redeem("b", t), Redemption::Unknown);
    }

    #[test]
    fn an_unopened_code_expires() {
        let t = Instant::now();
        let mut l = Links::new();
        l.mint("a", t);
        l.mint("b", t);
        assert_eq!(l.redeem("a", t + CODE_TTL - MIN), Redemption::Paired);
        assert_eq!(l.redeem("b", t + CODE_TTL), Redemption::Expired);
        // A spent code says so even after its TTL.
        assert_eq!(l.redeem("a", t + 10 * CODE_TTL), Redemption::AlreadyUsed);
    }

    #[test]
    fn the_oldest_code_is_forgotten_past_the_cap() {
        let t = Instant::now();
        let mut l = Links::new();
        for i in 0..=MAX_CODES {
            l.mint(&format!("c{i}"), t);
        }
        assert_eq!(l.redeem("c0", t), Redemption::Unknown);
        assert_eq!(l.redeem("c1", t), Redemption::Paired);
        assert_eq!(l.redeem(&format!("c{MAX_CODES}"), t), Redemption::Paired);
    }

    /// splitmix64: a seeded PRNG, so a failure names the seed that reproduces it.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// Random mint/redeem/advance sequences against an obviously correct model: a code pairs only
    /// if it was minted, is among the newest `MAX_CODES` mints, is younger than the TTL and has
    /// never paired; and every other answer is the specific reason it didn't.
    #[test]
    fn matches_the_model_on_random_schedules() {
        for seed in 0..500u64 {
            let mut rng = Rng(seed);
            let mut now = Instant::now();
            let mut links = Links::new();
            // The model: every mint ever, in order: (code, minted, paired).
            let mut minted: Vec<(String, Instant, bool)> = Vec::new();
            for step in 0..200 {
                match rng.below(10) {
                    0..=2 => {
                        let code = format!("k{}", minted.len());
                        links.mint(&code, now);
                        minted.push((code, now, false));
                    }
                    3..=7 => {
                        // Mostly codes we issued, sometimes one we never did.
                        let n = minted.len() as u64 + 2;
                        let pick = rng.below(n) as usize;
                        let code = minted
                            .get(pick)
                            .map_or_else(|| format!("never{pick}"), |m| m.0.clone());
                        let got = links.redeem(&code, now);
                        let remembered = minted.len().saturating_sub(MAX_CODES);
                        let want = match minted.iter().position(|m| m.0 == code) {
                            Some(i) if i < remembered => Redemption::Unknown,
                            None => Redemption::Unknown,
                            Some(i) if minted[i].2 => Redemption::AlreadyUsed,
                            Some(i) if now.duration_since(minted[i].1) >= CODE_TTL => {
                                Redemption::Expired
                            }
                            Some(i) => {
                                minted[i].2 = true;
                                Redemption::Paired
                            }
                        };
                        assert_eq!(got, want, "seed {seed} step {step} code {code}");
                    }
                    _ => now += Duration::from_secs(rng.below(4 * 60)),
                }
            }
        }
    }
}
