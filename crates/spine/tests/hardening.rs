//! Regression tests for the shell's hardening fixes: HTTP framing (no request smuggling), strict
//! header parsing, accept-loop resilience and the connection cap, thread-spawn failures, symlink
//! and ownership checks on the runtime directory and the ledger, `server.json` validation, server
//! identity before `stop` signals, one server per spec, and SSE broadcast ordering.
//!
//! These deliberately diverge from the Python reference (see DESIGN.md).

mod common;

use common::*;
use serde_json::{Value, json};
use spine_core::Timestamp;
use spine_spec::clock::{Clock, SystemClock};
use spine_spec::runtime::Runtime;
use spine_spec::store::Store;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// A `spine serve` child, killed on drop.
struct Served {
    child: Child,
    port: u16,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `spine serve --port 0 --status off` (through `sh -c` when `prefix` sets limits first).
fn serve_with(root: &str, prefix: Option<&str>) -> Served {
    let mut cmd = match prefix {
        Some(p) => {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", &format!("{p} && exec \"$0\" \"$@\""), bin()]);
            c
        }
        None => Command::new(bin()),
    };
    let mut child = cmd
        .args(["serve", "--root", root, "--port", "0", "--status", "off"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut text = String::new();
    loop {
        let mut l = String::new();
        assert!(out.read_line(&mut l).unwrap() > 0, "serve exited: {text}");
        text.push_str(&l);
        if l == "}\n" {
            break;
        }
    }
    let info: Value = serde_json::from_str(&text).unwrap();
    // Keep draining stdout so the server never blocks on it.
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut out, &mut std::io::sink());
    });
    Served {
        child,
        port: info["port"].as_u64().unwrap() as u16,
    }
}

fn serve(root: &str) -> Served {
    serve_with(root, None)
}

/// Everything the server sends until it closes the connection (or `wait` passes); and whether
/// it closed.
fn read_until_close(s: &mut TcpStream, wait: Duration) -> (String, bool) {
    s.set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let deadline = Instant::now() + wait;
    let mut out = Vec::new();
    let mut buf = [0u8; 65536];
    while Instant::now() < deadline {
        match s.read(&mut buf) {
            Ok(0) => return (String::from_utf8_lossy(&out).into_owned(), true),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            // A read with a timeout is not restarted after a signal: SIGCHLD from another test's
            // child exiting makes it fail with EINTR, which means "try again", not an error.
            Err(e)
                if e.kind() == ErrorKind::WouldBlock
                    || e.kind() == ErrorKind::TimedOut
                    || e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::ConnectionReset => {
                return (String::from_utf8_lossy(&out).into_owned(), true);
            }
            Err(e) => panic!("read: {e}"),
        }
    }
    (String::from_utf8_lossy(&out).into_owned(), false)
}

fn exchange(port: u16, data: &[u8]) -> (String, bool) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.write_all(data).unwrap();
    read_until_close(&mut s, Duration::from_secs(3))
}

/// Status lines, wherever they start (a response body has no trailing CRLF).
fn status_lines(resp: &str) -> Vec<&str> {
    resp.match_indices("HTTP/1.1 ")
        .map(|(i, _)| {
            let rest = &resp[i..];
            &rest[..rest.find("\r\n").unwrap_or(rest.len())]
        })
        .collect()
}

fn seeded_repo() -> TempRepo {
    let repo = TempRepo::new();
    let store = Store::new(repo.paths());
    agent(&store, draft());
    repo
}

// ---------------------------------------------------------------------------
// HTTP framing
// ---------------------------------------------------------------------------

#[test]
fn a_rejected_post_body_is_never_parsed_as_a_request() {
    let repo = seeded_repo();
    let s = serve(&repo.root_str());
    let p = s.port;
    let inner = format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n\r\n");
    let req = format!(
        "POST /api/command HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nOrigin: https://evil.example\r\n\
         Sec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: no-cors\r\nContent-Type: text/plain\r\n\
         Content-Length: {}\r\n\r\n{inner}",
        inner.len()
    );
    let (resp, closed) = exchange(p, req.as_bytes());
    assert_eq!(
        status_lines(&resp),
        ["HTTP/1.1 403 Forbidden"],
        "one response only: {resp}"
    );
    assert!(resp.contains("\r\nConnection: close\r\n"), "{resp}");
    assert!(closed, "the connection must close: {resp}");
    // The smuggled `GET /` was not served (only the page carries a CSP).
    assert!(!resp.contains("Content-Security-Policy"), "{resp}");
}

