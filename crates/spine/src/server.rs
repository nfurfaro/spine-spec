//! The localhost HTTP + SSE server the browser UI talks to.
//!
//! Hardening, as the reference: bound to 127.0.0.1 only; `Host` must name this loopback port
//! (DNS-rebinding defence); cross-site requests are refused by `Sec-Fetch-Site` and `Origin`; the
//! API needs the per-process token, which is never printed, served in the page, logged or written
//! to disk: a tab gets it by redeeming a one-time link's code at `/api/pair` (see [`crate::pair`]);
//! the page is served with a strict CSP.

use crate::error::{Error, report};
use crate::http::{Conn, Deadlines, Length, ReadOutcome, Request};
use crate::notes::set_note;
use crate::pair::{Pairing, Redemption};
use crate::py::compare_digest;
use crate::runtime::Runtime;
use crate::{MAX_BODY, UI_HTML};
use serde_json::{Map, Value};
use spine_core::SpineError;
use spine_wire::pyjson::{DumpOptions, dumps, loads};
use std::io::{self, ErrorKind};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::thread;
use std::time::Duration;

/// The page's Content-Security-Policy.
pub const UI_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// The placeholder in the page's `<meta name="spine-link">`, which the page shows wherever it says
/// how to get a new link.
pub const UI_LINK_PLACEHOLDER: &str = r#"<meta name="spine-link" content="spine link">"#;

/// The page as served for a spec whose `spine link` command is `link_cmd`: the same bytes as
/// [`UI_HTML`] for the default spec. A spec name is `[a-z0-9_-]`, so it needs no escaping.
pub fn ui_html(link_cmd: &str) -> String {
    assert!(
        link_cmd
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" _-".contains(&b)),
        "link command needs no HTML escaping: {link_cmd:?}"
    );
    assert_eq!(
        UI_HTML.matches(UI_LINK_PLACEHOLDER).count(),
        1,
        "one spine-link meta in the page"
    );
    UI_HTML.replace(
        UI_LINK_PLACEHOLDER,
        &format!(r#"<meta name="spine-link" content="{link_cmd}">"#),
    )
}

const SOCKET_TIMEOUT: Duration = Duration::from_secs(30);
const KEEPALIVE: Duration = Duration::from_secs(15);

/// The server's resource limits.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Most connections served at once; more are closed as soon as they are accepted.
    pub max_connections: usize,
    /// Overall time to receive a request's head (request line and headers), keep-alive idle
    /// time included, however slowly the bytes trickle in.
    pub head_deadline: Duration,
    /// Overall time to receive a request body.
    pub body_deadline: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_connections: 64,
            head_deadline: SOCKET_TIMEOUT,
            body_deadline: SOCKET_TIMEOUT,
        }
    }
}

/// How long the accept loop waits after the system runs out of descriptors or memory.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// The listening socket. Dropping it closes the socket; open connections finish on their own.
pub struct Server {
    listener: TcpListener,
    handler: Arc<Handler>,
    limits: Limits,
    open: Arc<AtomicUsize>,
}

/// Request handling, shared by every connection thread.
struct Handler {
    port: u16,
    runtime: Arc<Runtime>,
    pairing: Arc<Pairing>,
    /// The page, naming this spec's `spine link` command (see [`ui_html`]).
    ui: String,
    /// Served unauthenticated at `/server-id` so `spine stop` can tell this server from a
    /// process that reused its pid. Not a secret (it grants nothing); never the token.
    server_id: String,
    deadlines: Deadlines,
}

