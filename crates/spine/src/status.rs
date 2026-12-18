//! Terminal program status (OSC 7501): this session's record, written to the server's own
//! terminal only when it changes. Plain terminal output, not a Rex call: a terminal without OSC
//! 7501 ignores it. The record has its own id (`spine` or `spine/<name>`) so it never replaces the
//! terminal's root record.

use crate::clock::Clock;
use crate::error::Result;
use crate::paths::Paths;
use crate::sha256::hexdigest;
use crate::store::{Store, lock};
use spine_core::{ProgramState, ProgramStatus, program_status};
use spine_wire::encode_osc7501;
use std::io::Write;
use std::sync::Mutex;

/// `spine` or `spine/<name>`. OSC 7501 id segments hold 32 characters and `--name` allows 40, so
/// a longer name keeps a readable prefix plus a hash that keeps names distinct.
pub fn status_record_id(name: Option<&str>) -> String {
    match name {
        None | Some("") => "spine".to_string(),
        Some(n) if n.chars().count() <= 32 => format!("spine/{n}"),
        Some(n) => {
            let prefix: String = n.chars().take(23).collect();
            let hash = hexdigest(n.as_bytes());
            format!("spine/{prefix}-{}", hash.get(..8).unwrap_or(&hash))
        }
    }
}

/// The status to show now: who has the next move, or an error if the log can't be replayed.
/// Errors other than a corrupt log propagate (as in the reference).
pub fn current_program_status(store: &Store, clock: &dyn Clock) -> Result<ProgramStatus> {
    match store.load() {
        Ok((_, state)) => Ok(program_status(&state, &clock.now())),
        Err(e) if e.is_corrupt() => Ok(ProgramStatus {
            state: ProgramState::Error,
            title: "Spine".to_string(),
            msg: format!("The spec log can't be replayed: {}", e.message()),
        }),
        Err(e) => Err(e),
    }
}

struct Inner<W> {
    stream: W,
    last: Option<String>,
    closed: bool,
}

/// Writes OSC 7501 records to `W`, deduplicated; [`close`](StatusWriter::close) clears the record
/// and refuses later writes; a write error disables the writer instead of raising.
pub struct StatusWriter<W: Write + Send> {
    pub record_id: String,
    inner: Mutex<Inner<W>>,
}

impl<W: Write + Send> StatusWriter<W> {
    /// Fails at startup, not in the watch thread, if the record id is illegal.
    pub fn new(stream: W, paths: &Paths) -> Result<StatusWriter<W>> {
        let record_id = status_record_id(paths.name.as_deref());
        encode_osc7501(None, &record_id)?;
        Ok(StatusWriter {
            record_id,
            inner: Mutex::new(Inner {
                stream,
                last: None,
                closed: false,
            }),
        })
    }

    /// Show `status` (`None` clears the record).
    pub fn update(&self, status: Option<&ProgramStatus>) -> Result<()> {
        let seq = encode_osc7501(status, &self.record_id)?;
        self.write(seq, false)
    }

    /// Clear the record and refuse later writes, so a watch tick racing shutdown can't re-post it
    /// (a `done` record would otherwise outlive the process).
    pub fn close(&self) -> Result<()> {
        let seq = encode_osc7501(None, &self.record_id)?;
        self.write(seq, true)
    }

    fn write(&self, seq: String, close: bool) -> Result<()> {
        let mut g = lock(&self.inner)?;
        if g.closed || g.last.as_deref() == Some(seq.as_str()) {
            g.closed = g.closed || close;
            return Ok(());
        }
        g.closed = close;
        let res = g
            .stream
            .write_all(seq.as_bytes())
            .and_then(|()| g.stream.flush());
        g.last = Some(seq);
        if let Err(e) = res {
            // The terminal went away (closed pane, broken pipe). Status is display-only, so stop
            // writing it rather than kill the watch thread that also drives the browser and nudges.
            g.closed = true;
            let (_, msg) = crate::error::py_os_error(&e);
            let _ = std::io::stderr()
                .write_all(format!("[spine] terminal status disabled: {msg}\n").as_bytes());
        }
        Ok(())
    }

    /// The stream, for inspection (tests).
    pub fn with_stream<R>(&self, f: impl FnOnce(&W) -> R) -> Result<R> {
        let g = lock(&self.inner)?;
        Ok(f(&g.stream))
    }
}
