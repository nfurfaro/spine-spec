//! The channel `spine link` uses to ask a running server for a new one-time link: a Unix socket,
//! `link.sock`, in the runtime directory. That directory is 0700, owned by the user and opened
//! without following symlinks ([`Paths::ensure_runtime`]), so only this user can reach the socket;
//! no secret is written to disk for it.
//!
//! The protocol is one line each way: the client connects and reads one JSON object,
//! `{"url": "http://127.0.0.1:PORT/#c=..."}` (or `{"error": "..."}`), and the server closes.
//!
//! The socket is bound and connected relative to the opened runtime directory (by `fchdir`), so a
//! deep repository path can't exceed `sun_path`'s ~104-byte limit and nothing is resolved through
//! a symlink. `fchdir` is process-wide: call [`bind`] and [`request`] only while the process has
//! no other thread (`serve` binds before it starts any; `link` is single-threaded).

use crate::error::{Error, Result, report};
use crate::pair::{Pairing, one_time_link};
use crate::paths::{LINK_SOCK, Paths};
use rustix::fs::{AtFlags, Mode, OFlags};
use rustix::io::Errno;
use serde_json::{Map, Value};
use spine_wire::pyjson::{DumpOptions, dumps, loads};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Run `f` with the working directory set to `dir`, then restore it.
fn in_dir<T>(
    dir: &OwnedFd,
    shown: &std::path::Path,
    f: impl FnOnce() -> io::Result<T>,
) -> Result<T> {
    let here = rustix::fs::open(
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| Error::io_at(&io::Error::from(e), std::path::Path::new(".")))?;
    rustix::process::fchdir(dir).map_err(|e| Error::io_at(&io::Error::from(e), shown))?;
    let out = f();
    rustix::process::fchdir(&here).map_err(|e| {
        Error::invariant(format!(
            "could not return to the working directory after using {}: {}",
            shown.display(),
            io::Error::from(e)
        ))
    })?;
    out.map_err(|e| Error::io_at(&e, shown))
}

/// Bind `link.sock`, replacing a stale one. The caller holds the runtime lock and has found no
/// live server, so an existing socket is left over from a server that died.
pub fn bind(paths: &Paths) -> Result<UnixListener> {
    let dir = paths.ensure_runtime()?;
    match rustix::fs::unlinkat(&dir, LINK_SOCK, AtFlags::empty()) {
        Ok(()) => {}
        Err(e) if e == Errno::NOENT => {}
        Err(e) => return Err(Error::io_at(&io::Error::from(e), &paths.link_sock)),
    }
    let listener = in_dir(&dir, &paths.link_sock, || UnixListener::bind(LINK_SOCK))?;
    rustix::fs::chmodat(
        &dir,
        LINK_SOCK,
        Mode::from_raw_mode(0o600),
        AtFlags::empty(),
    )
    .map_err(|e| Error::io_at(&io::Error::from(e), &paths.link_sock))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| Error::io_at(&e, &paths.link_sock))?;
    Ok(listener)
}

/// Remove `link.sock` (the server is stopping and owned it).
pub fn remove(paths: &Paths) -> Result<()> {
    match std::fs::remove_file(&paths.link_sock) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io_at(&e, &paths.link_sock)),
    }
}

/// Answer link requests until `stop` is set (polled every 50 ms). Only an error that says the
/// listener itself is broken ends the loop.
pub fn serve(
    listener: &UnixListener,
    pairing: &Pairing,
    base_url: &str,
    stop: &AtomicBool,
) -> io::Result<()> {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                // A client that hangs up early costs it its link, nothing more.
                let _ = answer(stream, pairing, base_url);
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) if e.kind() == ErrorKind::ConnectionAborted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn answer(mut stream: UnixStream, pairing: &Pairing, base_url: &str) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut m = Map::new();
    match pairing.mint() {
        Ok(code) => m.insert("url".into(), Value::from(one_time_link(base_url, &code))),
        Err(e) => {
            report(&format!(
                "[spine] minting a one-time link failed: {}\n",
                e.message()
            ));
            m.insert("error".into(), Value::from(e.message()))
        }
    };
    let mut line = dumps(&Value::Object(m), &DumpOptions::DEFAULT);
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()
}

/// Ask the server for `paths` (which the caller found running) for a new one-time link.
pub fn request(paths: &Paths) -> Result<String> {
    let dir = paths.ensure_runtime()?;
    let unreachable = |e: &Error| {
        Error::rejected(format!(
            "the running server isn't answering on {} ({}); restart it with `{}` and `{}`",
            paths.link_sock.display(),
            e.message(),
            paths.command("stop"),
            paths.command("serve")
        ))
    };
    let mut stream = in_dir(&dir, &paths.link_sock, || UnixStream::connect(LINK_SOCK))
        .map_err(|e| unreachable(&e))?;
    let mut raw = String::new();
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .and_then(|()| stream.read_to_string(&mut raw))
        .map_err(|e| unreachable(&Error::io_at(&e, &paths.link_sock)))?;
    let reply = loads(raw.trim_end()).map_err(|e| {
        Error::invariant(format!(
            "the server's link reply is not JSON: {}",
            e.full_message(&raw)
        ))
    })?;
    match (
        reply.get("url").and_then(Value::as_str),
        reply.get("error").and_then(Value::as_str),
    ) {
        (Some(url), None) => Ok(url.to_string()),
        (None, Some(err)) => Err(Error::rejected(format!(
            "the server could not make a link: {err}"
        ))),
        _ => Err(Error::invariant(format!("unexpected link reply: {raw}"))),
    }
}
