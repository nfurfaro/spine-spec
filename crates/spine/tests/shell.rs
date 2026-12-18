//! The store, the ledger guard, notes, named specs and Rex nudges (ported from the reference's
//! `TestShell`).

mod common;

use common::*;
use serde_json::{Value, json};
use spine_core::{Actor, State, apply};
use spine_spec::clock::FixedClock;
use spine_spec::error::Error;
use spine_spec::notes::{read_notes, set_note};
use spine_spec::paths::Paths;
use spine_spec::rex::{Nudger, format_rex_nudge};
use spine_spec::runtime::Runtime;
use spine_spec::store::{LedgerStatus, Store, ledger_status};
use spine_wire::{LedgerFormat, Schema, encode_entry, make_entry, parse_command, render_ledger};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn status_of(paths: &Paths, store: &Store) -> LedgerStatus {
    let (lines, st) = store.load().unwrap();
    ledger_status(paths, &lines, &st).unwrap()
}

#[test]
fn runtime_dir_private_and_ignored() {
    let repo = TempRepo::new();
    let paths = repo.paths();
    agent(&Store::new(paths.clone()), draft());
    assert_eq!(mode(&paths.runtime), 0o700);
    assert_eq!(mode(&paths.spine_dir), 0o700);
    assert_eq!(read(&paths.spine_dir.join(".gitignore")), "*\n");
    assert!(paths.log.exists());
}

/// Run by `concurrent_writers_across_processes` in child processes; a no-op otherwise.
#[test]
fn child_writer() {
    let (Ok(root), Ok(k)) = (
        std::env::var("SPINE_TEST_CHILD_ROOT"),
        std::env::var("SPINE_TEST_CHILD_K"),
    ) else {
        return;
    };
    let store = Store::new(Paths::new(Path::new(&root), None).unwrap());
    for i in 0..15 {
        let cmd = json!({"type": "send_message", "kind": "proposal", "ref": "draft", "text": "x",
                         "client_msg_id": format!("proc{k}-{i:05}")});
        user(&store, cmd);
    }
}

