//! Log entries and replay.
//!
//! The canonical record is an append-only log of accepted commands, one JSON object per line.
//! State is never stored: it is rebuilt by replaying the log through the core, which re-runs every
//! validation rule, and the `assigned` ids are checked so a change in id allocation is caught too.

use crate::parse::{Schema, parse_command_opt};
use crate::pyjson::{DumpOptions, dumps, loads, repr_opt, repr_strs, str_of};
use crate::time::parse_timestamp;
use serde_json::{Map, Value};
use spine_core::{Actor, Outcome, SpineError, State, Timestamp, check_invariants, step};

/// The schema version new entries are written with.
pub const SCHEMA_VERSION: u64 = 2;

/// The log entry for an accepted, non-duplicate command. `raw_cmd` is the command exactly as
/// received (its original, unstripped text is what replay re-parses).
pub fn make_entry(
    seq: u64,
    actor: Actor,
    raw_cmd: &Value,
    now: &Timestamp,
    outcome: &Outcome,
) -> Value {
    let mut m = Map::new();
    m.insert("v".into(), Value::from(SCHEMA_VERSION));
    m.insert("seq".into(), Value::from(seq));
    m.insert("at".into(), Value::from(now.iso.clone()));
    m.insert("actor".into(), Value::from(actor.as_str()));
    m.insert("cmd".into(), raw_cmd.clone());
    m.insert(
        "assigned".into(),
        Value::Array(
            outcome
                .assigned
                .iter()
                .map(|a| Value::from(a.to_string()))
                .collect(),
        ),
    );
    Value::Object(m)
}

/// One log line (without the trailing newline): sorted keys, compact, UTF-8.
pub fn encode_entry(entry: &Value) -> String {
    dumps(entry, &DumpOptions::LOG_LINE)
}

/// A JSON number as Python compares it: ints and floats by value, `true`/`false` as 1/0.
fn py_number(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// Replays a log one line at a time (the shell also uses it to find the prefix a stale
/// ledger.md was rendered from). After an error the replayer refuses further lines.
#[derive(Clone, Debug)]
pub struct Replayer {
    state: State,
    lines: u64,
    /// The previous entry's `v`, kept as written (Python prints `1.0` for a float version).
    prev_v: Value,
    failed: Option<SpineError>,
}

impl Default for Replayer {
    fn default() -> Self {
        Replayer::new()
    }
}

impl Replayer {
    pub fn new() -> Replayer {
        Replayer {
            state: State::new(),
            lines: 0,
            prev_v: Value::from(1u64),
            failed: None,
        }
    }

    /// The state after every line pushed so far.
    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn into_state(self) -> State {
        self.state
    }

    /// Re-validate and apply one log line.
    pub fn push_line(&mut self, line: &str) -> Result<(), SpineError> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        let r = self.push_inner(line);
        if let Err(e) = &r {
            self.failed = Some(e.clone());
        }
        r
    }

    fn push_inner(&mut self, line: &str) -> Result<(), SpineError> {
        let n = self.lines + 1;
        let corrupt = |msg: String| SpineError::Corrupt(format!("log line {n}: {msg}"));
        let entry = loads(line).map_err(|e| corrupt(format!("not valid JSON ({})", e.msg)))?;
        let entry = entry.as_object();
        let v = entry.and_then(|m| m.get("v"));
        let v_num = match v {
            Some(Value::Bool(_)) => None,
            other => py_number(other),
        };
        let schema = if v_num == Some(1.0) {
            Schema::V1
        } else if v_num == Some(2.0) {
            Schema::V2
        } else {
            return Err(corrupt("unsupported entry or schema version".to_string()));
        };
        let v = v.cloned().unwrap_or(Value::Null);
        let prev = py_number(Some(&self.prev_v)).unwrap_or(1.0);
        if (schema.number() as f64) < prev {
            return Err(corrupt(format!(
                "schema v{} after v{} (a log only moves forward)",
                str_of(Some(&v)),
                str_of(Some(&self.prev_v))
            )));
        }
        self.prev_v = v;
        let entry =
            entry.ok_or_else(|| corrupt("unsupported entry or schema version".to_string()))?;
        let seq = entry.get("seq");
        let seq_ok = match seq {
            Some(Value::Number(num)) => match (num.as_u64(), num.as_f64()) {
                (Some(u), _) => u == n,
                (None, Some(f)) => f == n as f64 && num.is_f64(),
                (None, None) => false,
            },
            Some(Value::Bool(b)) => n == 1 && *b,
            _ => false,
        };
        if !seq_ok {
            return Err(corrupt(format!("seq {} out of order", repr_opt(seq))));
        }
        let at = match entry.get("at") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            _ => return Err(corrupt("missing timestamp".to_string())),
        };
        let actor_raw = entry.get("actor");
        let actor = match actor_raw.and_then(Value::as_str).and_then(Actor::parse) {
            Some(a) => a,
            None => return Err(corrupt(format!("unknown actor {}", repr_opt(actor_raw)))),
        };
        let rejected = |e: SpineError| corrupt(format!("replay rejected: {}", e.message()));
        let cmd = parse_command_opt(entry.get("cmd").filter(|c| !c.is_null()), actor, schema)
            .map_err(rejected)?;
        let now = parse_timestamp(&at).map_err(rejected)?;
        let out = step(&mut self.state, &cmd, &now).map_err(rejected)?;
        if out.duplicate {
            return Err(corrupt("duplicate client_msg_id was persisted".to_string()));
        }
        let replayed: Vec<String> = out.assigned.iter().map(|a| a.to_string()).collect();
        let recorded = entry.get("assigned");
        let same = match recorded {
            Some(Value::Array(items)) => {
                items.len() == replayed.len()
                    && items
                        .iter()
                        .zip(&replayed)
                        .all(|(a, b)| a.as_str() == Some(b))
            }
            _ => false,
        };
        if !same {
            let refs: Vec<&str> = replayed.iter().map(String::as_str).collect();
            return Err(corrupt(format!(
                "assigned ids {} != replayed {}",
                str_of(recorded),
                repr_strs(&refs, false)
            )));
        }
        self.state.log_len = n;
        self.lines = n;
        check_invariants(&self.state)
            .map_err(|e| corrupt(format!("invariant violated after replay: {}", e.message())))?;
        Ok(())
    }
}

/// Rebuild state from raw log lines, re-validating every entry.
pub fn replay<S: AsRef<str>>(lines: &[S]) -> Result<State, SpineError> {
    let mut r = Replayer::new();
    for line in lines {
        r.push_line(line.as_ref())?;
    }
    Ok(r.into_state())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replayer_refuses_lines_after_an_error() {
        let mut r = Replayer::new();
        let first = r.push_line("{not json");
        assert_eq!(
            first,
            Err(SpineError::Corrupt(
                "log line 1: not valid JSON (Expecting property name enclosed in double quotes)"
                    .into()
            ))
        );
        assert_eq!(r.push_line("{}"), first);
        assert_eq!(r.state().log_len, 0);
    }
}
