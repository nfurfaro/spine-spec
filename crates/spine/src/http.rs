//! A minimal HTTP/1.1 server connection, behaving as Python's `BaseHTTPRequestHandler` with
//! `protocol_version = "HTTP/1.1"`: persistent connections, `Expect: 100-continue`, headers
//! decoded as Latin-1, and its HTML error page for requests it cannot parse.
//!
//! Stricter than the reference where framing is concerned (see DESIGN.md): a request whose body
//! is not fully read (rejected before reading, `Content-Length` on a GET, an unparseable or
//! repeated `Content-Length`) is answered with `Connection: close` and the connection ends, so
//! body bytes are never parsed as a request; `Transfer-Encoding` and malformed header lines
//! (no colon, whitespace before it, obs-fold) are refused with 400; and reading a request's head
//! or body has an overall deadline, not just a per-read timeout.

use crate::clock::http_date;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::{Duration, Instant};

const MAX_LINE: usize = 65_536;
const MAX_HEADERS: usize = 100;
/// Most unread body bytes drained before closing (so the peer sees our response, not a reset).
const MAX_DRAIN: u64 = 1 << 20;
const DRAIN_TIME: Duration = Duration::from_secs(1);

/// What `Content-Length` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Length {
    Absent,
    Valid(u64),
    /// Not `1*DIGIT`, or too large: the body's extent is unknown.
    Invalid,
}

pub struct Request {
    pub method: String,
    pub path: String,
    /// `(lowercased name, value)` in arrival order.
    headers: Vec<(String, String)>,
    pub close_connection: bool,
    pub length: Length,
}

impl Request {
    /// The first header named `name` (case-insensitive), as `self.headers.get(name)`.
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.as_str())
    }
}

pub enum ReadOutcome {
    Request(Request),
    /// The peer closed the connection (or sent an empty line).
    Closed,
    /// A protocol error was answered with an error page; close the connection.
    Answered,
}

/// How much of the current request's body is still unread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Body {
    /// None left (or none sent): the next bytes are the next request.
    Done,
    Left(u64),
    /// Unknown extent: the connection can't be reused.
    Unframed,
}

/// Time limits for one request.
#[derive(Clone, Copy, Debug)]
pub struct Deadlines {
    /// From the start of waiting for a request (keep-alive idle included) to the end of its head.
    pub head: Duration,
    /// For reading the whole body.
    pub body: Duration,
}

pub struct Conn {
    /// One descriptor: reads go through the buffer, writes to the socket underneath.
    stream: BufReader<TcpStream>,
    /// False until the request line names a usable HTTP version: like the reference, responses
    /// to HTTP/0.9 (or unparseable) request lines carry no status line or headers.
    head_ok: bool,
    body: Body,
    /// A response said `Connection: close` (its request's body was not consumed).
    closing: bool,
    deadlines: Deadlines,
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|b| char::from(*b)).collect()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn timed_out() -> io::Error {
    io::Error::new(ErrorKind::TimedOut, "request deadline passed")
}

/// Time left until `deadline`, or a timeout error (a zero read timeout is not allowed).
fn left(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(timed_out)
}

/// RFC 9110 `tchar`: what a header name may contain.
fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

impl Conn {
    pub fn new(stream: TcpStream, deadlines: Deadlines) -> Conn {
        Conn {
            stream: BufReader::new(stream),
            head_ok: false,
            body: Body::Done,
            closing: false,
            deadlines,
        }
    }

    fn socket(&self) -> &TcpStream {
        self.stream.get_ref()
    }

    /// True once a response has said `Connection: close`: the caller must not read another
    /// request from this connection.
    pub fn closing(&self) -> bool {
        self.closing
    }