#[test]
fn concurrent_writers_across_processes() {
    let repo = TempRepo::new();
    let paths = repo.paths();
    agent(&Store::new(paths.clone()), draft());
    agent(
        &Store::new(paths.clone()),
        json!({"type": "set_phase", "to": "adversary"}),
    );
    let exe = std::env::current_exe().unwrap();
    let children: Vec<_> = (0..4)
        .map(|k| {
            std::process::Command::new(&exe)
                .args(["--exact", "child_writer", "--test-threads=1", "--quiet"])
                .env("SPINE_TEST_CHILD_ROOT", &repo.root)
                .env("SPINE_TEST_CHILD_K", k.to_string())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut c in children {
        assert!(c.wait().unwrap().success());
    }
    let (lines, st) = Store::new(paths).load().unwrap();
    assert_eq!(lines.len(), 2 + 60);
    let seqs: Vec<u64> = st.messages.iter().map(|m| m.seq).collect();
    assert_eq!(seqs, (1..=60).collect::<Vec<u64>>());
}

#[test]
fn partial_line_fails_loudly() {
    let repo = TempRepo::new();
    let paths = repo.paths();
    agent(&Store::new(paths.clone()), draft());
    let good = std::fs::read(&paths.log).unwrap();
    let mut data = good.clone();
    data.extend_from_slice(b"{\"v\":1");
    std::fs::write(&paths.log, data).unwrap();
    let err = Store::new(paths.clone()).load().unwrap_err();
    assert!(err.is_corrupt(), "{err:?}");
    assert!(
        err.message().ends_with(
            "ends with a partial line (interrupted write?). Fix or truncate it by hand."
        )
    );
    // A blank line is corruption too, and the CLI says so with exit code 3.
    let mut data = good;
    data.extend_from_slice(b"\n");
    std::fs::write(&paths.log, data).unwrap();
    let out = spine(&["status", "--root", &repo.root_str()], None);
    assert_eq!(out.status.code(), Some(3));
    assert!(
        stderr_json(&out)["message"]
            .as_str()
            .unwrap()
            .ends_with("line 2 is blank")
    );
}

#[test]
fn ledger_status_and_render_guard() {
    let repo = TempRepo::new();
    let paths = repo.paths();
    let store = Store::new(paths.clone());
    let root = repo.root_str();
    agent(&store, draft());
    assert_eq!(status_of(&paths, &store), LedgerStatus::Missing);
    let r = spine(&["render", "--root", &root], None);
    assert_eq!(r.status.code(), Some(0));
    assert_eq!(stdout_json(&r)["was"], "missing");
    assert_eq!(status_of(&paths, &store), LedgerStatus::InSync);
    agent(&store, json!({"type": "set_phase", "to": "adversary"}));
    // A phase move inside DRAFT doesn't change the rendered ledger.
    assert_eq!(status_of(&paths, &store), LedgerStatus::InSync);
    let mut renamed = draft();
    renamed["title"] = Value::from("Renamed");
    agent(&store, renamed);
    assert_eq!(status_of(&paths, &store), LedgerStatus::Stale(1));
    let edited = read(&paths.ledger) + "\n| D1 | hand edit |\n";
    std::fs::write(&paths.ledger, edited).unwrap();
    assert_eq!(status_of(&paths, &store), LedgerStatus::Foreign);
    let refused = spine(&["render", "--root", &root], None);
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(stderr_json(&refused)["error"], "SpineRejected");
    let adopt = spine(&["render", "--root", &root, "--adopt"], None);
    assert_eq!(adopt.status.code(), Some(0));
    assert_eq!(stdout_json(&adopt)["was"], "foreign");
    assert_eq!(status_of(&paths, &store), LedgerStatus::InSync);
    // CRLF line endings read as the same text (universal newlines).
    std::fs::write(&paths.ledger, read(&paths.ledger).replace('\n', "\r\n")).unwrap();
    assert_eq!(status_of(&paths, &store), LedgerStatus::InSync);
}

#[test]
fn format1_ledger_is_stale_not_foreign() {
    let repo = TempRepo::new();
    let paths = repo.paths();
    let mut st = State::new();
    let mut log: Vec<String> = Vec::new();
    for raw in [
        draft(),
        json!({"type": "set_phase", "to": "adversary"}),
        json!({"type": "set_evidence", "item_id": "P1", "label": "DST/fuzzed", "detail": "x"}),
    ] {
        let cmd = parse_command(&raw, Actor::Agent, Schema::V1).unwrap();
        let (next, out) = apply(&st, &cmd, &t0()).unwrap();
        let mut entry = make_entry(log.len() as u64 + 1, Actor::Agent, &raw, &t0(), &out);
        entry["v"] = Value::from(1);
        log.push(encode_entry(&entry));
        st = next;
    }
    std::fs::create_dir_all(&paths.spec_dir).unwrap();
    std::fs::write(&paths.log, log.join("\n") + "\n").unwrap();
    let old = render_ledger(&st, &paths.log_name(), LedgerFormat::V1);
    assert!(old.contains("| P1 | Replay is deterministic | DST | DST/fuzzed |"));
    std::fs::write(&paths.ledger, &old).unwrap();
    let store = Store::new(paths.clone());
    let (lines, state) = store.load().unwrap();
    let ls = ledger_status(&paths, &lines, &state).unwrap();
    assert_eq!(ls, LedgerStatus::Stale(3));
    assert_eq!(
        ls.to_json(&paths),
        json!({"status": "stale", "path": paths.ledger.to_string_lossy(), "matches_entry": 3})
    );
    let r = spine(&["render", "--root", &repo.root_str()], None);
    assert_eq!(r.status.code(), Some(0)); // no --adopt needed
    assert!(
        read(&paths.ledger)
            .contains("| P1 | Replay is deterministic | DST | chat-elicited | DST/fuzzed |")
    );
    agent(
        &store,
        ev("P1", "spec", "quint-simulated", "observed: cmd --seed=1"),
    ); // v2 after the v1 prefix
    let (lines, _) = store.load().unwrap();
    let versions: Vec<i64> = lines
        .iter()
        .map(|l| {
            serde_json::from_str::<Value>(l).unwrap()["v"]
                .as_i64()
                .unwrap()
        })
        .collect();
    assert_eq!(versions, vec![1, 1, 1, 2]);
    assert!(matches!(status_of(&paths, &store), LedgerStatus::Stale(_)));
}

#[test]
fn notes_are_validated_and_never_logged() {
    let repo = TempRepo::new();
    let paths = repo.paths();
    let s = |v: &str| Value::from(v);
    set_note(
        &paths,
        Some(&s("C1")),
        Some(&s("remember to ask about tombstones")),
    )
    .unwrap();
    let notes = read_notes(&paths).unwrap();
    assert_eq!(
        Value::Object(notes),
        json!({"C1": "remember to ask about tombstones"})
    );
    assert_eq!(mode(&paths.notes), 0o600);
    assert!(!paths.log.exists());
    for bad in [s("../x"), s(""), s("C1/../../"), Value::from(5)] {
        let e = set_note(&paths, Some(&bad), Some(&s("x"))).unwrap_err();
        assert_eq!(e.kind_name(), "SpineInvalid", "{bad}");
    }
    let too_long = "x".repeat(spine_core::MAX_TEXT + 1);
    assert_eq!(
        set_note(&paths, Some(&s("draft")), Some(&s(&too_long)))
            .unwrap_err()
            .kind_name(),
        "SpineInvalid"
    );
    // Blank text clears; the file is sorted, indented and ASCII-escaped like the reference's.
    set_note(&paths, Some(&s("T2")), Some(&s("é"))).unwrap();
    assert_eq!(
        read(&paths.notes),
        "{\n  \"C1\": \"remember to ask about tombstones\",\n  \"T2\": \"\\u00e9\"\n}\n"
    );
    set_note(&paths, Some(&s("C1")), Some(&s("  "))).unwrap();
    assert_eq!(
        Value::Object(read_notes(&paths).unwrap()),
        json!({"T2": "é"})
    );
}

#[test]
fn rex_nudge_is_a_sanitized_comment() {
    let p = Paths::new(Path::new("/tmp/re po"), None).unwrap();
    let line = format_rex_nudge(
        3,
        "challenge",
        Some("C1;rm -rf ~\x1b]52;c;evil\x07\n"),
        &p,
        false,
        "/opt/spine bin/spine",
    );
    assert!(
        line.starts_with("# [spine] #3 (challenge) on C1rm-rf"),
        "{line}"
    );
    assert!(!line.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f));
    assert!(line.contains(&format!("'{}'", p.root.display()))); // spaces stay quoted
    assert!(line.contains("'/opt/spine bin/spine' inbox"));
    let r = Paths::new(Path::new("/r"), None).unwrap();
    assert!(format_rex_nudge(1, "$(boom)", None, &r, false, "spine").contains("(message) on -"));
    let named = Paths::new(Path::new("/r"), Some("relay")).unwrap();
    let line = format_rex_nudge(2, "ruling", Some("T4"), &named, false, "/bin/spine");
    assert!(line.starts_with("# [spine:relay] #2 (ruling) on T4"));
    assert!(line.ends_with("inbox --root /r --name relay --claim"));
}

#[derive(Default)]
struct FakeRex {
    sent: Mutex<Vec<String>>,
}

impl Nudger for FakeRex {
    fn send(&self, line: &str) {
        self.sent.lock().unwrap().push(line.to_string());
    }
}

fn wait_for(rex: &FakeRex, n: usize) -> usize {
    let deadline = Instant::now() + Duration::from_secs(2);
    while rex.sent.lock().unwrap().len() < n && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(50));
    rex.sent.lock().unwrap().len()
}

