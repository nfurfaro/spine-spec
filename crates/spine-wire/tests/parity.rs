//! Differential parity with the Python reference implementation (see DESIGN.md, "Parity contract").
//!
//! Replays every case of the frozen corpus (`tests/corpus/parity.jsonl.gz`, recorded from the
//! Python reference; see `tests/corpus/README.md`) through the Rust implementation and requires
//! exact equality of: each step's outcome (accepted, or error kind and exact message; duplicate
//! flag, assigned ids, wake seqs, claimed seqs), each encoded log line, each claim payload, the
//! lapsed claims and program status after each step, the final `view` (with and without `now`),
//! both `ledger.md` renderings, program status and its OSC 7501 encoding, replay of the log and of
//! corrupted copies of it, plus the JSON, timestamp, OSC and command-reference tables.
//!
//! `SPINE_PARITY_CORPUS=/path/corpus.jsonl[.gz]` runs another corpus instead.

#[path = "support/gunzip.rs"]
mod gunzip;

use serde_json::Value;
use spine_core::{
    Actor, BlockedKind, ProgramState, ProgramStatus, SpineError, State, apply, expired_claims,
    program_status,
};
use spine_wire::pyjson::{DumpOptions, dumps, loads};
use spine_wire::{
    COMMAND_SPECS, LedgerFormat, Schema, claimed_payload, command_spec_json, encode_entry,
    encode_osc7501, epoch_seconds, make_entry, parse_command, parse_timestamp, render_ledger,
    replay, view,
};
use std::fmt::Debug;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;

/// The first divergence, with enough context to find it.
struct Divergence(String);

type Check = Result<(), Divergence>;

fn first_diff_line(a: &str, b: &str) -> String {
    for (n, (x, y)) in a.split('\n').zip(b.split('\n')).enumerate() {
        if x != y {
            return format!(
                "first differing line {}:\n  python: {x:?}\n  rust:   {y:?}",
                n + 1
            );
        }
    }
    format!(
        "one is a prefix of the other ({} vs {} lines)",
        a.split('\n').count(),
        b.split('\n').count()
    )
}

fn same<T: PartialEq + Debug>(what: &str, python: &T, rust: &T) -> Check {
    if python == rust {
        return Ok(());
    }
    Err(Divergence(format!(
        "{what}:\n  python: {python:?}\n  rust:   {rust:?}"
    )))
}

fn same_text(what: &str, python: &str, rust: &str) -> Check {
    if python == rust {
        return Ok(());
    }
    Err(Divergence(format!(
        "{what}: {}\n--- python ---\n{python}\n--- rust ---\n{rust}",
        first_diff_line(python, rust)
    )))
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("corpus: missing string {key:?}"))
}

fn pretty(v: &Value) -> String {
    dumps(v, &DumpOptions::PRETTY)
}

/// `{"ok": false, "error": kind, "message": msg}` against a Rust error.
fn same_error(what: &str, expected: &Value, got: &SpineError) -> Check {
    same(
        what,
        &(
            s(expected, "error").to_string(),
            s(expected, "message").to_string(),
        ),
        &(got.kind_name().to_string(), got.message().to_string()),
    )
}

fn outcome_kind<T>(what: &str, expected: &Value, got: &Result<T, SpineError>) -> Check {
    let ok = expected["ok"].as_bool() == Some(true);
    match (ok, got) {
        (true, Ok(_)) => Ok(()),
        (false, Err(e)) => same_error(what, expected, e),
        (true, Err(e)) => Err(Divergence(format!(
            "{what}: python accepted, rust failed with {}: {}",
            e.kind_name(),
            e.message()
        ))),
        (false, Ok(_)) => Err(Divergence(format!(
            "{what}: python failed with {}: {}, rust accepted",
            s(expected, "error"),
            s(expected, "message")
        ))),
    }
}

fn status_list(ps: &ProgramStatus) -> Value {
    serde_json::json!([
        ps.state.as_str(),
        ps.title,
        ps.msg,
        ps.state.kind().map(BlockedKind::as_str)
    ])
}

fn check_specs(case: &Value) -> Check {
    let all: Vec<Value> = COMMAND_SPECS.iter().map(command_spec_json).collect();
    same_text(
        "api describe reference",
        s(case, "text"),
        &pretty(&Value::Array(all)),
    )
}

fn check_json(case: &Value) -> Check {
    for (i, c) in case["cases"].as_array().into_iter().flatten().enumerate() {
        let input = s(c, "input");
        let what = format!("json case {i} {input:?}");
        match (c["ok"].as_bool() == Some(true), loads(input)) {
            (true, Ok(v)) => {
                same(
                    &format!("{what} log-line dump"),
                    &s(c, "dump"),
                    &dumps(&v, &DumpOptions::LOG_LINE).as_str(),
                )?;
                same(
                    &format!("{what} pretty dump"),
                    &s(c, "pretty"),
                    &pretty(&v).as_str(),
                )?;
                same(
                    &format!("{what} ascii dump"),
                    &s(c, "ascii"),
                    &dumps(&v, &DumpOptions::DEFAULT).as_str(),
                )?;
            }
            (false, Err(e)) => same(&what, &s(c, "msg"), &e.msg.as_str())?,
            (true, Err(e)) => {
                return Err(Divergence(format!(
                    "{what}: python decoded it, rust: {}",
                    e.msg
                )));
            }
            (false, Ok(v)) => {
                return Err(Divergence(format!(
                    "{what}: python failed ({}), rust decoded {v}",
                    s(c, "msg")
                )));
            }
        }
    }
    Ok(())
}

