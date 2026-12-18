//! The server's runtime: snapshots for the browser, SSE fan-out, the watch loop that notices
//! changes made by other processes (the CLI), and Rex nudges.

use crate::WAITER_FRESH_SECS;
use crate::clock::Clock;
use crate::error::{Error, Result, report};
use crate::fsx::file_key;
use crate::notes::read_notes;
use crate::paths::Paths;
use crate::proc::spawn_thread;
use crate::py::shlex_quote;
use crate::rex::{Nudger, format_rex_nudge};
use crate::status::{StatusWriter, current_program_status};
use crate::store::{Store, ledger_status, lock};
use serde_json::{Map, Value};
use spine_core::{Actor, Outcome, lease_expired};
use spine_wire::pyjson::{DumpOptions, dumps};
use spine_wire::view;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// Number of `wait` heartbeats written within the last [`WAITER_FRESH_SECS`].
pub fn fresh_waiters(paths: &Paths, now_wall: f64) -> Result<usize> {
    if !paths.waiters.is_dir() {
        return Ok(0);
    }
    let entries = fs::read_dir(&paths.waiters).map_err(|e| Error::io_at(&e, &paths.waiters))?;
    let mut n = 0;
    for entry in entries {
        let entry = entry.map_err(|e| Error::io_at(&e, &paths.waiters))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // `Path.suffix == ".json"`: the last dot, not leading, not trailing.
        let is_json = match name.rfind('.') {
            Some(i) if i > 0 && i + 1 < name.len() => &name[i..] == ".json",
            Some(_) | None => false,
        };
        if !is_json {
            continue;
        }
        let path = entry.path();
        match fs::metadata(&path) {
            Ok(m) => {
                use std::os::unix::fs::MetadataExt;
                let mtime = m.mtime() as f64 + m.mtime_nsec() as f64 / 1e9;
                if now_wall - mtime <= WAITER_FRESH_SECS {
                    n += 1;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io_at(&e, &path)),
        }
    }
    Ok(n)
}

/// A claim whose lease has lapsed: `(seq, claimed_at, kind, ref)`.
pub type Lapsed = (u64, String, String, Option<String>);

type FileSig = Option<(u64, u64, i128)>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Signature {
    log: FileSig,
    ledger: FileSig,
    notes: FileSig,
    waiters: usize,
    lapsed: Vec<Lapsed>,
}

/// The status writer the server owns (its own terminal).
pub type TerminalStatus = StatusWriter<Box<dyn Write + Send>>;

pub struct Runtime {
    pub paths: Paths,
    pub store: Store,
    pub rex: Option<Arc<dyn Nudger>>,
    pub status: Option<Arc<TerminalStatus>>,
    pub clock: Arc<dyn Clock>,
    /// The `spine` executable, as nudges and the UI tell the agent to run it.
    pub program: String,
    clients: Mutex<Vec<(u64, SyncSender<String>)>>,
    /// Held from taking a snapshot until it is queued to every client, so broadcasts are
    /// delivered in the order their snapshots were taken (a stale one never lands last).
    broadcasting: Mutex<()>,
    next_client: AtomicU64,
    stop: AtomicBool,
    last_sig: Mutex<Option<Signature>>,
    /// `(seq, claimed_at)` already re-nudged, so each lapse nudges once.
    lapse_nudged: Mutex<HashSet<(u64, String)>>,
}

impl Runtime {
    pub fn new(
        paths: Paths,
        rex: Option<Arc<dyn Nudger>>,
        status: Option<Arc<TerminalStatus>>,
        clock: Arc<dyn Clock>,
        program: String,
    ) -> Runtime {
        Runtime {
            store: Store::new(paths.clone()),
            paths,
            rex,
            status,
            clock,
            program,
            clients: Mutex::new(Vec::new()),
            broadcasting: Mutex::new(()),
            next_client: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            last_sig: Mutex::new(None),
            lapse_nudged: Mutex::new(HashSet::new()),
        }
    }

    // -- snapshot -----------------------------------------------------------

    /// What the browser renders. A corrupt log is reported in `error`, not raised.
    pub fn snapshot(&self) -> Result<Value> {
        let mut body = Map::new();
        let loaded = self.store.load().and_then(|(lines, state)| {
            let ledger = ledger_status(&self.paths, &lines, &state)?;
            Ok((state, ledger))
        });
        match loaded {
            Ok((state, ledger)) => {
                let now = self.clock.now();
                body.insert("state".into(), view(&state, Some(&now)));
                body.insert("ledger".into(), ledger.to_json(&self.paths));
                body.insert("error".into(), Value::Null);
            }
            Err(e) if e.is_corrupt() => {
                body.insert("state".into(), Value::Null);
                body.insert("ledger".into(), Value::Null);
                body.insert("error".into(), Value::from(e.message()));
            }
            Err(e) => return Err(e),
        }
        body.insert("notes".into(), Value::Object(read_notes(&self.paths)?));
        let mut bridge = Map::new();
        bridge.insert(
            "waiters".into(),
            Value::from(fresh_waiters(&self.paths, self.clock.wall_secs())?),
        );
        bridge.insert("rex".into(), Value::from(self.rex.is_some()));
        body.insert("bridge".into(), Value::Object(bridge));
        let mut paths = Map::new();
        paths.insert(
            "log".into(),
            Value::from(self.paths.log.to_string_lossy().into_owned()),
        );
        paths.insert(
            "ledger".into(),
            Value::from(self.paths.ledger.to_string_lossy().into_owned()),
        );
        paths.insert(
            "inbox_cmd".into(),
            Value::from(format!(
                "{} inbox {} --claim",
                shlex_quote(&self.program),
                self.paths.cli_args()
            )),
        );
        body.insert("paths".into(), Value::Object(paths));
        Ok(Value::Object(body))
    }

    fn signature(&self) -> Result<Signature> {
        Ok(Signature {
            log: file_key(&self.paths.log)?,
            ledger: file_key(&self.paths.ledger)?,
            notes: file_key(&self.paths.notes)?,
            waiters: fresh_waiters(&self.paths, self.clock.wall_secs())?,
            lapsed: self.lapsed()?,
        })
    }

    /// Claims whose lease has lapsed right now. A corrupt log is reported by `snapshot`, not here.
    fn lapsed(&self) -> Result<Vec<Lapsed>> {
        let state = match self.store.load() {
            Ok((_, s)) => s,
            Err(e) if e.is_corrupt() => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let now = self.clock.now();
        Ok(state
            .messages
            .iter()
            .filter(|m| lease_expired(&state, m, &now))
            .map(|m| {
                (
                    m.seq,
                    m.claim
                        .as_ref()
                        .map(|c| c.at.iso.clone())
                        .unwrap_or_default(),
                    m.kind.as_str().to_string(),
                    m.ref_.map(|r| r.to_string()),
                )
            })
            .collect())
    }

    // -- SSE ----------------------------------------------------------------

    /// A new SSE client: an id (for [`unregister`](Runtime::unregister)) and its queue.
    pub fn register(&self) -> Result<(u64, Receiver<String>)> {
        let (tx, rx) = sync_channel(16);
        let id = self.next_client.fetch_add(1, Ordering::Relaxed);
        lock(&self.clients)?.push((id, tx));
        Ok((id, rx))
    }

    pub fn unregister(&self, id: u64) -> Result<()> {
        lock(&self.clients)?.retain(|(i, _)| *i != id);
        Ok(())
    }

    /// Push a fresh snapshot to every client. A slow client (full queue) is dropped.
    ///
    /// Lock order: `broadcasting`, then the store's cache and flock (inside `snapshot`), then
    /// `clients`. Nothing takes `broadcasting` while holding any of those.
    pub fn broadcast(&self) -> Result<()> {
        let _serial = lock(&self.broadcasting)?;
        let msg = format!(
            "data: {}\n\n",
            dumps(&self.snapshot()?, &DumpOptions::DEFAULT)
        );
        let mut clients = lock(&self.clients)?;
        clients.retain(|(_, tx)| match tx.try_send(msg.clone()) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => false,
        });
        Ok(())
    }

    /// Ask [`watch`](Runtime::watch) to return.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Push updates when the CLI (another process) changes the log, ledger, notes, or waiters.
    /// Returns on [`stop`](Runtime::stop), or with the first error the reference would not catch.
    pub fn watch(&self) -> Result<()> {
        loop {
            thread::sleep(Duration::from_millis(250));
            if self.stopped() {
                return Ok(());
            }
            self.tick()?;
        }
    }

    /// One watch iteration: if anything changed, re-nudge lapsed claims, broadcast, and update
    /// the terminal status.
    pub fn tick(&self) -> Result<()> {
        let sig = self.signature()?;
        {
            let mut last = lock(&self.last_sig)?;
            if last.as_ref() == Some(&sig) {
                return Ok(());
            }
            *last = Some(sig.clone());
        }
        self.nudge_lapsed(&sig.lapsed)?;
        self.broadcast()?;
        if let Some(status) = &self.status {
            status.update(Some(&current_program_status(
                &self.store,
                self.clock.as_ref(),
            )?))?;
        }
        Ok(())
    }

    /// Re-nudge once per lapsed claim, only when no `wait` listener will pick it up itself.
    pub fn nudge_lapsed(&self, lapsed: &[Lapsed]) -> Result<()> {
        let mut done = lock(&self.lapse_nudged)?;
        let fresh: Vec<&Lapsed> = lapsed
            .iter()
            .filter(|x| !done.contains(&(x.0, x.1.clone())))
            .collect();
        let Some(rex) = &self.rex else {
            return Ok(());
        };
        if fresh.is_empty() || fresh_waiters(&self.paths, self.clock.wall_secs())? > 0 {
            return Ok(());
        }
        for (seq, claimed_at, kind, ref_) in fresh {
            let line = format_rex_nudge(
                *seq,
                kind,
                ref_.as_deref(),
                &self.paths,
                true,
                &self.program,
            );
            let rex = Arc::clone(rex);
            // Like a failed nudge: reported, not raised; not marked done, so a later tick retries.
            match spawn_thread("spine-nudge", move || rex.send(&line)) {
                Ok(_) => {
                    done.insert((*seq, claimed_at.clone()));
                }
                Err(e) => report(&format!("[spine] rex nudge failed: {}\n", e.message())),
            }
        }
        Ok(())
    }

    // -- commands -----------------------------------------------------------

    /// Apply a browser command; nudge the agent's pane when nothing is waiting; broadcast.
    pub fn user_command(&self, raw: Option<&Value>) -> Result<Outcome> {
        let (_, out) = self.store.transact(Actor::User, raw, &self.clock.now())?;
        if let Some(rex) = &self.rex {
            if !out.wake_seqs.is_empty() && fresh_waiters(&self.paths, self.clock.wall_secs())? == 0
            {
                let (_, state) = self.store.load()?;
                for seq in &out.wake_seqs {
                    let Some(m) = state.message(*seq) else {
                        return Err(Error::invariant(format!(
                            "woken message {seq} is in the state"
                        )));
                    };
                    let ref_ = m.ref_.map(|r| r.to_string());
                    let line = format_rex_nudge(
                        *seq,
                        m.kind.as_str(),
                        ref_.as_deref(),
                        &self.paths,
                        false,
                        &self.program,
                    );
                    let rex = Arc::clone(rex);
                    // The command is committed: a nudge that can't start is reported like any
                    // failed nudge (the UI keeps showing the message as pending), not raised.
                    if let Err(e) = spawn_thread("spine-nudge", move || rex.send(&line)) {
                        report(&format!("[spine] rex nudge failed: {}\n", e.message()));
                    }
                }
            }
        }
        self.broadcast()?;
        Ok(out)
    }
}