#[test]
fn lapsed_claim_nudge_and_renudge_once() {
    let repo = TempRepo::new();
    let paths = repo.paths();
    let line = format_rex_nudge(3, "challenge", Some("C2"), &paths, true, "spine");
    assert!(line.starts_with("# [spine] #3 (challenge, claim lapsed) on C2 -- run: "));
    let rex = Arc::new(FakeRex::default());
    let rt = Runtime::new(
        paths,
        Some(rex.clone() as Arc<dyn Nudger>),
        None,
        Arc::new(FixedClock {
            epoch: 1_767_225_600,
        }),
        "spine".into(),
    );
    let lapsed = vec![(
        3,
        T0.to_string(),
        "challenge".to_string(),
        Some("C2".to_string()),
    )];
    rt.nudge_lapsed(&lapsed).unwrap();
    rt.nudge_lapsed(&lapsed).unwrap(); // same lapse: no second nudge
    assert_eq!(wait_for(&rex, 1), 1);
    assert!(rex.sent.lock().unwrap()[0].contains("claim lapsed"));
    // A later lapse of a new claim nudges again.
    rt.nudge_lapsed(&[(
        3,
        "2026-01-01T00:20:00+00:00".to_string(),
        "challenge".to_string(),
        Some("C2".to_string()),
    )])
    .unwrap();
    assert_eq!(wait_for(&rex, 2), 2);
}