    /// Read one line of at most `MAX_LINE + 1` bytes by `deadline`; `Ok(None)` if it is longer.
    /// The deadline bounds the whole line, however slowly its bytes arrive.
    fn read_line(&mut self, deadline: Instant) -> io::Result<Option<Vec<u8>>> {
        let mut line = Vec::new();
        loop {
            self.socket().set_read_timeout(Some(left(deadline)?))?;
            let buf = match self.stream.fill_buf() {
                Ok(b) => b,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if buf.is_empty() {
                return Ok(Some(line)); // EOF
            }
            let room = MAX_LINE + 1 - line.len();
            let (take, done) = match buf.iter().position(|b| *b == b'\n') {
                Some(i) if i < room => (i + 1, true),
                Some(_) | None => (buf.len().min(room), false),
            };
            line.extend_from_slice(buf.get(..take).unwrap_or_default());
            self.stream.consume(take);
            if line.len() > MAX_LINE {
                return Ok(None);
            }
            if done {
                return Ok(Some(line));
            }
        }
    }

    /// Read and parse the next request.
    pub fn read_request(&mut self) -> io::Result<ReadOutcome> {
        self.head_ok = false;
        self.body = Body::Done;
        let deadline = Instant::now() + self.deadlines.head;
        let Some(raw) = self.read_line(deadline)? else {
            self.send_error(414, "URI Too Long", "", "URI is too long")?;
            return Ok(ReadOutcome::Answered);
        };
        if raw.is_empty() {
            return Ok(ReadOutcome::Closed);
        }
        let line = latin1(&raw);
        let line = line.trim_end_matches(['\r', '\n']);
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.is_empty() {
            return Ok(ReadOutcome::Closed);
        }
        let mut close = true;
        if words.len() >= 3 {
            let version = words.last().copied().unwrap_or("");
            let parsed = version.strip_prefix("HTTP/").and_then(|v| {
                let parts: Vec<&str> = v.split('.').collect();
                match parts.as_slice() {
                    [a, b]
                        if !a.is_empty()
                            && !b.is_empty()
                            && a.len() <= 10
                            && b.len() <= 10
                            && a.bytes().all(|c| c.is_ascii_digit())
                            && b.bytes().all(|c| c.is_ascii_digit()) =>
                    {
                        Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?))
                    }
                    _ => None,
                }
            });
            let Some(ver) = parsed else {
                let msg = format!(
                    "Bad request version ({})",
                    spine_wire::pyjson::repr_str(version)
                );
                self.send_error(
                    400,
                    "Bad Request",
                    &msg,
                    "Bad request syntax or unsupported method",
                )?;
                return Ok(ReadOutcome::Answered);
            };
            if ver >= (1, 1) {
                close = false;
            }
            if ver >= (2, 0) {
                let msg = format!(
                    "Invalid HTTP version ({})",
                    version.trim_start_matches("HTTP/")
                );
                self.send_error(
                    505,
                    "HTTP Version Not Supported",
                    &msg,
                    "Cannot fulfill request",
                )?;
                return Ok(ReadOutcome::Answered);
            }
            self.head_ok = true;
        }
        if !(2..=3).contains(&words.len()) {
            let msg = format!(
                "Bad request syntax ({})",
                spine_wire::pyjson::repr_str(line)
            );
            self.send_error(
                400,
                "Bad Request",
                &msg,
                "Bad request syntax or unsupported method",
            )?;
            return Ok(ReadOutcome::Answered);
        }
        let method = words.first().copied().unwrap_or("").to_string();
        let mut path = words.get(1).copied().unwrap_or("").to_string();
        if path.starts_with("//") {
            path = format!("/{}", path.trim_start_matches('/'));
        }
        if words.len() == 2 {
            // HTTP/0.9: GET only, no headers, and the connection closes after the response.
            if method != "GET" {
                let msg = format!(
                    "Bad HTTP/0.9 request type ({})",
                    spine_wire::pyjson::repr_str(&method)
                );
                self.send_error(
                    400,
                    "Bad Request",
                    &msg,
                    "Bad request syntax or unsupported method",
                )?;
                return Ok(ReadOutcome::Answered);
            }
            return Ok(ReadOutcome::Request(Request {
                method,
                path,
                headers: Vec::new(),
                close_connection: true,
                length: Length::Absent,
            }));
        }
        let mut headers: Vec<(String, String)> = Vec::new();
        let mut lines = 0;
        loop {
            let Some(raw) = self.read_line(deadline)? else {
                self.send_error(431, "Request Header Fields Too Large", "Line too long", "The server is unwilling to process the request because its header fields are too large")?;
                return Ok(ReadOutcome::Answered);
            };
            if raw.is_empty() || raw == b"\r\n" || raw == b"\n" {
                break;
            }
            lines += 1;
            if lines > MAX_HEADERS {
                self.send_error(431, "Request Header Fields Too Large", "Too many headers", "The server is unwilling to process the request because its header fields are too large")?;
                return Ok(ReadOutcome::Answered);
            }
            let text = latin1(&raw);
            let text = text.trim_end_matches(['\r', '\n']);
            // Strict field lines: `name ":" value` with a token name (so no whitespace before the
            // colon) and no obs-fold continuation; anything else ends the connection.
            let parsed = text
                .split_once(':')
                .filter(|(k, _)| !k.is_empty() && k.bytes().all(is_tchar));
            let Some((k, v)) = parsed else {
                self.send_error(
                    400,
                    "Bad Request",
                    "Bad header line",
                    "Bad request syntax or unsupported method",
                )?;
                return Ok(ReadOutcome::Answered);
            };
            headers.push((
                k.to_ascii_lowercase(),
                v.trim_start_matches([' ', '\t']).to_string(),
            ));
        }
        if headers.iter().any(|(k, _)| k == "transfer-encoding") {
            self.send_error(
                400,
                "Bad Request",
                "Transfer-Encoding is not supported",
                "Bad request syntax or unsupported method",
            )?;
            return Ok(ReadOutcome::Answered);
        }
        let lengths: Vec<&str> = headers
            .iter()
            .filter(|(k, _)| k == "content-length")
            .map(|(_, v)| v.trim_end_matches([' ', '\t']))
            .collect();
        let length = match lengths.as_slice() {
            [] => Length::Absent,
            [v] if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => {
                v.parse::<u64>().map_or(Length::Invalid, Length::Valid)
            }
            [_] => Length::Invalid,
            _ => {
                self.send_error(
                    400,
                    "Bad Request",
                    "Repeated Content-Length",
                    "Bad request syntax or unsupported method",
                )?;
                return Ok(ReadOutcome::Answered);
            }
        };
        self.body = match length {
            Length::Absent | Length::Valid(0) => Body::Done,
            Length::Valid(n) => Body::Left(n),
            Length::Invalid => Body::Unframed,
        };
        let mut req = Request {
            method,
            path,
            headers,
            close_connection: close,
            length,
        };
        match req.header("Connection").map(str::to_ascii_lowercase) {
            Some(c) if c == "close" => req.close_connection = true,
            Some(c) if c == "keep-alive" => req.close_connection = false,
            Some(_) | None => {}
        }
        if !close
            && req
                .header("Expect")
                .is_some_and(|e| e.eq_ignore_ascii_case("100-continue"))
        {
            let mut w = self.socket();
            w.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            w.flush()?;
        }
        Ok(ReadOutcome::Request(req))
    }

    /// Read up to `n` body bytes (fewer if the peer closes first), as `rfile.read(n)`, within
    /// the body deadline. `n` must not exceed what `Content-Length` declared.
    pub fn read_body(&mut self, n: usize) -> io::Result<Vec<u8>> {
        let declared = match self.body {
            Body::Left(m) => m,
            Body::Done => 0,
            Body::Unframed => {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "body of unknown length",
                ));
            }
        };
        let want = u64::try_from(n).unwrap_or(u64::MAX).min(declared);
        let deadline = Instant::now() + self.deadlines.body;
        let mut buf = Vec::with_capacity(usize::try_from(want).unwrap_or(0));
        while (buf.len() as u64) < want {
            self.socket().set_read_timeout(Some(left(deadline)?))?;
            let chunk = match self.stream.fill_buf() {
                Ok(b) => b,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if chunk.is_empty() {
                break; // the peer closed early: `body` stays Left, so we close too
            }
            let room = usize::try_from(want - buf.len() as u64).unwrap_or(usize::MAX);
            let take = chunk.len().min(room);
            buf.extend_from_slice(chunk.get(..take).unwrap_or_default());
            self.stream.consume(take);
        }
        let got = buf.len() as u64;
        self.body = if got >= declared {
            Body::Done
        } else {
            Body::Left(declared - got)
        };
        Ok(buf)
    }

    /// End the connection. If request bytes may be unread, stop sending, then read and discard
    /// them briefly (bounded) before the socket closes: closing with unread input makes the
    /// kernel send a reset, which can destroy the response the peer has not read yet.
    pub fn finish(self) {
        let sock = self.stream.get_ref();
        if self.body == Body::Done {
            return;
        }
        if sock.shutdown(Shutdown::Write).is_err() {
            return;
        }
        let deadline = Instant::now() + DRAIN_TIME;
        let mut sink = [0u8; 8192];
        let mut drained: u64 = 0;
        while drained < MAX_DRAIN {
            let Ok(t) = left(deadline) else { return };
            if sock.set_read_timeout(Some(t)).is_err() {
                return;
            }
            match (&mut &*sock).read(&mut sink) {
                // A signal (e.g. SIGCHLD from a nudge's child) interrupts a read that has a
                // timeout: keep draining until the deadline rather than close with input unread.
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Ok(0) | Err(_) => return,
                Ok(n) => drained += n as u64,
            }
        }
    }

    /// Status line, `Date`, the given headers, a blank line.
    pub fn send_head(
        &mut self,
        code: u16,
        phrase: &str,
        headers: &[(&str, String)],
    ) -> io::Result<()> {
        // A response sent while body bytes may be unread ends the connection: otherwise those
        // bytes would be parsed as the next request.
        let must_close = self.body != Body::Done;
        if must_close {
            self.closing = true;
        }
        if !self.head_ok {
            return Ok(());
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let mut head = format!("HTTP/1.1 {code} {phrase}\r\nDate: {}\r\n", http_date(now));
        for (k, v) in headers {
            head.push_str(k);
            head.push_str(": ");
            head.push_str(v);
            head.push_str("\r\n");
        }
        if must_close
            && !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("Connection"))
        {
            head.push_str("Connection: close\r\n");
        }
        head.push_str("\r\n");
        self.socket().write_all(head.as_bytes())
    }

    pub fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.socket().write_all(data)
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.socket().flush()
    }

    /// Python's `send_error`: an HTML page, and the connection closes. The message doubles as
    /// the status line's reason phrase, as there.
    fn send_error(
        &mut self,
        code: u16,
        phrase: &str,
        message: &str,
        explain: &str,
    ) -> io::Result<()> {
        let message = if message.is_empty() { phrase } else { message };
        let phrase = message;
        let body = format!(
            "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        <style type=\"text/css\">\n            :root {{\n                color-scheme: light dark;\n            }}\n        </style>\n        <title>Error response</title>\n    </head>\n    <body>\n        <h1>Error response</h1>\n        <p>Error code: {code}</p>\n        <p>Message: {}.</p>\n        <p>Error code explanation: {code} - {explain}.</p>\n    </body>\n</html>\n",
            html_escape(message)
        );
        self.send_head(
            code,
            phrase,
            &[
                ("Connection", "close".to_string()),
                ("Content-Type", "text/html;charset=utf-8".to_string()),
                ("Content-Length", body.len().to_string()),
            ],
        )?;
        // An error page always ends the connection (it says `Connection: close`).
        self.closing = true;
        let mut w = self.socket();
        w.write_all(body.as_bytes())?;
        w.flush()
    }

    /// 501 for a method the server does not handle.
    pub fn send_unsupported(&mut self, method: &str) -> io::Result<()> {
        let msg = format!(
            "Unsupported method ({})",
            spine_wire::pyjson::repr_str(method)
        );
        self.send_error(
            501,
            "Not Implemented",
            &msg,
            "Server does not support this operation",
        )
    }
}