/// One slot of [`Limits::max_connections`], released when the connection's thread ends (or its
/// thread fails to start).
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// `accept()` errors that say nothing about the listener: running out of descriptors, buffers
/// or memory (wait for connections to close), or a connection that failed before we took it.
fn transient_accept_error(e: &io::Error) -> bool {
    use rustix::io::Errno;
    let Some(code) = e.raw_os_error() else {
        return false;
    };
    [
        Errno::MFILE,
        Errno::NFILE,
        Errno::NOBUFS,
        Errno::NOMEM,
        Errno::CONNABORTED,
        Errno::PROTO,
        Errno::PERM,
        Errno::NETDOWN,
        Errno::NOPROTOOPT,
        Errno::HOSTDOWN,
        Errno::HOSTUNREACH,
        Errno::OPNOTSUPP,
        Errno::NETUNREACH,
    ]
    .iter()
    .any(|x| x.raw_os_error() == code)
}

/// A failed request that must end the connection without a response (the reference's
/// uncaught-exception path), or a dead socket.
enum Abort {
    Io,
    Uncaught(Error),
}

impl From<io::Error> for Abort {
    fn from(_: io::Error) -> Abort {
        Abort::Io
    }
}

type Handled = Result<bool, Abort>;

impl Server {
    /// Bind `127.0.0.1:port` (0 picks a free port).
    pub fn bind(
        port: u16,
        runtime: Arc<Runtime>,
        pairing: Arc<Pairing>,
        server_id: String,
        limits: Limits,
    ) -> io::Result<Server> {
        // Bounded, so deadline arithmetic (`Instant + Duration`) can't overflow.
        let sane = |d: Duration| !d.is_zero() && d <= Duration::from_secs(86_400);
        if limits.max_connections == 0 || !sane(limits.head_deadline) || !sane(limits.body_deadline)
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "server limits: need at least one connection and deadlines of 1 ns to 1 day",
            ));
        }
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port)))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        Ok(Server {
            listener,
            handler: Arc::new(Handler {
                port,
                ui: ui_html(&runtime.paths.command("link")),
                runtime,
                pairing,
                server_id,
                deadlines: Deadlines {
                    head: limits.head_deadline,
                    body: limits.body_deadline,
                },
            }),
            limits,
            open: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub fn port(&self) -> u16 {
        self.handler.port
    }

    /// Accept connections until `stop` is set (polled every 50 ms); each connection gets a thread.
    /// Only an error that says the listener itself is broken ends the loop.
    pub fn serve(&self, stop: &AtomicBool) -> io::Result<()> {
        let mut starved = false;
        while !stop.load(Ordering::SeqCst) {
            match self.listener.accept() {
                Ok((stream, peer)) => {
                    starved = false;
                    if self.open.fetch_add(1, Ordering::SeqCst) >= self.limits.max_connections {
                        self.open.fetch_sub(1, Ordering::SeqCst);
                        drop(stream); // over the cap: closed at once
                        continue;
                    }
                    let slot = Slot(Arc::clone(&self.open));
                    let h = Arc::clone(&self.handler);
                    // If the thread can't start, the closure (stream and slot) is dropped: the
                    // connection closes and its slot is released.
                    let _ = thread::Builder::new()
                        .name("spine-conn".into())
                        .spawn(move || {
                            let _slot = slot;
                            h.handle_connection(stream, peer);
                        });
                }
                Err(e)
                    if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted =>
                {
                    thread::sleep(Duration::from_millis(50));
                }
                Err(e) if transient_accept_error(&e) => {
                    if !starved {
                        report(&format!(
                            "[spine] accept failed, retrying: {}\n",
                            crate::error::py_os_error(&e).1
                        ));
                    }
                    starved = true;
                    thread::sleep(ACCEPT_BACKOFF);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

impl Handler {
    fn handle_connection(&self, stream: TcpStream, peer: SocketAddr) {
        let setup = stream
            .set_nonblocking(false)
            .and_then(|()| stream.set_write_timeout(Some(SOCKET_TIMEOUT)));
        if setup.is_err() {
            return;
        }
        let mut conn = Conn::new(stream, self.deadlines);
        self.serve_requests(&mut conn, peer);
        conn.finish();
    }

    fn serve_requests(&self, conn: &mut Conn, peer: SocketAddr) {
        loop {
            let req = match conn.read_request() {
                Ok(ReadOutcome::Request(r)) => r,
                Ok(ReadOutcome::Closed | ReadOutcome::Answered) | Err(_) => return,
            };
            let keep = match req.method.as_str() {
                "GET" => self.do_get(conn, &req),
                "POST" => self.do_post(conn, &req),
                other => conn
                    .send_unsupported(other)
                    .map(|()| false)
                    .map_err(Abort::from),
            };
            match keep {
                // Keep-alive only after a response that left no request bytes unread.
                Ok(true) if !req.close_connection && !conn.closing() => {}
                Ok(_) | Err(Abort::Io) => return,
                Err(Abort::Uncaught(e)) => {
                    report(&format!(
                        "----------------------------------------\n\
                         Exception occurred during processing of request from {:?}\n\
                         {}: {}\n\
                         ----------------------------------------\n",
                        (peer.ip().to_string(), peer.port()),
                        e.kind_name(),
                        e.message()
                    ));
                    return;
                }
            }
        }
    }

    fn origin_ok(&self, req: &Request, top_level_nav: bool) -> bool {
        let port = self.port;
        let host = spine_core::pyunicode::strip(req.header("Host").unwrap_or("")).to_lowercase();
        if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
            return false;
        }
        let site = req.header("Sec-Fetch-Site").unwrap_or("").to_lowercase();
        let mode = req.header("Sec-Fetch-Mode").unwrap_or("").to_lowercase();
        if !site.is_empty()
            && site != "same-origin"
            && site != "none"
            && !(top_level_nav && mode == "navigate")
        {
            return false;
        }
        match req.header("Origin") {
            None => true,
            Some(o) => {
                o == format!("http://127.0.0.1:{port}") || o == format!("http://localhost:{port}")
            }
        }
    }

    fn token_ok(&self, req: &Request, allow_query: bool) -> Result<bool, Abort> {
        let mut got = req.header("X-Spine-Token").unwrap_or("").to_string();
        if got.is_empty() && allow_query {
            if let Some((_, query)) = req.path.split_once('?') {
                got = query_param(query, "token").unwrap_or_default();
            }
        }
        if got.is_empty() {
            return Ok(false);
        }
        if !got.is_ascii() {
            // `secrets.compare_digest` raises for non-ASCII str: the reference drops the request.
            return Err(Abort::Uncaught(Error::uncaught(
                "TypeError",
                "comparing strings with non-ASCII characters is not supported",
            )));
        }
        Ok(compare_digest(
            got.as_bytes(),
            self.pairing.token().as_bytes(),
        ))
    }

    fn json(&self, conn: &mut Conn, code: u16, data: &Value) -> Handled {
        let raw = dumps(data, &DumpOptions::DEFAULT);
        conn.send_head(
            code,
            phrase(code),
            &[
                (
                    "Content-Type",
                    "application/json; charset=utf-8".to_string(),
                ),
                ("Content-Length", raw.len().to_string()),
                ("Cache-Control", "no-store".to_string()),
                ("X-Content-Type-Options", "nosniff".to_string()),
            ],
        )?;
        conn.write_all(raw.as_bytes())?;
        conn.flush()?;
        Ok(true)
    }

    fn error(&self, conn: &mut Conn, code: u16, msg: &str) -> Handled {
        let mut m = Map::new();
        m.insert("error".into(), Value::from(msg));
        self.json(conn, code, &Value::Object(m))
    }

    fn do_get(&self, conn: &mut Conn, req: &Request) -> Handled {
        let path = req.path.split('?').next().unwrap_or("");
        let is_root = path == "/" || path == "/index.html";
        if !self.origin_ok(req, is_root) {
            return self.error(conn, 403, "forbidden host or cross-site request");
        }
        if path == "/server-id" {
            let mut m = Map::new();
            m.insert("server_id".into(), Value::from(self.server_id.as_str()));
            return self.json(conn, 200, &Value::Object(m));
        }
        if is_root {
            let body = &self.ui;
            conn.send_head(
                200,
                "OK",
                &[
                    ("Content-Type", "text/html; charset=utf-8".to_string()),
                    ("Content-Length", body.len().to_string()),
                    ("Cache-Control", "no-store".to_string()),
                    ("Content-Security-Policy", UI_CSP.to_string()),
                    ("X-Content-Type-Options", "nosniff".to_string()),
                    ("X-Frame-Options", "DENY".to_string()),
                    ("Referrer-Policy", "no-referrer".to_string()),
                ],
            )?;
            conn.write_all(body.as_bytes())?;
            conn.flush()?;
            return Ok(true);
        }
        let api = path.starts_with("/api/");
        if !api || !self.token_ok(req, path == "/api/events")? {
            return self.error(
                conn,
                if api { 401 } else { 404 },
                "not found or unauthorized",
            );
        }
        let rt = &self.runtime;
        if path == "/api/bootstrap" {
            let snap = rt.snapshot().map_err(Abort::Uncaught)?;
            return self.json(conn, 200, &snap);
        }
        if path == "/api/events" {
            conn.send_head(
                200,
                "OK",
                &[
                    ("Content-Type", "text/event-stream".to_string()),
                    ("Cache-Control", "no-store".to_string()),
                    ("X-Content-Type-Options", "nosniff".to_string()),
                ],
            )?;
            let (id, rx) = rt.register().map_err(Abort::Uncaught)?;
            let streamed = (|| -> io::Result<()> {
                conn.write_all(b": connected\n\n")?;
                conn.flush()?;
                loop {
                    match rx.recv_timeout(KEEPALIVE) {
                        Ok(msg) => conn.write_all(msg.as_bytes())?,
                        Err(RecvTimeoutError::Timeout) => conn.write_all(b": keepalive\n\n")?,
                        Err(RecvTimeoutError::Disconnected) => {
                            // Dropped as a slow client: like the reference, keep the stream open
                            // with keepalives only (the tab re-bootstraps when it reconnects).
                            thread::sleep(KEEPALIVE);
                            conn.write_all(b": keepalive\n\n")?;
                        }
                    }
                    conn.flush()?;
                }
            })();
            let _ = rt.unregister(id);
            let _ = streamed;
            return Ok(false);
        }
        self.error(conn, 404, "not found")
    }

    fn do_post(&self, conn: &mut Conn, req: &Request) -> Handled {
        let path = req.path.split('?').next().unwrap_or("");
        // `/api/pair` is how a tab gets the token, so it is the one call that can't need it.
        let pairing = path == "/api/pair";
        if !self.origin_ok(req, false) || (!pairing && !self.token_ok(req, false)?) {
            return self.error(conn, 403, "forbidden");
        }
        let ctype = req.header("Content-Type").unwrap_or("");
        let ctype = ctype.split(';').next().unwrap_or("").trim().to_lowercase();
        if ctype != "application/json" {
            return self.error(conn, 415, "expected application/json");
        }
        let length = match req.length {
            Length::Absent => 0,
            Length::Valid(n) => n,
            Length::Invalid => return self.error(conn, 400, "bad Content-Length"),
        };
        let Some(length) = usize::try_from(length)
            .ok()
            .filter(|n| (1..=MAX_BODY).contains(n))
        else {
            return self.error(conn, 413, "body empty or too large");
        };
        let raw = conn.read_body(length)?;
        let Some(body) = String::from_utf8(raw).ok().and_then(|s| loads(&s).ok()) else {
            return self.error(conn, 400, "malformed JSON");
        };
        let Value::Object(body) = body else {
            return self.error(conn, 400, "JSON body must be an object");
        };
        if pairing {
            return self.pair(conn, body.get("code"));
        }
        let rt = &self.runtime;
        let result = match path {
            "/api/command" => rt.user_command(body.get("command")).map(|out| {
                let mut m = Map::new();
                m.insert("ok".into(), Value::Bool(true));
                m.insert(
                    "assigned".into(),
                    Value::Array(
                        out.assigned
                            .iter()
                            .map(|a| Value::from(a.to_string()))
                            .collect(),
                    ),
                );
                m.insert("duplicate".into(), Value::Bool(out.duplicate));
                Some(Value::Object(m))
            }),
            "/api/note" => set_note(&rt.paths, body.get("target"), body.get("text"))
                .and_then(|()| rt.broadcast())
                .map(|()| {
                    let mut m = Map::new();
                    m.insert("ok".into(), Value::Bool(true));
                    Some(Value::Object(m))
                }),
            _ => Ok(None),
        };
        match result {
            Ok(Some(v)) => self.json(conn, 200, &v),
            Ok(None) => self.error(conn, 404, "not found"),
            Err(Error::Spine(SpineError::Invalid(m))) => self.error(conn, 400, &m),
            Err(Error::Spine(SpineError::Rejected(m))) => self.error(conn, 409, &m),
            Err(Error::Spine(SpineError::Corrupt(m))) => self.error(conn, 500, &m),
            Err(e @ (Error::Spine(SpineError::Invariant(_)) | Error::Uncaught { .. })) => {
                Err(Abort::Uncaught(e))
            }
        }
    }
}

impl Handler {
    /// Redeem a one-time link's code for the session token.
    fn pair(&self, conn: &mut Conn, code: Option<&Value>) -> Handled {
        let Some(code) = code.and_then(Value::as_str).filter(|c| !c.is_empty()) else {
            return self.error(conn, 400, "code must be a non-empty string");
        };
        let redeemed = self.pairing.redeem(code).map_err(Abort::Uncaught)?;
        let paths = &self.runtime.paths;
        let (link, stop) = (paths.command("link"), paths.command("stop"));
        let (status, msg) = match redeemed {
            Redemption::Paired => {
                let mut m = Map::new();
                m.insert("token".into(), Value::from(self.pairing.token()));
                return self.json(conn, 200, &Value::Object(m));
            }
            Redemption::AlreadyUsed => {
                // Someone opened this link before; if it wasn't this person, the session key is out.
                report(&format!(
                    "[spine] a one-time link was opened a second time; if you didn't open it twice, stop this server (`{stop}`)\n"
                ));
                (
                    409,
                    format!(
                        "this link was already used: each link opens one tab. If you didn't open it before, someone else may have; stop the server (`{stop}`). For another tab, run `{link}`."
                    ),
                )
            }
            Redemption::Expired => (
                410,
                format!("this link expired before it was opened; run `{link}` for a new one."),
            ),
            Redemption::Unknown => (
                401,
                format!(
                    "this server didn't issue this link (it may have been restarted); run `{link}` for a new one."
                ),
            ),
        };
        self.error(conn, status, &msg)
    }
}

fn phrase(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        410 => "Gone",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        500 => "Internal Server Error",
        _ => "Unknown",
    }
}

/// `urllib.parse.parse_qs(query).get(name, [""])[0]`: the first non-blank value, unquoted.
fn query_param(query: &str, name: &str) -> Option<String> {
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if v.is_empty() {
            continue;
        }
        if unquote_plus(k) == name {
            return Some(unquote_plus(v));
        }
    }
    None
}

/// `urllib.parse.unquote_plus` (UTF-8, invalid sequences replaced).
fn unquote_plus(s: &str) -> String {
    let s = s.replace('+', " ");
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let byte = b.get(i).copied().unwrap_or(0);
        if byte == b'%' {
            let hex = b
                .get(i + 1..i + 3)
                .and_then(|h| std::str::from_utf8(h).ok());
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(byte);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_tokens() {
        assert_eq!(query_param("token=abc", "token"), Some("abc".into()));
        assert_eq!(
            query_param("x=1&token=a%2Db+c", "token"),
            Some("a-b c".into())
        );
        assert_eq!(query_param("token=&token=b", "token"), Some("b".into()));
        assert_eq!(query_param("token", "token"), None);
    }
}