#[test]
fn a_fresh_waiter_suppresses_nudges() {
    let repo = TempRepo::new();
    let paths = repo.paths();
    paths.ensure_runtime().unwrap();
    std::fs::write(paths.waiters.join("123.json"), "{\"pid\": 123}").unwrap();
    std::fs::write(paths.waiters.join(".json"), "{}").unwrap(); // no suffix: not a heartbeat
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    assert_eq!(spine_spec::runtime::fresh_waiters(&paths, now).unwrap(), 1);
    assert_eq!(
        spine_spec::runtime::fresh_waiters(&paths, now + 7.0).unwrap(),
        0
    );
    let rex = Arc::new(FakeRex::default());
    let rt = Runtime::new(
        paths,
        Some(rex.clone() as Arc<dyn Nudger>),
        None,
        Arc::new(spine_spec::clock::SystemClock),
        "spine".into(),
    );
    rt.nudge_lapsed(&[(1, T0.to_string(), "proposal".to_string(), None)])
        .unwrap();
    assert_eq!(wait_for(&rex, 1), 0);
}

#[test]
fn named_specs_are_isolated() {
    let repo = TempRepo::new();
    let (default, billing) = (repo.paths(), repo.named("billing"));
    assert_eq!(
        (billing.log_name(), billing.ledger_name()),
        ("billing.events.jsonl".into(), "billing_ledger.md".into())
    );
    assert_eq!(
        (default.log_name(), default.ledger_name()),
        ("ledger.events.jsonl".into(), "ledger.md".into())
    );
    agent(&Store::new(billing.clone()), draft());
    assert!(
        !default.log.exists(),
        "a named spec must not touch the default log"
    );
    assert_eq!(Store::new(default.clone()).load().unwrap().1.title, "");
    assert_ne!(default.runtime, billing.runtime);
    assert_eq!(read(&repo.root.join(".spine/.gitignore")), "*\n");
    for bad in ["../x", "Billing", "ledger", "default", &"a".repeat(41), ""] {
        let e = Paths::new(&repo.root, Some(bad)).unwrap_err();
        assert!(
            matches!(e, Error::Spine(spine_core::SpineError::Invalid(_))),
            "{bad}"
        );
    }
    let r = spine(
        &["render", "--root", &repo.root_str(), "--name", "billing"],
        None,
    );
    assert_eq!(r.status.code(), Some(0));
    assert!(read(&billing.ledger).contains("from billing.events.jsonl"));
    assert!(!default.ledger.exists());
}

