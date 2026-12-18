//! The CLI contract: exit codes, `api`, `wait`, batches and inputs (ported from the reference's
//! `TestApiAndExitCodes`, plus the paths it exercised only by hand).

mod common;

use common::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[test]
fn exit_codes() {
    let repo = TempRepo::new();
    let root = repo.root_str();
    let run = |args: &[&str]| {
        let mut a = args.to_vec();
        a.extend(["--root", &root]);
        spine(&a, None)
    };
    let ok = run(&["do", "--json", &draft().to_string()]);
    assert_eq!(
        ok.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let rejected = run(&["do", "--json", &trace().to_string()]); // traces aren't shown in seed
    assert_eq!(rejected.status.code(), Some(1));
    assert_eq!(stderr_json(&rejected)["error"], "SpineRejected");
    let invalid = run(&["do", "--json", r#"{"type": "set_phase", "to": "nowhere"}"#]);
    assert_eq!(invalid.status.code(), Some(2));
    assert_eq!(stderr_json(&invalid)["error"], "SpineInvalid");
    let started = Instant::now();
    let timeout = run(&["wait", "--timeout", "0.3"]);
    assert_eq!(timeout.status.code(), Some(4));
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert_eq!(
        stdout_json(&timeout),
        json!({"timeout": true, "messages": []})
    );
    assert_eq!(
        std::fs::read_dir(repo.paths().waiters).unwrap().count(),
        0,
        "the heartbeat is removed"
    );
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(repo.paths().log)
        .unwrap();
    std::io::Write::write_all(&mut f, b"{not json\n").unwrap();
    let corrupt = run(&["status"]);
    assert_eq!(corrupt.status.code(), Some(3));
    assert_eq!(
        stderr_json(&corrupt),
        json!({"ok": false, "error": "SpineCorrupt",
               "message": "log line 2: not valid JSON (Expecting property name enclosed in double quotes)"})
    );
    // stderr is `json.dumps` with default separators, one line.
    assert!(
        String::from_utf8_lossy(&corrupt.stderr)
            .starts_with("{\"ok\": false, \"error\": \"SpineCorrupt\", ")
    );
    // Usage errors are argparse's: exit 2 with a usage line.
    let usage = spine(&["serve", "--port", "x"], None);
    assert_eq!(usage.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&usage.stderr)
            .contains("spine serve: error: argument --port: invalid int value: 'x'")
    );
    // A list-typed `type` is an unknown command type (the reference raised an uncaught TypeError).
    let listy = run(&["do", "--json", r#"{"type": ["x"]}"#]);
    assert_eq!(listy.status.code(), Some(2));
    assert_eq!(stderr_json(&listy)["error"], "SpineInvalid");
    // Anything the shell does not classify (here an OS error) exits 70 with the one-line JSON.
    let missing = run(&["do", "--file", "/nonexistent/spine-cmd.json"]);
    assert_eq!(missing.status.code(), Some(70));
    assert_eq!(
        stderr_json(&missing),
        json!({"ok": false, "error": "FileNotFoundError",
               "message": "[Errno 2] No such file or directory: '/nonexistent/spine-cmd.json'"})
    );
    assert_eq!(String::from_utf8_lossy(&missing.stderr).lines().count(), 1);
}

#[test]
fn api_cli() {
    let r = spine(&["api", "list"], None);
    assert_eq!(r.status.code(), Some(0));
    let listing = stdout_json(&r);
    let types: Vec<&str> = listing["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["type"].as_str().unwrap())
        .collect();
    let specs: Vec<&str> = spine_wire::COMMAND_SPECS
        .iter()
        .map(|s| s.ty.as_str())
        .collect();
    assert_eq!(types, specs);
    assert_eq!(
        listing["exit_codes"],
        json!({"0": "ok", "1": "rejected", "2": "invalid", "3": "corrupt log", "4": "timed out", "70": "internal error"})
    );
    let r = spine(&["api", "describe", "push_trace"], None);
    assert_eq!(stdout_json(&r)["example"]["type"], "push_trace");
    let r = spine(&["api", "describe", "nope"], None);
    assert_eq!(r.status.code(), Some(2));
    assert_eq!(
        stderr_json(&r)["message"],
        "unknown command type 'nope'; `api list` shows them"
    );
    let r = spine(&["api", "describe"], None);
    assert_eq!(
        stderr_json(&r)["message"],
        "unknown command type None; `api list` shows them"
    );
    let r = spine(&["api", "list", "push_trace"], None);
    assert_eq!(r.status.code(), Some(2));
}

#[test]
fn batches_stop_at_the_first_failure_and_say_where() {
    let repo = TempRepo::new();
    let root = repo.root_str();
    let batch = json!([draft(), {"type": "set_phase", "to": "adversary"}, {"type": "set_phase", "to": "nowhere"}, trace()]);
    let r = spine(&["do", "--root", &root], Some(&batch.to_string()));
    assert_eq!(r.status.code(), Some(2));
    let msg = stderr_json(&r)["message"].as_str().unwrap().to_string();
    assert!(
        msg.starts_with("command 2 of 4 failed (2 applied): "),
        "{msg}"
    );
    let status = stdout_json(&spine(&["status", "--root", &root], None));
    assert_eq!(status["phase"], "adversary");
    assert_eq!(status["log_entries"], 2);
    let r = spine(
        &[
            "do",
            "--root",
            &root,
            "--json",
            &json!([trace()]).to_string(),
        ],
        None,
    );
    let out = stdout_json(&r);
    assert_eq!(
        out,
        json!({"ok": true, "results": [{"type": "push_trace", "assigned": ["T1"]}], "phase": "adversary", "current_trace": "T1"})
    );
    // Exact bytes: `json.dumps(indent=2, ensure_ascii=False)` and a newline.
    assert_eq!(
        String::from_utf8(r.stdout).unwrap(),
        "{\n  \"ok\": true,\n  \"results\": [\n    {\n      \"type\": \"push_trace\",\n      \"assigned\": [\n        \"T1\"\n      ]\n    }\n  ],\n  \"phase\": \"adversary\",\n  \"current_trace\": \"T1\"\n}\n"
    );
    let bad = spine(&["do", "--root", &root, "--json", "{nope"], None);
    assert_eq!(
        stderr_json(&bad)["message"],
        "command is not valid JSON: Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"
    );
}

#[test]
fn wait_claims_a_pending_message_and_inbox_shows_it_first() {
    let repo = TempRepo::new();
    let root = repo.root_str();
    let store = spine_spec::store::Store::new(repo.paths());
    agent(&store, draft());
    agent(&store, json!({"type": "set_phase", "to": "adversary"}));
    let waiter = std::thread::spawn({
        let root = root.clone();
        move || spine(&["wait", "--root", &root, "--timeout", "20"], None)
    });
    // The waiter's heartbeat appears while it listens.
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::fs::read_dir(repo.paths().waiters)
        .map(|d| d.count())
        .unwrap_or(0)
        == 0
    {
        assert!(Instant::now() < deadline, "no heartbeat");
        std::thread::sleep(Duration::from_millis(20));
    }
    let now = spine_spec::clock::Clock::now(&spine_spec::clock::SystemClock);
    store
        .transact(spine_core::Actor::User, Some(&json!({"type": "send_message", "kind": "challenge", "ref": "P1", "text": "why?", "client_msg_id": "wait-0001"})), &now)
        .unwrap();
    let out = waiter.join().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let claimed = stdout_json(&out);
    assert_eq!(claimed["messages"][0]["seq"], 1);
    assert_eq!(claimed["messages"][0]["status"], "claimed");
    let inbox = stdout_json(&spine(&["inbox", "--root", &root], None));
    assert_eq!(inbox, json!({"pending": [], "lapsed_claims": []}));
    let status = stdout_json(&spine(&["status", "--root", &root], None));
    assert_eq!(status["claimed_unanswered"], json!([1]));
    assert_eq!(status["server"], Value::Null);
}

#[test]
fn render_writes_the_ledger_and_reports_what_it_replaced() {
    let repo = TempRepo::new();
    let root = repo.root_str();
    spine(
        &["do", "--root", &root, "--json", &draft().to_string()],
        None,
    );
    let r = stdout_json(&spine(&["render", "--root", &root], None));
    assert_eq!(
        r,
        json!({"ok": true, "ledger": repo.paths().ledger.to_string_lossy(), "was": "missing", "log_entries": 1})
    );
    let text = read(&repo.paths().ledger);
    assert!(text.contains("Offline notes sync"));
    let again = stdout_json(&spine(&["render", "--root", &root], None));
    assert_eq!(again["was"], "in_sync");
}

#[test]
fn root_defaults_to_the_nearest_repo_above_cwd() {
    let repo = TempRepo::new();
    let sub = repo.root.join("a/b");
    std::fs::create_dir_all(&sub).unwrap();
    let out = std::process::Command::new(bin())
        .args(["do", "--json", &draft().to_string()])
        .current_dir(&sub)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(repo.paths().log.exists());
}

#[test]
fn shell_patterns_reject_a_trailing_newline() {
    // The reference's `re` patterns let `$` match before a final "\n" (spec names, note targets,
    // Rex ids); spine matches the whole string.
    let repo = TempRepo::new();
    let root = repo.root_str();
    let r = spine(&["status", "--root", &root, "--name", "billing\n"], None);
    assert_eq!(
        r.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&r.stdout)
    );
    assert_eq!(stderr_json(&r)["error"], "SpineInvalid");
    assert!(!repo.root.join("docs/spec/billing\n.events.jsonl").exists());
    let r = std::process::Command::new(env!("CARGO_BIN_EXE_spine"))
        .args(["pane", "--root", &root])
        .env("REX_SESSION", "s1\n")
        .env("REX_BLOCK", "b1")
        .env("PATH", "/nonexistent") // never reach a real `rex`
        .output()
        .unwrap();
    assert_eq!(
        r.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&r.stderr)
    );
    assert_eq!(stderr_json(&r)["error"], "SpineInvalid");
}
