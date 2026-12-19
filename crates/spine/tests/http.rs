//! The localhost server: security checks, routes, and an end-to-end run of `spine serve` (ported
//! from the reference's `TestHttp`, plus the checks it left implicit).

mod common;

use common::*;
use serde_json::{Value, json};
use spine_spec::clock::SystemClock;
use spine_spec::pair::Pairing;
use spine_spec::runtime::Runtime;
use spine_spec::server::{Limits, Server};
use spine_spec::store::Store;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Resp {
    fn header(&self, k: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

/// One request on a fresh connection (`Connection: close`, so the body ends at EOF).
fn request(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Resp {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("Host")) {
        req.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        req.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).unwrap();
    if let Some(b) = body {
        s.write_all(b).unwrap();
    }
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("no header end");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|l| {
            l.split_once(": ")
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect();
    Resp {
        status,
        headers,
        body: raw[split + 4..].to_vec(),
    }
}

fn post(port: u16, path: &str, body: &Value, headers: &[(&str, &str)]) -> Resp {
    let mut h: Vec<(&str, &str)> = headers.to_vec();
    if !h.iter().any(|(k, _)| *k == "Content-Type") {
        h.push(("Content-Type", "application/json"));
    }
    request(port, "POST", path, &h, Some(body.to_string().as_bytes()))
}

struct TestServer {
    port: u16,
    token: String,
    pairing: Arc<Pairing>,
    stop: Arc<AtomicBool>,
    _repo: TempRepo,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl TestServer {
    fn auth(&self) -> (&'static str, &str) {
        ("X-Spine-Token", self.token.as_str())
    }
}

/// A server on a seeded spec with one open trace (T1), as the reference's `setUpClass`.
fn start() -> TestServer {
    let repo = TempRepo::new();
    let paths = repo.paths();
    let store = Store::new(paths.clone());
    agent(&store, draft());
    agent(&store, json!({"type": "set_phase", "to": "adversary"}));
    agent(&store, trace());
    let rt = Arc::new(Runtime::new(
        paths,
        None,
        None,
        Arc::new(SystemClock),
        "/bin/spine".into(),
    ));
    let token = "t".repeat(43);
    let pairing = Arc::new(Pairing::new(token.clone()));
    let server = Server::bind(0, rt, Arc::clone(&pairing), "id".into(), Limits::default()).unwrap();
    let port = server.port();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    std::thread::spawn(move || server.serve(&flag));
    TestServer {
        port,
        token,
        pairing,
        stop,
        _repo: repo,
    }
}

#[test]
fn index_headers_and_no_token_in_the_page() {
    let s = start();
    let r = request(s.port, "GET", "/", &[], None);
    assert_eq!(r.status, 200);
    let csp = r.header("Content-Security-Policy").unwrap();
    assert_eq!(csp, spine_spec::server::UI_CSP);
    assert!(csp.contains("default-src 'none'") && csp.contains("frame-ancestors 'none'"));
    assert_eq!(r.header("X-Frame-Options"), Some("DENY"));
    assert_eq!(r.header("Referrer-Policy"), Some("no-referrer"));
    assert_eq!(r.header("X-Content-Type-Options"), Some("nosniff"));
    assert_eq!(r.header("Cache-Control"), Some("no-store"));
    assert_eq!(r.header("Content-Type"), Some("text/html; charset=utf-8"));
    let body = String::from_utf8(r.body).unwrap();
    // The key travels only in the URL fragment `serve` prints; the page never carries it.
    assert!(
        !body.contains(&s.token),
        "the page must not contain the token"
    );
    assert!(!body.contains("__SPINE_TOKEN__") && !body.contains("name=\"spine-token\""));
    assert_eq!(body, spine_spec::UI_HTML, "the page is served as-is");
    assert!(
        !body.contains("innerHTML"),
        "UI must render data via textContent only"
    );
    assert!(
        !body.replace("http://127.0.0.1", "").contains("http://"),
        "UI must make no external requests"
    );
    assert_eq!(request(s.port, "GET", "/index.html", &[], None).status, 200);
    // A top-level navigation from elsewhere may open the page, but nothing else.
    let nav = [
        ("Sec-Fetch-Site", "cross-site"),
        ("Sec-Fetch-Mode", "navigate"),
    ];
    assert_eq!(request(s.port, "GET", "/", &nav, None).status, 200);
    assert_eq!(
        request(
            s.port,
            "GET",
            "/",
            &[("Host", &format!("localhost:{}", s.port))],
            None
        )
        .status,
        200
    );
}

/// A one-time code buys the token exactly once; every refusal says why, and none needs the token.
#[test]
fn a_one_time_code_pairs_one_tab() {
    let s = start();
    let p = s.port;
    let origin = format!("http://127.0.0.1:{p}");
    let pair = |code: &Value, headers: &[(&str, &str)]| {
        let r = post(p, "/api/pair", &json!({ "code": code }), headers);
        (r.status, r.json())
    };
    let code = s.pairing.mint().unwrap();
    // Cross-site pages can't redeem one (they could steal the token with it).
    for bad in [
        vec![("Origin", "http://evil.test")],
        vec![("Sec-Fetch-Site", "cross-site")],
        vec![("Host", "evil.test")],
    ] {
        assert_eq!(pair(&json!(code), &bad).0, 403);
    }
    assert_eq!(
        pair(&json!(code), &[("Origin", &origin)]),
        (200, json!({"token": s.token}))
    );
    let (status, body) = pair(&json!(code), &[("Origin", &origin)]);
    assert_eq!(status, 409);
    assert!(
        body["error"].as_str().unwrap().contains("already used"),
        "{body}"
    );
    let (status, body) = pair(&json!("never-issued"), &[]);
    assert_eq!(status, 401);
    assert!(
        body["error"].as_str().unwrap().contains("spine link"),
        "{body}"
    );
    for junk in [json!(""), json!(7), Value::Null] {
        assert_eq!(pair(&junk, &[]).0, 400, "{junk}");
    }
    // The code is not a token, and redeeming doesn't make it one.
    let r = request(
        p,
        "GET",
        "/api/bootstrap",
        &[("X-Spine-Token", &code)],
        None,
    );
    assert_eq!(r.status, 401);
    // A second code pairs a second tab with the same token.
    let again = s.pairing.mint().unwrap();
    assert_eq!(pair(&json!(again), &[]), (200, json!({"token": s.token})));
}

#[test]
fn rejects_rebinding_cross_site_and_missing_token() {
    let s = start();
    let p = s.port;
    assert_eq!(
        request(p, "GET", "/", &[("Host", "evil.test")], None).status,
        403
    );
    assert_eq!(
        request(
            p,
            "GET",
            "/",
            &[("Host", &format!("127.0.0.1:{}", p + 1))],
            None
        )
        .status,
        403
    );
    let r = request(p, "GET", "/api/bootstrap", &[], None);
    assert_eq!(
        (r.status, r.json()),
        (401, json!({"error": "not found or unauthorized"}))
    );
    assert_eq!(
        request(
            p,
            "GET",
            "/api/bootstrap",
            &[s.auth(), ("Sec-Fetch-Site", "cross-site")],
            None
        )
        .status,
        403
    );
    assert_eq!(
        request(
            p,
            "GET",
            "/api/bootstrap",
            &[s.auth(), ("Sec-Fetch-Site", "same-origin")],
            None
        )
        .status,
        200
    );
    // The query-string token is accepted only for the SSE stream (EventSource can't set headers).
    let q = format!("/api/bootstrap?token={}", s.token);
    assert_eq!(request(p, "GET", &q, &[], None).status, 401);
    assert_eq!(
        request(
            p,
            "GET",
            "/api/bootstrap",
            &[("X-Spine-Token", "wrong")],
            None
        )
        .status,
        401
    );
    assert_eq!(request(p, "GET", "/nope", &[], None).status, 404);
    assert_eq!(
        request(p, "GET", "/api/nope", &[s.auth()], None).json(),
        json!({"error": "not found"})
    );
    let cmd = json!({"command": {}});
    assert_eq!(
        post(
            p,
            "/api/command",
            &cmd,
            &[s.auth(), ("Origin", "http://evil.test")]
        )
        .status,
        403
    );
    let ok_origin = format!("http://localhost:{p}");
    assert_eq!(
        post(p, "/api/command", &cmd, &[s.auth(), ("Origin", &ok_origin)]).status,
        400
    );
    let r = post(p, "/api/command", &cmd, &[("X-Spine-Token", "wrong")]);
    assert_eq!((r.status, r.json()), (403, json!({"error": "forbidden"})));
    assert_eq!(post(p, "/api/command", &cmd, &[]).status, 403);
    let r = post(
        p,
        "/api/command",
        &cmd,
        &[s.auth(), ("Content-Type", "text/plain")],
    );
    assert_eq!(
        (r.status, r.json()),
        (415, json!({"error": "expected application/json"}))
    );
    // Bodies: too large, empty, not JSON, not an object; unknown routes and methods.
    let json_ct = ("Content-Type", "application/json; charset=utf-8");
    let too_big = (spine_spec::MAX_BODY + 1).to_string();
    // (The body is never read, so none is sent: unread bytes would reset the connection.)
    let r = request(
        p,
        "POST",
        "/api/command",
        &[s.auth(), json_ct, ("Content-Length", &too_big)],
        None,
    );
    assert_eq!(
        (r.status, r.json()),
        (413, json!({"error": "body empty or too large"}))
    );
    let r = request(
        p,
        "POST",
        "/api/command",
        &[s.auth(), json_ct, ("Content-Length", "x")],
        None,
    );
    assert_eq!(
        (r.status, r.json()),
        (400, json!({"error": "bad Content-Length"}))
    );
    assert_eq!(
        request(p, "POST", "/api/command", &[s.auth(), json_ct], Some(b"")).status,
        413
    );
    let r = request(
        p,
        "POST",
        "/api/command",
        &[s.auth(), json_ct],
        Some(b"{nope"),
    );
    assert_eq!(
        (r.status, r.json()),
        (400, json!({"error": "malformed JSON"}))
    );
    let r = request(
        p,
        "POST",
        "/api/command",
        &[s.auth(), json_ct],
        Some(b"[1]"),
    );
    assert_eq!(
        (r.status, r.json()),
        (400, json!({"error": "JSON body must be an object"}))
    );
    assert_eq!(post(p, "/api/nope", &cmd, &[s.auth()]).status, 404);
    let r = request(p, "PUT", "/api/command", &[s.auth()], None);
    assert_eq!(r.status, 501);
    assert_eq!(r.header("Connection"), Some("close"));
    // JSON responses carry the reference's headers.
    let r = request(p, "GET", "/api/bootstrap", &[s.auth()], None);
    assert_eq!(
        r.header("Content-Type"),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(r.header("Cache-Control"), Some("no-store"));
    assert_eq!(r.header("X-Content-Type-Options"), Some("nosniff"));
    assert_eq!(
        r.header("Content-Length").unwrap(),
        r.body.len().to_string()
    );
}

#[test]
fn browser_cannot_issue_agent_commands() {
    let s = start();
    let r = post(
        s.port,
        "/api/command",
        &json!({"command": {"type": "set_phase", "to": "audit"}}),
        &[s.auth()],
    );
    assert_eq!(r.status, 400);
    assert!(String::from_utf8_lossy(&r.body).contains("user may not issue"));
}

#[test]
fn ruling_round_trip_and_idempotent_retry() {
    let s = start();
    let cmd = json!({"type": "rule_trace", "trace_id": "T1", "option_index": 0, "client_msg_id": "http-rule-1"});
    let r1 = post(
        s.port,
        "/api/command",
        &json!({"command": cmd}),
        &[s.auth()],
    );
    let r2 = post(
        s.port,
        "/api/command",
        &json!({"command": cmd}),
        &[s.auth()],
    );
    assert_eq!((r1.status, r2.status), (200, 200));
    assert_eq!(
        r1.json(),
        json!({"ok": true, "assigned": ["msg1"], "duplicate": false})
    );
    assert_eq!(r2.json()["duplicate"], true);
    let mut other = cmd.clone();
    other["client_msg_id"] = Value::from("http-rule-2");
    let r3 = post(
        s.port,
        "/api/command",
        &json!({"command": other}),
        &[s.auth()],
    );
    assert_eq!(r3.status, 409);
    let snap = request(s.port, "GET", "/api/bootstrap", &[s.auth()], None).json();
    assert_eq!(snap["state"]["traces"][0]["status"], "ruled");
    let statuses: Vec<&Value> = snap["state"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| &m["status"])
        .collect();
    assert_eq!(statuses, [&json!("pending")]);
    let keys: Vec<&String> = snap.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        ["state", "ledger", "error", "notes", "bridge", "paths"]
    );
    assert_eq!(snap["bridge"], json!({"waiters": 0, "rex": false}));
    assert!(
        snap["paths"]["inbox_cmd"]
            .as_str()
            .unwrap()
            .starts_with("/bin/spine inbox --root ")
    );
}

#[test]
fn notes_round_trip() {
    let s = start();
    let r = post(
        s.port,
        "/api/note",
        &json!({"target": "T1", "text": "ask about clocks"}),
        &[s.auth()],
    );
    assert_eq!((r.status, r.json()), (200, json!({"ok": true})));
    let r = post(
        s.port,
        "/api/note",
        &json!({"target": "../x", "text": "x"}),
        &[s.auth()],
    );
    assert_eq!(r.status, 400);
    let snap = request(s.port, "GET", "/api/bootstrap", &[s.auth()], None).json();
    assert_eq!(snap["notes"], json!({"T1": "ask about clocks"}));
}

#[test]
fn keep_alive_serves_several_requests_on_one_connection() {
    let s = start();
    let mut c = TcpStream::connect(("127.0.0.1", s.port)).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let req = format!(
        "GET /api/bootstrap HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Spine-Token: {}\r\n\r\n",
        s.port, s.token
    );
    let mut reader = BufReader::new(c.try_clone().unwrap());
    for _ in 0..2 {
        c.write_all(req.as_bytes()).unwrap();
        let mut status = String::new();
        reader.read_line(&mut status).unwrap();
        assert!(status.starts_with("HTTP/1.1 200 OK"), "{status}");
        let mut len = 0;
        loop {
            let mut l = String::new();
            reader.read_line(&mut l).unwrap();
            if l == "\r\n" {
                break;
            }
            if let Some(v) = l.strip_prefix("Content-Length: ") {
                len = v.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; len];
        reader.read_exact(&mut body).unwrap();
        serde_json::from_slice::<Value>(&body).unwrap();
    }
}

// ---------------------------------------------------------------------------
// End to end: the real binary.
// ---------------------------------------------------------------------------

/// SSE `data:` payloads, read on a thread.
fn sse(port: u16, path: &str) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
    s.write_all(req.as_bytes()).unwrap();
    std::thread::spawn(move || {
        let reader = BufReader::new(s);
        for line in reader.lines() {
            let Ok(line) = line else { return };
            let keep =
                line.starts_with("HTTP/1.1") || line.starts_with(':') || line.starts_with("data: ");
            if keep && tx.send(line).is_err() {
                return;
            }
        }
    });
    rx
}

fn next_matching(rx: &mpsc::Receiver<String>, pred: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = rx.recv_timeout(left).expect("no matching SSE line in time");
        if pred(&line) {
            return line;
        }
    }
}

#[test]
fn serve_end_to_end() {
    let repo = TempRepo::new();
    let root = repo.root_str();
    for cmd in [draft(), json!({"type": "set_phase", "to": "adversary"})] {
        assert_eq!(
            spine(&["do", "--root", &root, "--json", &cmd.to_string()], None)
                .status
                .code(),
            Some(0)
        );
    }
    let mut child = std::process::Command::new(bin())
        .args(["serve", "--root", &root, "--port", "0", "--status", "on"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    loop {
        let mut l = String::new();
        stdout.read_line(&mut l).unwrap();
        first.push_str(&l);
        if l == "}\n" {
            break;
        }
    }
    let info: Value = serde_json::from_str(&first).unwrap();
    let port = info["port"].as_u64().unwrap() as u16;
    // The link carries a one-time code in its fragment; base_url and server.json carry nothing.
    let base = format!("http://127.0.0.1:{port}");
    assert_eq!(info["base_url"], base);
    assert!(info["link"].as_str().unwrap().contains("spine link"));
    let code_of = |link: &str| {
        let code = link
            .strip_prefix(&format!("{base}/#c="))
            .unwrap_or_else(|| panic!("url is not a one-time link: {link}"))
            .to_string();
        assert_eq!(code.len(), 43);
        assert!(
            code.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        code
    };
    let code = code_of(info["url"].as_str().unwrap());
    let origin = format!("http://127.0.0.1:{port}");
    let paired = post(
        port,
        "/api/pair",
        &json!({ "code": code }),
        &[("Origin", &origin)],
    );
    assert_eq!(paired.status, 200);
    let token = paired.json()["token"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 43);
    assert_ne!(token, code);
    // The printed link is spent: a copy in a log or a process list is worth nothing now.
    assert_eq!(
        post(port, "/api/pair", &json!({ "code": code }), &[]).status,
        409
    );
    // `spine link` mints another over the runtime directory's socket (0600, in a 0700 dir).
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let paths = repo.paths();
    let sock = std::fs::symlink_metadata(&paths.link_sock).unwrap();
    assert!(sock.file_type().is_socket());
    assert_eq!(sock.permissions().mode() & 0o777, 0o600);
    let linked = spine(&["link", "--root", &root], None);
    assert_eq!(
        linked.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&linked.stderr)
    );
    let linked = stdout_json(&linked);
    assert!(!linked.to_string().contains(&token));
    let second = code_of(linked["url"].as_str().unwrap());
    assert_ne!(second, code);
    let paired = post(port, "/api/pair", &json!({ "code": second }), &[]);
    assert_eq!(
        (paired.status, paired.json()["token"].as_str()),
        (200, Some(token.as_str()))
    );
    assert_eq!(info["rex_configured"], false);
    assert_eq!(info["name"], Value::Null);
    let on_disk: Value = serde_json::from_str(&read(&paths.server_json)).unwrap();
    assert_eq!(on_disk["pid"], info["pid"]);
    assert_eq!(on_disk["url"], base);
    assert!(on_disk.get("token").is_none() && !read(&paths.server_json).contains("token"));
    assert_no_file_contains(&repo.root, &token);
    assert_eq!(
        std::fs::metadata(&paths.server_json)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    // A second server for the same spec is refused.
    let again = spine(&["serve", "--root", &root, "--status", "off"], None);
    assert_eq!(again.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&again.stderr).contains("is already running at"));

    // The page never carries the token, and `status` shows the key-less URL.
    let page = String::from_utf8(request(port, "GET", "/", &[], None).body).unwrap();
    assert!(!page.contains(&token));
    let st = stdout_json(&spine(&["status", "--root", &root], None));
    assert_eq!(st["server"]["url"], base);
    assert!(
        st["server"]["link"]
            .as_str()
            .unwrap()
            .contains("spine link")
    );
    assert!(!st.to_string().contains(&token));

    let events = sse(port, &format!("/api/events?token={token}"));
    assert!(next_matching(&events, |l| l.starts_with("HTTP/1.1")).contains("200"));
    next_matching(&events, |l| l == ": connected");
    // The agent pushes a trace through the CLI (another process): the watch loop notices.
    assert_eq!(
        spine(
            &["do", "--root", &root, "--json", &trace().to_string()],
            None
        )
        .status
        .code(),
        Some(0)
    );
    next_matching(&events, |l| {
        l.starts_with("data: ") && l.contains("\"current_trace\": \"T1\"")
    });
    // The user rules in the browser.
    let ruling = json!({"command": {"type": "rule_trace", "trace_id": "T1", "option_index": 0, "client_msg_id": "e2e-rule-1"}});
    let r = post(
        port,
        "/api/command",
        &ruling,
        &[
            ("X-Spine-Token", &token),
            ("Origin", &format!("http://127.0.0.1:{port}")),
        ],
    );
    assert_eq!(
        (r.status, r.json()),
        (
            200,
            json!({"ok": true, "assigned": ["msg1"], "duplicate": false})
        )
    );
    let event = next_matching(&events, |l| {
        l.starts_with("data: ") && l.contains("\"status\": \"ruled\"")
    });
    let snap: Value = serde_json::from_str(&event["data: ".len()..]).unwrap();
    assert_eq!(snap["state"]["messages"][0]["status"], "pending");
    let log = read(&paths.log);
    let last: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(last["actor"], "user");
    assert_eq!(last["cmd"]["client_msg_id"], "e2e-rule-1");
    assert_eq!(last["assigned"], json!(["msg1"]));
    // The agent claims it.
    let inbox = spine(&["inbox", "--root", &root, "--claim"], None);
    assert_eq!(stdout_json(&inbox)["messages"][0]["seq"], 1);

    // Stop: the server exits cleanly, clears its terminal status and removes server.json.
    let stop = spine(&["stop", "--root", &root], None);
    assert_eq!(
        stdout_json(&stop),
        json!({"ok": true, "stopped": true, "pid": info["pid"]})
    );
    // `stop` returns only after the server has shut down: server.json is already gone (a caller
    // listing the directory right after must not see it) and the port is closed.
    assert!(!paths.server_json.exists(), "server.json outlived `stop`");
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(0));
    let mut rest = String::new();
    stdout.read_to_string(&mut rest).unwrap();
    assert!(
        rest.contains("\x1b]7501;state="),
        "status records were written: {rest:?}"
    );
    assert!(
        rest.ends_with("\x1b]7501;state=clear:id=spine\x1b\\"),
        "{rest:?}"
    );
    assert!(!paths.server_json.exists());
    assert!(!paths.link_sock.exists(), "link.sock outlived the server");
    assert_no_file_contains(&repo.root, &token);
    let linked = spine(&["link", "--root", &root], None);
    assert_eq!(linked.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&linked.stderr).contains("no /spine server is running"));
    let stopped = spine(&["stop", "--root", &root], None);
    assert_eq!(
        stdout_json(&stopped),
        json!({"ok": true, "stopped": false, "reason": "no running server"})
    );
}

/// No file under `dir` (the repo: log, ledger, `.spine/`) contains `needle`.
fn assert_no_file_contains(dir: &std::path::Path, needle: &str) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        let meta = std::fs::symlink_metadata(&p).unwrap();
        if meta.is_dir() {
            assert_no_file_contains(&p, needle);
        } else if meta.is_file() {
            let bytes = std::fs::read(&p).unwrap();
            assert!(
                !String::from_utf8_lossy(&bytes).contains(needle),
                "{} contains the token",
                p.display()
            );
        }
    }
}

fn raw(port: u16, data: &[u8]) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(data).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn malformed_requests_get_the_reference_error_pages() {
    let s = start();
    let p = s.port;
    // A usable version: status line (the message is the reason phrase), then the HTML page.
    let r = raw(
        p,
        format!("PUT / HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n\r\n").as_bytes(),
    );
    assert!(
        r.starts_with("HTTP/1.1 501 Unsupported method ('PUT')\r\n"),
        "{r}"
    );
    assert!(
        r.contains("<p>Error code explanation: 501 - Server does not support this operation.</p>")
    );
    let r = raw(p, b"GET / x HTTP/1.1\r\n\r\n");
    assert!(
        r.starts_with("HTTP/1.1 400 Bad request syntax ('GET / x HTTP/1.1')\r\n"),
        "{r}"
    );
    // No usable version: the page alone, as an HTTP/0.9 response.
    for (req, msg) in [
        (&b"GET / HTTP/2.0\r\n\r\n"[..], "Invalid HTTP version (2.0)"),
        (b"GET / HTTPX\r\n\r\n", "Bad request version ('HTTPX')"),
        (b"GARBAGE\r\n\r\n", "Bad request syntax ('GARBAGE')"),
        (b"POST /\r\n\r\n", "Bad HTTP/0.9 request type ('POST')"),
    ] {
        let r = raw(p, req);
        assert!(r.starts_with("<!DOCTYPE HTML>"), "{r}");
        assert!(r.contains(&format!("<p>Message: {msg}.</p>")), "{r}");
    }
    // An HTTP/0.9 GET has no Host header, so it is refused (body only).
    assert_eq!(
        raw(p, b"GET /\r\n\r\n"),
        "{\"error\": \"forbidden host or cross-site request\"}"
    );
    // A non-ASCII token makes the reference's compare_digest raise: the connection just closes.
    let r = raw(
        p,
        format!("GET /api/bootstrap HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n")
            .as_bytes()
            .iter()
            .chain(b"X-Spine-Token: \xe9\r\n\r\n")
            .copied()
            .collect::<Vec<u8>>()
            .as_slice(),
    );
    assert_eq!(r, "");
}

/// `link.sock` lives in the runtime directory however deep the repository is: it is bound and
/// reached relative to that directory, so `sun_path`'s ~104-byte limit doesn't apply.
#[test]
fn spine_link_works_in_a_deeply_nested_repository() {
    let repo = TempRepo::new();
    let deep = repo.root.join("a".repeat(60)).join("b".repeat(60));
    std::fs::create_dir_all(deep.join(".git")).unwrap();
    let root = deep.to_string_lossy().into_owned();
    let paths = spine_spec::paths::Paths::new(&deep, None).unwrap();
    assert!(paths.link_sock.as_os_str().len() > 110, "not deep enough");
    let mut child = std::process::Command::new(bin())
        .args(["serve", "--root", &root, "--status", "off"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    while !first.ends_with("}\n") {
        assert_ne!(stdout.read_line(&mut first).unwrap(), 0, "serve exited");
    }
    let linked = spine(&["link", "--root", &root], None);
    let ok = linked.status.code() == Some(0);
    let _ = spine(&["stop", "--root", &root], None);
    child.wait().unwrap();
    assert!(ok, "{}", String::from_utf8_lossy(&linked.stderr));
    assert!(
        stdout_json(&linked)["url"]
            .as_str()
            .unwrap()
            .contains("/#c=")
    );
    assert!(!paths.link_sock.exists());
}

#[test]
fn hints_for_a_named_spec_carry_its_name() {
    let repo = TempRepo::new();
    let root = repo.root_str();
    let mut child = std::process::Command::new(bin())
        .args([
            "serve", "--root", &root, "--name", "billing", "--status", "off",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    while !first.ends_with("}\n") {
        assert_ne!(stdout.read_line(&mut first).unwrap(), 0, "serve exited");
    }
    let served: Value = serde_json::from_str(&first).unwrap();
    let port = u16::try_from(served["port"].as_u64().unwrap()).unwrap();
    let named = "`spine link --name billing`";
    // Checked before stopping, and the failure kept until the server is stopped.
    let checks = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(served["link"].as_str().unwrap().contains(named), "{served}");
        let linked = stdout_json(&spine(
            &["link", "--root", &root, "--name", "billing"],
            None,
        ));
        assert!(linked["link"].as_str().unwrap().contains(named), "{linked}");
        let status = stdout_json(&spine(
            &["status", "--root", &root, "--name", "billing"],
            None,
        ));
        assert!(
            status["server"]["link"].as_str().unwrap().contains(named),
            "{status}"
        );
        let page = String::from_utf8(request(port, "GET", "/", &[], None).body).unwrap();
        assert!(page.contains(r#"<meta name="spine-link" content="spine link --name billing">"#));
        let r = post(port, "/api/pair", &json!({"code": "never-issued"}), &[]);
        let err: Value = serde_json::from_slice(&r.body).unwrap();
        assert!(err["error"].as_str().unwrap().contains(named), "{err}");
    }));
    let _ = spine(&["stop", "--root", &root, "--name", "billing"], None);
    child.wait().unwrap();
    checks.unwrap();
    let after = spine(&["link", "--root", &root, "--name", "billing"], None);
    assert_eq!(after.status.code(), Some(1));
    let err = String::from_utf8_lossy(&after.stdout).into_owned()
        + &String::from_utf8_lossy(&after.stderr);
    assert!(err.contains("`spine serve --name billing`"), "{err}");
}

/// The default spec's page is the shipped page, byte for byte.
#[test]
fn the_default_page_is_the_shipped_page() {
    assert_eq!(
        spine_spec::server::ui_html("spine link"),
        spine_spec::UI_HTML
    );
    assert!(
        spine_spec::server::ui_html("spine link --name x")
            .contains(r#"content="spine link --name x""#)
    );
}