fn check_epoch(case: &Value) -> Check {
    for (i, c) in case["cases"].as_array().into_iter().flatten().enumerate() {
        let iso = s(c, "iso");
        let what = format!("epoch case {i} {iso:?}");
        let got = epoch_seconds(iso);
        outcome_kind(&what, c, &got)?;
        if let Ok(e) = got {
            same(&what, &c["epoch"].as_i64(), &Some(e))?;
        }
    }
    Ok(())
}

fn check_osc(case: &Value) -> Check {
    for (i, c) in case["cases"].as_array().into_iter().flatten().enumerate() {
        let what = format!("osc case {i}");
        let status = match c["state"].as_str() {
            None => None,
            Some(st) => {
                let state = match st {
                    "idle" => ProgramState::Idle,
                    "working" => ProgramState::Working,
                    "done" => ProgramState::Done,
                    "error" => ProgramState::Error,
                    "blocked" => ProgramState::Blocked(match c["kind"].as_str() {
                        Some("permission") => BlockedKind::Permission,
                        Some("auth") => BlockedKind::Auth,
                        _ => BlockedKind::Question,
                    }),
                    other => panic!("corpus: unknown program state {other}"),
                };
                Some(ProgramStatus {
                    state,
                    title: s(c, "title").to_string(),
                    msg: s(c, "msg").to_string(),
                })
            }
        };
        let got = encode_osc7501(status.as_ref(), s(c, "id"));
        outcome_kind(&what, c, &got)?;
        if let Ok(out) = got {
            same(&what, &s(c, "out"), &out.as_str())?;
        }
    }
    Ok(())
}

fn replay_check(
    what: &str,
    expected: &Value,
    lines: &[String],
    now: &spine_core::Timestamp,
    final_view: &str,
) -> Check {
    let got = replay(lines);
    outcome_kind(what, expected, &got)?;
    if let Ok(st) = got {
        let want = expected
            .get("view")
            .and_then(Value::as_str)
            .unwrap_or(final_view);
        same_text(
            &format!("{what}: view"),
            want,
            &pretty(&view(&st, Some(now))),
        )?;
    }
    Ok(())
}