#[test]
fn transfer_encoding_is_refused_and_closes() {
    let repo = seeded_repo();
    let s = serve(&repo.root_str());
    let p = s.port;
    let req = format!(
        "POST /api/command HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nContent-Type: application/json\r\n\
         Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
    );
    let (resp, closed) = exchange(p, req.as_bytes());
    assert_eq!(status_lines(&resp).len(), 1, "{resp}");
    assert!(resp.starts_with("HTTP/1.1 400 "), "{resp}");
    assert!(resp.contains("\r\nConnection: close\r\n"), "{resp}");
    assert!(closed, "{resp}");
}

#[test]
fn a_get_with_a_body_closes_instead_of_reading_it_as_the_next_request() {
    let repo = seeded_repo();
    let s = serve(&repo.root_str());
    let p = s.port;
    let inner = format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n\r\n");
    let req = format!(
        "GET /nope HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nContent-Length: {}\r\n\r\n{inner}",
        inner.len()
    );
    let (resp, closed) = exchange(p, req.as_bytes());
    assert_eq!(status_lines(&resp), ["HTTP/1.1 404 Not Found"], "{resp}");
    assert!(resp.contains("\r\nConnection: close\r\n"), "{resp}");
    assert!(closed, "{resp}");
}

#[test]
fn malformed_header_lines_are_rejected() {
    let repo = seeded_repo();
    let s = serve(&repo.root_str());
    let p = s.port;
    for bad in [
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nNoColonHere\r\n\r\n"),
        format!("GET / HTTP/1.1\r\nHost : 127.0.0.1:{p}\r\n\r\n"),
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n X-Folded: y\r\n\r\n"),
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\n: empty-name\r\n\r\n"),
    ] {
        let (resp, closed) = exchange(p, bad.as_bytes());
        assert!(resp.starts_with("HTTP/1.1 400 "), "{bad:?} -> {resp}");
        assert!(resp.contains("\r\nConnection: close\r\n"), "{resp}");
        assert!(closed, "{resp}");
    }
}

// ---------------------------------------------------------------------------
// Accept loop, connection cap, threads
// ---------------------------------------------------------------------------

#[test]
fn running_out_of_descriptors_does_not_kill_the_server() {
    let repo = seeded_repo();
    let mut s = serve_with(&repo.root_str(), Some("ulimit -n 24"));
    let p = s.port;
    let held: Vec<TcpStream> = (0..40)
        .filter_map(|_| TcpStream::connect(("127.0.0.1", p)).ok())
        .collect();
    std::thread::sleep(Duration::from_millis(500));
    drop(held);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            s.child.try_wait().unwrap().is_none(),
            "the server exited when accept() ran out of descriptors"
        );
        let (resp, _) = exchange(
            p,
            format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        );
        if resp.starts_with("HTTP/1.1 200 OK") {
            break;
        }
        assert!(Instant::now() < deadline, "server never recovered: {resp}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn connections_over_the_cap_are_closed_at_once() {
    let repo = seeded_repo();
    let s = serve(&repo.root_str());
    let p = s.port;
    let held: Vec<TcpStream> = (0..64)
        .map(|_| TcpStream::connect(("127.0.0.1", p)).unwrap())
        .collect();
    let get = format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nConnection: close\r\n\r\n");
    let mut over = TcpStream::connect(("127.0.0.1", p)).unwrap();
    let _ = over.write_all(get.as_bytes());
    let (resp, closed) = read_until_close(&mut over, Duration::from_secs(3));
    assert!(
        closed && resp.is_empty(),
        "the 65th connection was served: {resp:.80}"
    );
    drop(held);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (resp, _) = exchange(p, get.as_bytes());
        if resp.starts_with("HTTP/1.1 200 OK") {
            break;
        }
        assert!(Instant::now() < deadline, "slots never freed");
        std::thread::sleep(Duration::from_millis(50));
    }
}

