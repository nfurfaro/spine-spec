//! OSC 7501 terminal status (the shell writer) and the Rex pane adapter (ported from the
//! reference's `TestProgramStatus` shell-level tests).

mod common;

use common::*;
use spine_core::{ProgramState, ProgramStatus};
use spine_spec::clock::SystemClock;
use spine_spec::paths::Paths;
use spine_spec::rex::{RexTarget, rex_pane_argv};
use spine_spec::status::{StatusWriter, current_program_status, status_record_id};
use spine_spec::store::Store;
use spine_wire::encode_osc7501;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// A cloneable in-memory terminal.
#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Buf {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

fn st(state: ProgramState, msg: &str) -> ProgramStatus {
    ProgramStatus {
        state,
        title: "t".into(),
        msg: msg.into(),
    }
}

#[test]
fn writer_dedupes_and_reports_a_corrupt_log() {
    let repo = TempRepo::new();
    let paths = repo.named("billing");
    let store = Store::new(paths.clone());
    agent(&store, draft());
    let out = Buf::default();
    let w = StatusWriter::new(out.clone(), &paths).unwrap();
    assert_eq!(w.record_id, "spine/billing");
    let clock = SystemClock;
    w.update(Some(&current_program_status(&store, &clock).unwrap()))
        .unwrap();
    w.update(Some(&current_program_status(&store, &clock).unwrap()))
        .unwrap();
    assert_eq!(out.text().matches("\x1b]7501;").count(), 1);
    assert!(out.text().contains("state=idle"));
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&paths.log)
        .unwrap();
    f.write_all(b"not json\n").unwrap();
    w.update(Some(&current_program_status(&store, &clock).unwrap()))
        .unwrap();
    assert!(out.text().contains("state=error"));
    w.update(None).unwrap();
    assert!(
        out.text()
            .ends_with("\x1b]7501;state=clear:id=spine/billing\x1b\\")
    );
}

#[test]
fn every_legal_name_gets_a_legal_distinct_record_id() {
    let long_a = format!("{}x", "a".repeat(39));
    let long_b = format!("{}y", "a".repeat(39));
    let r32 = "r".repeat(32);
    let r33 = "r".repeat(33);
    for name in [
        None,
        Some("billing"),
        Some(r32.as_str()),
        Some(r33.as_str()),
        Some(long_a.as_str()),
        Some(long_b.as_str()),
    ] {
        let rid = status_record_id(name);
        encode_osc7501(None, &rid).unwrap(); // errs on an illegal id
        let paths = Paths::new(Path::new("/tmp/spine-unused"), name).unwrap();
        StatusWriter::new(Buf::default(), &paths).unwrap();
    }
    assert_eq!(status_record_id(Some(&r32)), format!("spine/{r32}"));
    // Recorded from the reference: "spine/" + name[:23] + "-" + sha256(name).hexdigest()[:8]
    assert_eq!(
        status_record_id(Some(&r33)),
        "spine/rrrrrrrrrrrrrrrrrrrrrrr-83145e41"
    );
    assert_ne!(
        status_record_id(Some(&long_a)),
        status_record_id(Some(&long_b))
    );
}

#[test]
fn close_clears_once_and_later_ticks_write_nothing() {
    let out = Buf::default();
    let w =
        StatusWriter::new(out.clone(), &Paths::new(Path::new("/tmp/x"), None).unwrap()).unwrap();
    w.update(Some(&st(ProgramState::Done, "frozen"))).unwrap();
    w.close().unwrap();
    w.update(Some(&st(ProgramState::Done, "frozen again")))
        .unwrap(); // a watch tick racing shutdown
    assert!(out.text().ends_with("\x1b]7501;state=clear:id=spine\x1b\\"));
    assert_eq!(out.text().matches("\x1b]7501;").count(), 2);
}

struct Gone;

impl Write for Gone {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::BrokenPipe))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn vanished_terminal_disables_status_instead_of_raising() {
    let w = StatusWriter::new(Gone, &Paths::new(Path::new("/tmp/x"), None).unwrap()).unwrap();
    w.update(Some(&st(ProgramState::Idle, "m"))).unwrap(); // must not fail
    w.close().unwrap();
}

