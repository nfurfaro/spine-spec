//! Four reference bugs that the first parity corpus recorded and the port mirrored, fixed as a
//! deliberate behaviour change (corpus v2; see `tests/corpus/README.md`). Each test pins the fixed
//! behaviour through the public API: no input reaches an uncaught-exception error any more.

use serde_json::{Value, json};
use spine_core::{Actor, SpineError, State, apply};
use spine_wire::{
    Schema, encode_entry, encode_osc7501, epoch_seconds, make_entry, parse_command,
    parse_timestamp, replay,
};

const T0: &str = "2026-01-01T00:00:00+00:00";

fn draft() -> Value {
    json!({
        "type": "set_draft",
        "title": "Offline notes sync",
        "boundary": {"state": "s", "events": "e", "effects": "f", "outside": "o"},
        "properties": [{"text": "Replay is deterministic"}],
    })
}

fn push_trace() -> Value {
    json!({
        "type": "push_trace",
        "lens": "hostile_world",
        "title": "Laptop clock runs fast",
        "steps": ["Ana edits.", "Her clock is fast."],
        "expected": "The newer edit wins.",
        "actual": "The laptop's edit wins.",
        "options": [{"text": "Never", "ruling": "never"}, {"text": "Fine", "ruling": "fine"}],
    })
}

/// The log of a short session: draft, adversary phase, one open trace.
fn log() -> Vec<String> {
    let now = parse_timestamp(T0).unwrap();
    let mut st = State::new();
    let mut lines = Vec::new();
    for raw in [
        draft(),
        json!({"type": "set_phase", "to": "adversary"}),
        push_trace(),
    ] {
        let cmd = parse_command(&raw, Actor::Agent, Schema::V2).unwrap();
        let (next, out) = apply(&st, &cmd, &now).unwrap();
        let seq = lines.len() as u64 + 1;
        lines.push(encode_entry(&make_entry(
            seq,
            Actor::Agent,
            &raw,
            &now,
            &out,
        )));
        st = next;
    }
    lines
}

/// The log with line `i` (0-based) edited.
fn edited(i: usize, edit: impl FnOnce(&mut Value)) -> Vec<String> {
    let mut lines = log();
    let mut e: Value = serde_json::from_str(&lines[i]).unwrap();
    edit(&mut e);
    lines[i] = encode_entry(&e);
    lines
}

fn corrupt_msg(lines: &[String]) -> String {
    match replay(lines) {
        Err(SpineError::Corrupt(m)) => m,
        other => panic!("expected a corrupt-log error, got {other:?}"),
    }
}

#[test]
fn baseline_log_replays() {
    assert_eq!(replay(&log()).unwrap().log_len, 3);
}

// Bug 1: an entry whose actor is not "user"/"agent" is a corrupt log (exit 3), naming the line.
#[test]
fn unknown_actor_is_corrupt() {
    let cases: [(Value, &str); 6] = [
        (json!("robot"), "'robot'"),
        (Value::Null, "None"),
        (json!([1]), "[1]"),
        (json!({"a": 1}), "{'a': 1}"),
        (json!(5), "5"),
        (json!("User"), "'User'"),
    ];
    for (actor, repr) in cases {
        let lines = edited(1, |e| e["actor"] = actor);
        assert_eq!(
            corrupt_msg(&lines),
            format!("log line 2: unknown actor {repr}")
        );
    }
    let lines = edited(1, |e| {
        e.as_object_mut().unwrap().remove("actor");
    });
    assert_eq!(corrupt_msg(&lines), "log line 2: unknown actor None");
}

// Bug 2: a list or object `type` is an unknown command type (Invalid), and Corrupt on replay.
#[test]
fn non_string_command_type_is_invalid() {
    let cases: [(Value, &str); 4] = [
        (json!([]), "[]"),
        (json!(["set_phase"]), "['set_phase']"),
        (json!({}), "{}"),
        (json!({"a": 1}), "{'a': 1}"),
    ];
    for (ty, repr) in cases {
        for actor in [Actor::Agent, Actor::User] {
            let raw = json!({"type": ty.clone(), "to": "adversary"});
            assert_eq!(
                parse_command(&raw, actor, Schema::V2),
                Err(SpineError::Invalid(format!("unknown command type {repr}")))
            );
        }
    }
    let lines = edited(1, |e| e["cmd"]["type"] = json!(["set_phase"]));
    assert_eq!(
        corrupt_msg(&lines),
        "log line 2: replay rejected: unknown command type ['set_phase']"
    );
}

// Bug 4: whole-string matching everywhere; nothing accepts a final "\n".
#[test]
fn ids_reject_a_final_newline() {
    let cases: [(Actor, Value, &str); 5] = [
        (
            Actor::Agent,
            json!({"type": "retire_item", "item_id": "P1\n", "reason": "x"}),
            "item_id must look like C3 / F1 / P2 / M1 / D4 (got 'P1\\n')",
        ),
        (
            Actor::Agent,
            json!({"type": "resolve_trace", "trace_id": "T1\n", "items": []}),
            "trace_id must look like T7 (got 'T1\\n')",
        ),
        (
            Actor::User,
            json!({"type": "rule_trace", "trace_id": "T1", "option_index": 0, "client_msg_id": "abcdefgh\n"}),
            "client_msg_id must be 8-64 chars of [A-Za-z0-9_-]",
        ),
        (
            Actor::User,
            json!({"type": "send_message", "kind": "challenge", "ref": "T1\n", "text": "x", "client_msg_id": "abcdefgh"}),
            "",
        ),
        (
            Actor::Agent,
            {
                let mut d = draft();
                d["host_contracts"] = json!([{"id": "H1\n", "promise": "p", "provider": "q"}]);
                d
            },
            "host_contracts[0].id must look like H1 (got 'H1\\n')",
        ),
    ];
    for (actor, raw, msg) in cases {
        match parse_command(&raw, actor, Schema::V2) {
            Err(SpineError::Invalid(m)) => {
                if !msg.is_empty() {
                    assert_eq!(m, msg);
                }
            }
            other => panic!("{raw}: expected Invalid, got {other:?}"),
        }
    }
}

#[test]
fn timestamps_reject_a_final_newline() {
    for iso in ["2026-01-01T00:00:00Z\n", "2026-01-01T00:00:00+05:30\n"] {
        assert!(matches!(epoch_seconds(iso), Err(SpineError::Invalid(_))));
    }
    let lines = edited(1, |e| {
        let at = format!("{}\n", e["at"].as_str().unwrap());
        e["at"] = Value::from(at);
    });
    assert_eq!(
        corrupt_msg(&lines),
        "log line 2: replay rejected: timestamp '2026-01-01T00:00:00+00:00\\n' is not ISO-8601 with an offset"
    );
}

#[test]
fn osc_record_ids_reject_a_final_newline() {
    for id in ["spine\n", "spine/a\n"] {
        assert!(matches!(
            encode_osc7501(None, id),
            Err(SpineError::Invariant(_))
        ));
    }
    assert!(encode_osc7501(None, "spine").is_ok());
}