// Linux only: there RLIMIT_NPROC counts threads, so `ulimit -u 1` stops the server's first thread.
// On macOS it counts processes alone, the server starts normally, and the test would wait forever.
#[cfg(target_os = "linux")]
#[test]
fn a_thread_that_cannot_start_is_a_typed_error_and_server_json_is_removed() {
    if rustix::process::geteuid().is_root() {
        return; // RLIMIT_NPROC does not bind root
    }
    if !std::path::Path::new("/bin/bash").exists() {
        return; // `ulimit -u` is not POSIX sh
    }
    let repo = seeded_repo();
    let root = repo.root_str();
    let mut child = Command::new("/bin/bash")
        .args([
            "-c",
            "ulimit -u 1 && exec \"$0\" \"$@\"",
            bin(),
            "serve",
            "--root",
            &root,
            "--port",
            "0",
            "--status",
            "off",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Bounded: if the limit does not bind (an unusual kernel or sandbox), fail instead of hanging.
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("serve kept running under `ulimit -u 1`: the thread limit did not bind");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(70), "{stderr}");
    let err: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
    assert_eq!(err["error"], "RuntimeError", "{stderr}");
    assert!(!repo.paths().server_json.exists());
}

// ---------------------------------------------------------------------------
// Symlinks and ownership
// ---------------------------------------------------------------------------

#[test]
fn render_does_not_write_through_a_planted_temp_symlink() {
    let repo = seeded_repo();
    let root = repo.root_str();
    let victim_dir = TempRepo::new();
    let victim = victim_dir.root.join("victim.txt");
    std::fs::write(&victim, "precious\n").unwrap();
    let paths = repo.paths();
    std::os::unix::fs::symlink(&victim, paths.spec_dir.join(".ledger.md.tmp")).unwrap();
    let out = spine(&["render", "--root", &root], None);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(read(&victim), "precious\n");
    let meta = std::fs::symlink_metadata(&paths.ledger).unwrap();
    assert!(meta.file_type().is_file(), "ledger.md must be a real file");
    assert!(read(&paths.ledger).contains("Offline notes sync"));
}

#[test]
fn a_symlinked_spine_dir_is_refused() {
    let repo = TempRepo::new();
    let root = repo.root_str();
    let elsewhere = TempRepo::new();
    std::fs::set_permissions(&elsewhere.root, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&elsewhere.root, repo.root.join(".spine")).unwrap();
    let out = spine(
        &["do", "--root", &root, "--json", &draft().to_string()],
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("symlink"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mode = std::fs::metadata(&elsewhere.root)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o755, "the symlink target was chmodded");
    assert!(!elsewhere.root.join("default").exists());
    assert!(!elsewhere.root.join(".gitignore").exists());
}

#[test]
fn a_symlinked_gitignore_is_refused() {
    let repo = TempRepo::new();
    let root = repo.root_str();
    let elsewhere = TempRepo::new();
    let victim = elsewhere.root.join("created-by-spine");
    let spine_dir = repo.root.join(".spine");
    std::fs::create_dir(&spine_dir).unwrap();
    std::os::unix::fs::symlink(&victim, spine_dir.join(".gitignore")).unwrap();
    let out = spine(
        &["do", "--root", &root, "--json", &draft().to_string()],
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(
        !victim.exists(),
        "spine wrote through the .gitignore symlink"
    );
}

// ---------------------------------------------------------------------------
// server.json and stop
// ---------------------------------------------------------------------------

fn write_server_json(repo: &TempRepo, body: &Value) {
    let paths = repo.paths();
    std::fs::create_dir_all(&paths.runtime).unwrap();
    std::fs::write(&paths.server_json, body.to_string()).unwrap();
}

#[test]
fn a_non_positive_pid_is_a_corrupt_server_json() {
    let repo = seeded_repo();
    let root = repo.root_str();
    for pid in [json!(-2147483648i64), json!(0), json!(-7)] {
        write_server_json(
            &repo,
            &json!({"pid": pid, "url": "http://127.0.0.1:1", "port": 1}),
        );
        let out = spine(&["status", "--root", &root], None);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(70), "pid {pid}: {stderr}");
        assert!(stderr.contains("not a positive process id"), "{stderr}");
    }
    // Missing pid: the same (it used to probe our own process group).
    write_server_json(&repo, &json!({"url": "http://127.0.0.1:1"}));
    let out = spine(&["status", "--root", &root], None);
    assert_eq!(out.status.code(), Some(70));
}

#[test]
fn stop_does_not_signal_a_process_that_is_not_the_server() {
    let repo = seeded_repo();
    let root = repo.root_str();
    let mut bystander = Command::new("sleep").arg("30").spawn().unwrap();
    let closed_port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    write_server_json(
        &repo,
        &json!({"pid": bystander.id(), "port": closed_port, "url": format!("http://127.0.0.1:{closed_port}"), "server_id": "abc"}),
    );
    let out = spine(&["stop", "--root", &root], None);
    let got = stdout_json(&out);
    let alive = bystander.try_wait().unwrap().is_none();
    let _ = bystander.kill();
    let _ = bystander.wait();
    assert!(alive, "spine stop killed an unrelated process: {got}");
    assert_eq!(got["stopped"], false, "{got}");
    assert!(got["reason"].as_str().unwrap().contains("stale"), "{got}");
    assert!(!repo.paths().server_json.exists());
}

/// A stand-in for a server on its port: answers `GET /server-id` with `id`, forever.
fn fake_server_id(id: &'static str) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut c in l.incoming().flatten() {
            let mut buf = [0u8; 1024];
            let _ = c.read(&mut buf);
            let body = format!("{{\"server_id\": \"{id}\"}}");
            let _ = write!(
                c,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

#[test]
fn stop_removes_server_json_of_a_server_that_died_without_cleaning_up() {
    // The "server" (a `sleep`) dies on SIGTERM without removing server.json: `stop` notices the
    // pid is gone, removes the stale file, and reports the stop.
    let repo = seeded_repo();
    let root = repo.root_str();
    let child = Command::new("sleep").arg("30").spawn().unwrap();
    let pid = child.id();
    let reaper = std::thread::spawn(move || {
        let mut child = child;
        child.wait().unwrap()
    });
    let port = fake_server_id("abc");
    write_server_json(
        &repo,
        &json!({"pid": pid, "port": port, "url": format!("http://127.0.0.1:{port}"), "server_id": "abc"}),
    );
    let out = spine(&["stop", "--root", &root], None);
    assert_eq!(
        stdout_json(&out),
        json!({"ok": true, "stopped": true, "pid": pid})
    );
    assert!(!repo.paths().server_json.exists());
    assert!(!reaper.join().unwrap().success());
}

#[test]
fn stop_reports_a_server_that_does_not_shut_down() {
    // A "server" that ignores SIGTERM: `stop` waits its bounded 5 s, then says so (exit 1) and
    // leaves server.json alone.
    let repo = seeded_repo();
    let root = repo.root_str();
    let mut child = Command::new("sh")
        .args(["-c", "trap '' TERM; sleep 30"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(200)); // let the trap be installed
    let port = fake_server_id("abc");
    write_server_json(
        &repo,
        &json!({"pid": child.id(), "port": port, "url": format!("http://127.0.0.1:{port}"), "server_id": "abc"}),
    );
    let started = Instant::now();
    let out = spine(&["stop", "--root", &root], None);
    let waited = started.elapsed();
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let err = stderr_json(&out);
    assert_eq!(err["error"], "SpineRejected");
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("had not shut down within 5s"),
        "{err}"
    );
    assert!(
        waited >= Duration::from_secs(5) && waited < Duration::from_secs(9),
        "{waited:?}"
    );
    assert!(repo.paths().server_json.exists());
}

#[test]
fn only_one_of_several_concurrent_servers_starts() {
    let repo = seeded_repo();
    let root = repo.root_str();
    let children: Vec<Child> = (0..6)
        .map(|_| {
            Command::new(bin())
                .args(["serve", "--root", &root, "--port", "0", "--status", "off"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    // Each child either prints its server info (it started) or exits with an error.
    let (tx, rx) = mpsc::channel();
    let mut kids = Vec::new();
    for mut c in children {
        let mut out = BufReader::new(c.stdout.take().unwrap());
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut l = String::new();
            let started = out.read_line(&mut l).map(|n| n > 0).unwrap_or(false);
            let _ = tx.send(started);
            let _ = std::io::copy(&mut out, &mut std::io::sink());
        });
        kids.push(c);
    }
    let started = (0..6)
        .map(|_| rx.recv_timeout(Duration::from_secs(20)).unwrap())
        .filter(|s| *s)
        .count();
    for mut k in kids {
        let _ = k.kill();
        let _ = k.wait();
    }
    assert_eq!(started, 1, "{started} servers started for one spec");
}

// ---------------------------------------------------------------------------
// SSE broadcast ordering
// ---------------------------------------------------------------------------

/// The first `now()` from the thread named `slow` blocks until released (or 1 s passes), so
/// that thread's snapshot is taken before a log change but delivered after.
struct GateClock {
    gate: Mutex<Option<mpsc::Receiver<()>>>,
    entered: Mutex<Option<mpsc::Sender<()>>>,
}

impl Clock for GateClock {
    fn now(&self) -> Timestamp {
        if std::thread::current().name() == Some("slow") {
            if let Some(tx) = self.entered.lock().unwrap().take() {
                let _ = tx.send(());
                if let Some(rx) = self.gate.lock().unwrap().take() {
                    let _ = rx.recv_timeout(Duration::from_secs(1));
                }
            }
        }
        SystemClock.now()
    }
    fn wall_secs(&self) -> f64 {
        SystemClock.wall_secs()
    }
}

#[test]
fn a_stale_snapshot_never_overtakes_a_newer_one() {
    let repo = seeded_repo();
    let paths = repo.paths();
    let (go_tx, go_rx) = mpsc::channel();
    let (in_tx, in_rx) = mpsc::channel();
    let clock = Arc::new(GateClock {
        gate: Mutex::new(Some(go_rx)),
        entered: Mutex::new(Some(in_tx)),
    });
    let rt = Arc::new(Runtime::new(
        paths.clone(),
        None,
        None,
        clock,
        "/bin/spine".into(),
    ));
    let (_, events) = rt.register().unwrap();
    let slow = {
        let rt = Arc::clone(&rt);
        std::thread::Builder::new()
            .name("slow".into())
            .spawn(move || rt.broadcast().unwrap())
            .unwrap()
    };
    in_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    // The slow broadcast has loaded the old state; the agent changes the log; a fast broadcast.
    agent(
        &Store::new(paths),
        json!({"type": "set_phase", "to": "adversary"}),
    );
    let done = Arc::new(AtomicBool::new(false));
    let fast = {
        let rt = Arc::clone(&rt);
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            rt.broadcast().unwrap();
            done.store(true, Ordering::SeqCst);
        })
    };
    let until = Instant::now() + Duration::from_millis(300);
    while !done.load(Ordering::SeqCst) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = go_tx.send(());
    slow.join().unwrap();
    fast.join().unwrap();
    let msgs: Vec<String> = events.try_iter().collect();
    assert_eq!(msgs.len(), 2);
    let last: Value = serde_json::from_str(msgs[1].trim_start_matches("data: ").trim()).unwrap();
    assert_eq!(
        last["state"]["phase"], "adversary",
        "the last snapshot delivered is stale"
    );
}

// ---------------------------------------------------------------------------
// Deadlines and keep-alive (in-process server with short limits)
// ---------------------------------------------------------------------------

struct InProc {
    port: u16,
    token: String,
    stop: Arc<AtomicBool>,
    _repo: TempRepo,
}

impl Drop for InProc {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn in_process(limits: spine_spec::server::Limits) -> InProc {
    let repo = seeded_repo();
    agent(
        &Store::new(repo.paths()),
        json!({"type": "set_phase", "to": "adversary"}),
    );
    agent(&Store::new(repo.paths()), trace());
    let rt = Arc::new(Runtime::new(
        repo.paths(),
        None,
        None,
        Arc::new(SystemClock),
        "/bin/spine".into(),
    ));
    let token = "t".repeat(43);
    let server = spine_spec::server::Server::bind(
        0,
        rt,
        Arc::new(spine_spec::pair::Pairing::new(token.clone())),
        "id".into(),
        limits,
    )
    .unwrap();
    let port = server.port();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    std::thread::spawn(move || server.serve(&flag));
    InProc {
        port,
        token,
        stop,
        _repo: repo,
    }
}

/// A background `wait` must not outlive the session: when the server it saw goes away, it says so
/// and exits, and an unbounded `wait` that never sees a server gives up after a grace period.
#[test]
fn wait_ends_when_the_server_stops_or_never_comes() {
    let repo = TempRepo::new();
    let root = repo.root_str();
    let served = serve(&root);
    let waiter = std::thread::spawn({
        let root = root.clone();
        move || spine(&["wait", "--root", &root], None)
    });
    // Let the waiter see the server (its heartbeat appears once its loop runs), then stop it.
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::fs::read_dir(repo.paths().waiters)
        .map(|d| d.count())
        .unwrap_or(0)
        == 0
    {
        assert!(Instant::now() < deadline, "no heartbeat");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(600));
    let started = Instant::now();
    let stop = spine(&["stop", "--root", &root], None);
    assert_eq!(stdout_json(&stop)["stopped"], true);
    let out = waiter.join().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the waiter outlived the server by {:?}",
        started.elapsed()
    );
    assert_eq!(out.status.code(), Some(0));
    let v = stdout_json(&out);
    assert_eq!((&v["stopped"], &v["messages"]), (&json!(true), &json!([])));
    assert!(
        v["note"]
            .as_str()
            .unwrap()
            .starts_with("the server stopped")
    );
    assert_eq!(
        std::fs::read_dir(repo.paths().waiters).unwrap().count(),
        0,
        "the heartbeat is removed"
    );
    drop(served);

    // No server at all: a bounded wait still times out (exit 4, as before) ...
    let bounded = spine(&["wait", "--root", &root, "--timeout", "0.3"], None);
    assert_eq!(bounded.status.code(), Some(4));
    // ... and an unbounded one gives up after the grace period instead of waiting forever.
    let started = Instant::now();
    let unbounded = spine(&["wait", "--root", &root], None);
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(10) && took < Duration::from_secs(14),
        "{took:?}"
    );
    assert_eq!(unbounded.status.code(), Some(0));
    let v = stdout_json(&unbounded);
    assert_eq!(v["stopped"], true);
    assert!(
        v["note"]
            .as_str()
            .unwrap()
            .starts_with("no server is running")
    );
}

#[test]
fn a_trickled_request_head_hits_the_overall_deadline() {
    let s = in_process(spine_spec::server::Limits {
        head_deadline: Duration::from_secs(1),
        ..Default::default()
    });
    let mut c = TcpStream::connect(("127.0.0.1", s.port)).unwrap();
    let start = Instant::now();
    c.write_all(format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n", s.port).as_bytes())
        .unwrap();
    // Each header line arrives well within any per-read timeout; the head as a whole never ends.
    let mut closed = false;
    while start.elapsed() < Duration::from_secs(4) {
        std::thread::sleep(Duration::from_millis(200));
        if c.write_all(b"X-Slow: 1\r\n").is_err() {
            closed = true;
            break;
        }
        // Once the server has closed the connection, macOS refuses the socket option itself
        // (EINVAL) before any read can report end of stream; that is the close we are waiting for.
        if c.set_read_timeout(Some(Duration::from_millis(1))).is_err() {
            closed = true;
            break;
        }
        let mut b = [0u8; 1];
        if matches!(c.read(&mut b), Ok(0)) {
            closed = true;
            break;
        }
    }
    assert!(
        closed,
        "a trickled head kept the connection open past the deadline"
    );
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn keep_alive_continues_after_a_fully_read_post_body() {
    let s = in_process(spine_spec::server::Limits::default());
    let p = s.port;
    let mut c = TcpStream::connect(("127.0.0.1", p)).unwrap();
    let body = br#"{"target": "T1", "text": "hi"}"#;
    let req = format!(
        "POST /api/note HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nX-Spine-Token: {}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        s.token,
        body.len()
    );
    c.write_all(req.as_bytes()).unwrap();
    c.write_all(body).unwrap();
    let get = format!(
        "GET /api/bootstrap HTTP/1.1\r\nHost: 127.0.0.1:{p}\r\nX-Spine-Token: {}\r\nConnection: close\r\n\r\n",
        s.token
    );
    c.write_all(get.as_bytes()).unwrap();
    let (resp, closed) = read_until_close(&mut c, Duration::from_secs(5));
    assert!(closed);
    assert_eq!(
        status_lines(&resp),
        ["HTTP/1.1 200 OK", "HTTP/1.1 200 OK"],
        "{resp}"
    );
    assert!(
        !resp
            .split("\r\n\r\n")
            .next()
            .unwrap()
            .contains("Connection: close")
    );
    assert!(resp.contains("\"T1\": \"hi\""), "{resp}");
}