fn check_walk(case: &Value) -> Check {
    let name = s(case, "name");
    let mut st = State::new();
    let mut log: Vec<String> = Vec::new();
    for (i, step) in case["steps"].as_array().into_iter().flatten().enumerate() {
        let actor = match s(step, "actor") {
            "user" => Actor::User,
            _ => Actor::Agent,
        };
        let schema = if step["schema"].as_u64() == Some(1) {
            Schema::V1
        } else {
            Schema::V2
        };
        let at = s(step, "at");
        let raw = &step["cmd"];
        let what = format!(
            "{name} step {i} ({} {})",
            actor.as_str(),
            dumps(raw, &DumpOptions::LOG_LINE)
        );
        let expected = &step["result"];
        let got = parse_command(raw, actor, schema)
            .and_then(|cmd| parse_timestamp(at).map(|now| (cmd, now)))
            .and_then(|(cmd, now)| apply(&st, &cmd, &now).map(|r| (r, now)));
        outcome_kind(&what, expected, &got)?;
        if let Ok(((next, out), now)) = got {
            same(
                &format!("{what}: duplicate"),
                &expected["duplicate"].as_bool(),
                &Some(out.duplicate),
            )?;
            let assigned: Vec<String> = out.assigned.iter().map(|a| a.to_string()).collect();
            same(
                &format!("{what}: assigned"),
                &serde_json::to_value(&assigned).ok(),
                &Some(expected["assigned"].clone()),
            )?;
            same(
                &format!("{what}: wake_seqs"),
                &expected["wake_seqs"],
                &serde_json::json!(out.wake_seqs),
            )?;
            same(
                &format!("{what}: claimed"),
                &expected["claimed"],
                &serde_json::json!(out.claimed),
            )?;
            if !out.duplicate {
                let mut entry = make_entry(log.len() as u64 + 1, actor, raw, &now, &out);
                entry["v"] = Value::from(schema.number());
                let line = encode_entry(&entry);
                same_text(&format!("{what}: log line"), s(expected, "line"), &line)?;
                log.push(line);
            }
            if let Some(cp) = expected["claimed_payload"].as_str() {
                same_text(
                    &format!("{what}: claimed_payload"),
                    cp,
                    &pretty(&claimed_payload(&next, &out.claimed)),
                )?;
            }
            st = next;
        }
        match parse_timestamp(at) {
            Ok(t) => {
                same(
                    &format!("{what}: expired claims after"),
                    &step["expired"],
                    &serde_json::json!(expired_claims(&st, &t)),
                )?;
                same(
                    &format!("{what}: program status after"),
                    &step["ps"],
                    &status_list(&program_status(&st, &t)),
                )?;
            }
            Err(_) => same(
                &format!("{what}: program status after"),
                &step["ps"],
                &Value::Null,
            )?,
        }
    }
    let fin = &case["final"];
    let now = parse_timestamp(s(fin, "now"))
        .map_err(|e| Divergence(format!("{name}: final now: {e}")))?;
    let final_view = s(fin, "view");
    same_text(
        &format!("{name}: final view"),
        final_view,
        &pretty(&view(&st, Some(&now))),
    )?;
    let mut no_now: Value =
        serde_json::from_str(final_view).map_err(|e| Divergence(format!("corpus view: {e}")))?;
    no_now["expired_claims"] = Value::Array(Vec::new());
    same_text(
        &format!("{name}: final view without now"),
        &pretty(&no_now),
        &pretty(&view(&st, None)),
    )?;
    same_text(
        &format!("{name}: ledger.md (format 2)"),
        s(fin, "ledger2"),
        &render_ledger(&st, "ledger.events.jsonl", LedgerFormat::V2),
    )?;
    same_text(
        &format!("{name}: ledger.md (format 1)"),
        s(fin, "ledger1"),
        &render_ledger(&st, "other.events.jsonl", LedgerFormat::V1),
    )?;
    let ps = program_status(&st, &now);
    same(
        &format!("{name}: program status"),
        &fin["status"],
        &status_list(&ps),
    )?;
    let osc = encode_osc7501(Some(&ps), &format!("spine/{name}"))
        .map_err(|e| Divergence(format!("{name}: osc: {e}")))?;
    same(&format!("{name}: OSC 7501"), &s(fin, "osc"), &osc.as_str())?;
    let clear =
        encode_osc7501(None, "spine").map_err(|e| Divergence(format!("{name}: osc clear: {e}")))?;
    same(
        &format!("{name}: OSC 7501 clear"),
        &s(fin, "osc_clear"),
        &clear.as_str(),
    )?;
    replay_check(
        &format!("{name}: replay"),
        &case["replay"],
        &log,
        &now,
        final_view,
    )?;
    for (k, c) in case["corruptions"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let head = c["head"].as_u64().unwrap_or(0) as usize;
        let tail = c["tail"].as_u64().unwrap_or(0) as usize;
        let mut lines: Vec<String> = log[..head].to_vec();
        lines.extend(
            c["middle"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|l| l.as_str().unwrap_or_default().to_string()),
        );
        lines.extend_from_slice(&log[log.len() - tail..]);
        replay_check(
            &format!("{name}: corruption {k} ({})", s(c, "what")),
            c,
            &lines,
            &now,
            final_view,
        )?;
    }
    Ok(())
}

fn corpus_reader() -> (PathBuf, Box<dyn BufRead>) {
    let path = match std::env::var_os("SPINE_PARITY_CORPUS") {
        Some(p) => PathBuf::from(p),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/parity.jsonl.gz"),
    };
    let mut file = std::fs::File::open(&path).unwrap_or_else(|e| {
        panic!(
            "parity corpus {} is missing ({e}). It is committed with the repository: restore it with \
             `git checkout -- crates/spine-wire/tests/corpus`, or set SPINE_PARITY_CORPUS to another corpus.",
            path.display()
        )
    });
    if path.extension().is_some_and(|e| e == "gz") {
        let mut raw = Vec::new();
        file.read_to_end(&mut raw)
            .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
        let text = gunzip::gunzip(&raw).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        (path, Box::new(std::io::Cursor::new(text)))
    } else {
        (path, Box::new(BufReader::new(file)))
    }
}

#[test]
fn parity_with_python_reference() {
    let (path, reader) = corpus_reader();
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    let mut steps = 0usize;
    for (n, line) in reader.lines().enumerate() {
        let line = line.unwrap_or_else(|e| panic!("{}: line {}: {e}", path.display(), n + 1));
        let case: Value =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("corpus line {}: {e}", n + 1));
        let kind = s(&case, "kind").to_string();
        let result = match kind.as_str() {
            "meta" => Ok(()),
            "specs" => check_specs(&case),
            "json" => check_json(&case),
            "epoch" => check_epoch(&case),
            "osc" => check_osc(&case),
            "walk" => {
                steps += case["steps"].as_array().map_or(0, Vec::len);
                check_walk(&case)
            }
            other => panic!("corpus line {}: unknown kind {other:?}", n + 1),
        };
        if let Err(Divergence(msg)) = result {
            panic!("PARITY DIVERGENCE (corpus line {}, {kind}): {msg}", n + 1);
        }
        *counts.entry(kind).or_default() += 1;
    }
    let walks = counts.get("walk").copied().unwrap_or(0);
    eprintln!("parity: {} ok: {counts:?}, {steps} steps", path.display());
    assert!(walks >= 1, "corpus {} has no walk cases", path.display());
}
