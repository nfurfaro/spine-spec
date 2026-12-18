//! The store: the only writer of the log. Every transaction is read-replay-append under an
//! exclusive `flock`, so concurrent processes (the server and the CLI) serialize.

use crate::error::{Error, Result};
use crate::fsx::{FileLock, append_log_line, file_key, read_log_lines, read_text};
use crate::paths::{Paths, exists};
use serde_json::{Map, Value};
use spine_core::{Actor, Outcome, State, Timestamp, apply};
use spine_wire::{
    LedgerFormat, Replayer, Schema, encode_entry, make_entry, parse_command_opt, render_ledger,
    replay,
};
use std::sync::{Mutex, MutexGuard};

type Key = Option<(u64, u64, i128)>;

#[derive(Clone, Debug)]
struct Cache {
    key: Key,
    lines: Vec<String>,
    state: State,
}

/// Replays the log (cached by file identity) and runs flock-guarded transactions.
#[derive(Debug)]
pub struct Store {
    pub paths: Paths,
    cache: Mutex<Option<Cache>>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    m.lock()
        .map_err(|_| Error::invariant("a shell mutex was poisoned by a panicking thread"))
}

impl Store {
    pub fn new(paths: Paths) -> Store {
        Store {
            paths,
            cache: Mutex::new(None),
        }
    }

    fn load_unlocked(&self, cache: &mut Option<Cache>) -> Result<(Vec<String>, State)> {
        let key = file_key(&self.paths.log)?;
        if let Some(c) = cache.as_ref() {
            if c.key == key {
                return Ok((c.lines.clone(), c.state.clone()));
            }
        }
        let lines = read_log_lines(&self.paths.log)?;
        let state = replay(&lines)?;
        *cache = Some(Cache {
            key,
            lines: lines.clone(),
            state: state.clone(),
        });
        Ok((lines, state))
    }

    /// The log's lines and the replayed state.
    pub fn load(&self) -> Result<(Vec<String>, State)> {
        let mut cache = lock(&self.cache)?;
        let _flock = FileLock::acquire(&self.paths)?;
        self.load_unlocked(&mut cache)
    }

    /// Parse (before taking any lock), apply, and append one command. A duplicate
    /// `client_msg_id` changes nothing and writes nothing.
    pub fn transact(
        &self,
        actor: Actor,
        raw: Option<&Value>,
        now: &Timestamp,
    ) -> Result<(State, Outcome)> {
        let cmd = parse_command_opt(raw, actor, Schema::CURRENT)?;
        let raw = raw.unwrap_or(&Value::Null);
        let mut cache = lock(&self.cache)?;
        let _flock = FileLock::acquire(&self.paths)?;
        let (mut lines, state) = self.load_unlocked(&mut cache)?;
        let (next, out) = apply(&state, &cmd, now)?;
        if out.duplicate {
            return Ok((state, out));
        }
        let entry = make_entry(lines.len() as u64 + 1, actor, raw, now, &out);
        let line = encode_entry(&entry);
        append_log_line(&self.paths.log, &line)?;
        // The command is committed from here on: failing now would report a durable write as
        // lost (and a retry without `client_msg_id` would apply it twice). If the log's key
        // can't be read, drop the cache so the next load replays from disk.
        lines.push(line);
        *cache = key_after_append(&self.paths.log).ok().map(|key| Cache {
            key,
            lines,
            state: next.clone(),
        });
        Ok((next, out))
    }
}

#[cfg(test)]
thread_local! {
    /// Test fault: the next post-append `file_key` fails.
    static FAIL_KEY_AFTER_APPEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn key_after_append(log: &std::path::Path) -> Result<Key> {
    #[cfg(test)]
    if FAIL_KEY_AFTER_APPEND.with(|f| f.replace(false)) {
        return Err(Error::uncaught("OSError", "[Errno 5] injected fault"));
    }
    file_key(log)
}

/// How `ledger.md` compares with renders of the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LedgerStatus {
    /// No ledger file.
    Missing,
    /// Equals the current render.
    InSync,
    /// Equals the render of an earlier log prefix (this many entries), so overwriting loses nothing.
    Stale(u64),
    /// Matches no prefix: it holds hand edits or predates spine, and must be imported first.
    Foreign,
}

impl LedgerStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            LedgerStatus::Missing => "missing",
            LedgerStatus::InSync => "in_sync",
            LedgerStatus::Stale(_) => "stale",
            LedgerStatus::Foreign => "foreign",
        }
    }

    /// `{"status": ..., "path": ..., ["matches_entry": n]}`.
    pub fn to_json(&self, paths: &Paths) -> Value {
        let mut m = Map::new();
        m.insert("status".into(), Value::from(self.as_str()));
        m.insert(
            "path".into(),
            Value::from(paths.ledger.to_string_lossy().into_owned()),
        );
        if let LedgerStatus::Stale(n) = self {
            m.insert("matches_entry".into(), Value::from(*n));
        }
        Value::Object(m)
    }
}

/// Compare `ledger.md` with renders of the log (current, then every prefix from empty).
pub fn ledger_status(paths: &Paths, lines: &[String], state: &State) -> Result<LedgerStatus> {
    let log_name = paths.log_name();
    let current = render_ledger(state, &log_name, LedgerFormat::CURRENT);
    if !exists(&paths.ledger) {
        return Ok(LedgerStatus::Missing);
    }
    let on_disk = read_text(&paths.ledger)?;
    if on_disk == current {
        return Ok(LedgerStatus::InSync);
    }
    // A ledger written by the format-1 renderer (before the spec/impl split) is just as stale.
    let rendered_by = |st: &State| {
        on_disk == render_ledger(st, &log_name, LedgerFormat::CURRENT)
            || on_disk == render_ledger(st, &log_name, LedgerFormat::V1)
    };
    let mut r = Replayer::new();
    if rendered_by(r.state()) {
        return Ok(LedgerStatus::Stale(0));
    }
    for (n, line) in lines.iter().enumerate() {
        r.push_line(line)?;
        if rendered_by(r.state()) {
            return Ok(LedgerStatus::Stale(n as u64 + 1));
        }
    }
    Ok(LedgerStatus::Foreign)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_committed_append_is_reported_even_if_the_key_cannot_be_read() {
        let root = std::env::temp_dir().join(format!("spine-store-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let store = Store::new(Paths::new(&root, None).unwrap());
        let now = spine_wire::parse_timestamp("2026-01-01T00:00:00+00:00").unwrap();
        let cmd = serde_json::json!({
            "type": "set_draft",
            "title": "t",
            "boundary": {"state": "s", "events": "e", "effects": "f", "outside": "o"},
            "properties": [{"text": "p"}],
        });
        FAIL_KEY_AFTER_APPEND.with(|f| f.set(true));
        let res = store.transact(Actor::Agent, Some(&cmd), &now);
        assert!(res.is_ok(), "committed command reported as failed: {res:?}");
        assert!(
            lock(&store.cache).unwrap().is_none(),
            "cache must be invalidated"
        );
        let (lines, state) = store.load().unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(state.title, "t");
        let _ = std::fs::remove_dir_all(&root);
    }
}