#[test]
fn rex_pane_nudges_the_agents_pane_not_its_own() {
    let paths = Paths::new(Path::new("/tmp/spine-unused"), Some("billing")).unwrap();
    let argv = rex_pane_argv(
        &paths,
        "session:abc",
        "block:agent",
        "below",
        30,
        false,
        true,
        "/bin/spine",
    )
    .unwrap();
    assert_eq!(&argv[..2], ["rex", "split"]);
    let dash = argv.iter().position(|a| a == "--").unwrap();
    let serve = &argv[dash + 1..];
    let after =
        |list: &[String], k: &str| list[list.iter().position(|a| a == k).unwrap() + 1].clone();
    assert_eq!(&serve[..2], ["/bin/spine", "serve"]);
    assert_eq!(after(serve, "--rex-block"), "block:agent");
    assert_eq!(after(serve, "--status"), "on");
    assert_eq!(after(serve, "--name"), "billing");
    assert_eq!(after(&argv, "--label"), "spine:billing");
    assert_eq!(after(&argv, "--ratio"), "30");
    let quiet = rex_pane_argv(
        &paths,
        "session:abc",
        "block:agent",
        "below",
        30,
        true,
        false,
        "/bin/spine",
    )
    .unwrap();
    assert!(!quiet[dash..].contains(&"--rex-block".to_string()));
    assert!(quiet.ends_with(&["--open".to_string()]));
    for (s, b, ratio) in [
        ("session:abc", "block;rm -rf", 30),
        ("session:abc", "block:agent", 95),
        ("-session", "block:agent", 30),
    ] {
        let e = rex_pane_argv(&paths, s, b, "below", ratio, false, true, "/bin/spine").unwrap_err();
        assert_eq!(e.kind_name(), "SpineInvalid");
    }
    assert!(RexTarget::new("s", "-b", true).is_err());
    assert!(RexTarget::new("s", "b:1", true).is_ok());
}

#[test]
fn pane_outside_rex_says_what_to_do_instead() {
    let repo = TempRepo::new();
    let r = spine_env(
        &["pane", "--root", &repo.root_str()],
        None,
        &[],
        &["REX_SESSION", "REX_BLOCK"],
    );
    assert_eq!(r.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&r.stderr).contains("serve --status on"));
}

/// A fake `rex` on PATH: `pane` runs `rex split ...`, which here starts the server itself (as the
/// new pane would) and prints Rex's JSON report.
#[test]
fn pane_runs_rex_split_and_waits_for_the_server() {
    let repo = TempRepo::new();
    let bindir = repo.root.join("bin");
    std::fs::create_dir_all(&bindir).unwrap();
    let log = repo.root.join("rex-argv.txt");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nwhile [ \"$1\" != \"--\" ]; do shift; done\nshift\n\"$@\" --port 0 >/dev/null 2>&1 &\necho '{{\"block\": \"b:2\"}}'\n",
        log.display()
    );
    let rex = bindir.join("rex");
    std::fs::write(&rex, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&rex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bindir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let root = repo.root_str();
    let r = spine_env(
        &["pane", "--root", &root, "--ratio", "40"],
        None,
        &[("PATH", &path), ("REX_SESSION", "s1"), ("REX_BLOCK", "b:1")],
        &[],
    );
    assert_eq!(
        r.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&r.stderr)
    );
    let out = stdout_json(&r);
    assert_eq!(out["rex"], serde_json::json!({"block": "b:2"}));
    assert_eq!(out["nudges"], true);
    // `pane` can't know the session key (it never leaves the server process): its `url` is the
    // key-less base, and `link` says how to get a one-time link.
    let url = out["url"].as_str().unwrap();
    assert!(
        url.starts_with("http://127.0.0.1:") && !url.contains('#'),
        "{url}"
    );
    assert!(
        out["link"].as_str().unwrap().contains("spine link"),
        "{out}"
    );
    let argv = read(&log);
    assert!(!argv.contains("#c=") && !argv.contains("token"), "{argv}");
    assert!(
        argv.contains("--rex-block\nb:1\n") && argv.contains("--ratio\n40\n"),
        "{argv}"
    );
    // A second pane is refused while that server runs; then stop it.
    let again = spine_env(
        &["pane", "--root", &root],
        None,
        &[("PATH", &path), ("REX_SESSION", "s1"), ("REX_BLOCK", "b:1")],
        &[],
    );
    assert_eq!(again.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&again.stderr).contains("is already running at"));
    let stop = spine(&["stop", "--root", &root], None);
    assert_eq!(stdout_json(&stop)["stopped"], true);
    // No polling: `stop` returns once the server has removed server.json.
    assert!(!repo.paths().server_json.exists());
}