#[test]
fn a_browser_message_nudges_the_agent_when_nobody_waits() {
    let repo = TempRepo::new();
    let paths = repo.paths();
    let store = Store::new(paths.clone());
    agent(&store, draft());
    agent(&store, json!({"type": "set_phase", "to": "adversary"}));
    let rex = Arc::new(FakeRex::default());
    let rt = Runtime::new(
        paths,
        Some(rex.clone() as Arc<dyn Nudger>),
        None,
        Arc::new(spine_spec::clock::SystemClock),
        "/bin/spine".into(),
    );
    let msg = json!({"type": "send_message", "kind": "challenge", "ref": "P1", "text": "why?", "client_msg_id": "nudge-0001"});
    let out = rt.user_command(Some(&msg)).unwrap();
    assert_eq!(out.wake_seqs, vec![1]);
    assert_eq!(wait_for(&rex, 1), 1);
    let line = rex.sent.lock().unwrap()[0].clone();
    assert_eq!(
        line,
        format!(
            "# [spine] #1 (challenge) on P1 -- run: /bin/spine inbox --root {} --claim",
            repo.root.display()
        )
    );
    // An idempotent retry wakes nothing.
    assert!(rt.user_command(Some(&msg)).unwrap().duplicate);
    assert_eq!(wait_for(&rex, 2), 1);
}

#[test]
fn watch_tick_broadcasts_changes_and_updates_terminal_status() {
    let repo = TempRepo::new();
    let paths = repo.paths();
    let store = Store::new(paths.clone());
    agent(&store, draft());
    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let term = Buf::default();
    let status = spine_spec::status::StatusWriter::new(
        Box::new(term.clone()) as Box<dyn std::io::Write + Send>,
        &paths,
    )
    .unwrap();
    let rt = Runtime::new(
        paths,
        None,
        Some(Arc::new(status)),
        Arc::new(spine_spec::clock::SystemClock),
        "spine".into(),
    );
    let (_, rx) = rt.register().unwrap();
    rt.tick().unwrap();
    let first = rx.try_recv().unwrap();
    assert!(first.starts_with("data: {\"state\": {") && first.ends_with("}\n\n"));
    rt.tick().unwrap(); // nothing changed: nothing sent
    assert!(rx.try_recv().is_err());
    agent(&store, json!({"type": "set_phase", "to": "adversary"}));
    rt.tick().unwrap();
    assert!(rx.try_recv().unwrap().contains("\"phase\": \"adversary\""));
    let written = String::from_utf8(term.0.lock().unwrap().clone()).unwrap();
    assert_eq!(
        written.matches("\x1b]7501;state=idle:id=spine:").count(),
        2,
        "{written:?}"
    );
    // A corrupt log is shown, not raised.
    std::fs::OpenOptions::new()
        .append(true)
        .open(repo.paths().log)
        .and_then(|mut f| std::io::Write::write_all(&mut f, b"{bad\n"))
        .unwrap();
    rt.tick().unwrap();
    let snap: Value = serde_json::from_str(
        rx.try_recv()
            .unwrap()
            .trim_start_matches("data: ")
            .trim_end(),
    )
    .unwrap();
    assert_eq!(snap["state"], Value::Null);
    assert!(
        snap["error"]
            .as_str()
            .unwrap()
            .starts_with("log line 3: not valid JSON")
    );
    assert!(
        String::from_utf8(term.0.lock().unwrap().clone())
            .unwrap()
            .contains("state=error")
    );
    // A slow client (full queue) is dropped.
    let (_, slow) = rt.register().unwrap();
    for _ in 0..17 {
        rt.broadcast().unwrap();
    }
    let mut got = 0;
    while slow.try_recv().is_ok() {
        got += 1;
    }
    assert_eq!(got, 16);
}
