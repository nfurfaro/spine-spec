//! Frozen CLI corpus: command sequences recorded from the Python reference shell, replayed
//! through the `spine` binary. Per step it requires the same exit code, the same stdout, the same
//! error kind and message on stderr (argparse usage errors: exit code only), and the same log and
//! ledger bytes. Paths and wall-clock timestamps are normalized.
//!
//! The fixture (`fixtures/cli_golden.jsonl.gz`, version 3) was recorded from the bug-fixed Python
//! reference before it was removed; `fixtures/README.md` says how. Like the core corpus
//! (`crates/spine-wire/tests/corpus/`), it is permanent: a difference is a behaviour change in the
//! shell. Ops: `cli` (run the binary), `user` (a browser command applied through the store),
//! `write` / `rm` (set up files), `file` (compare a file).
//!
//! Two deliberate differences are applied here, explicitly and counted (see [`deliberate`]): an
//! error the shell does not classify exits 70, where the reference's uncaught exception exited 1;
//! and `status` notes that a running server's `url` carries no session key.

#[path = "../../spine-wire/tests/support/gunzip.rs"]
mod gunzip;

use base64_decode::decode;
use serde_json::Value;
use spine_core::Actor;
use spine_spec::clock::{Clock, SystemClock};
use spine_spec::paths::Paths;
use spine_spec::store::Store;
use spine_wire::pyjson::{DumpOptions, dumps, loads};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

mod base64_decode {
    /// Standard base64 with padding.
    pub fn decode(s: &str) -> Vec<u8> {
        let val = |c: u8| match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("bad base64 {c}"),
        };
        let mut out = Vec::new();
        for chunk in s.as_bytes().chunks(4) {
            let n = chunk.iter().filter(|c| **c != b'=').count();
            let mut acc: u32 = 0;
            for (i, c) in chunk.iter().enumerate() {
                let v = if *c == b'=' { 0 } else { u32::from(val(*c)) };
                acc |= v << (18 - 6 * i);
            }
            let bytes = [(acc >> 16) as u8, (acc >> 8) as u8, acc as u8];
            out.extend_from_slice(&bytes[..n.saturating_sub(1)]);
        }
        out
    }
}

/// `<ROOT>` for the repo path, `<T>` for `YYYY-MM-DDTHH:MM:SS+00:00` timestamps.
fn norm(root: &str, text: &str) -> String {
    let text = text.replace(root, "<ROOT>");
    let b = text.as_bytes();
    let shape = b"dddd-dd-ddTdd:dd:dd+00:00";
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < b.len() {
        let m = b.len() - i >= shape.len()
            && shape.iter().zip(&b[i..]).all(|(s, c)| {
                if *s == b'd' {
                    c.is_ascii_digit()
                } else {
                    s == c
                }
            });
        if m {
            out.push_str("<T>");
            i += shape.len();
        } else {
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn err_of(code: i32, stderr: &str) -> Value {
    let stderr = stderr.trim();
    if stderr.is_empty() {
        return Value::Null;
    }
    if code == 2 && stderr.starts_with("usage:") {
        return serde_json::json!(["<usage>", null]);
    }
    let last = stderr.lines().last().unwrap();
    let d: Value =
        serde_json::from_str(last).unwrap_or_else(|e| panic!("stderr is not JSON ({e}): {stderr}"));
    serde_json::json!([d["error"], d["message"]])
}

fn norm_err(root: &str, v: Value) -> Value {
    let Some(items) = v.as_array() else {
        return v;
    };
    Value::Array(
        items
            .iter()
            .map(|x| {
                x.as_str()
                    .map_or_else(|| x.clone(), |s| Value::from(norm(root, s)))
            })
            .collect(),
    )
}

fn replace_bytes(data: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(data[i]);
            i += 1;
        }
    }
    out
}

/// spine's own error kinds; anything else on stderr is an error the shell does not classify.
const TYPED_KINDS: [&str; 4] = [
    "SpineInvalid",
    "SpineRejected",
    "SpineCorrupt",
    "InvariantViolation",
];

/// The steps the reference recorded as an uncaught exception (exit 1, an exception class that is
/// not one of spine's kinds), which spine deliberately exits 70 for (DESIGN.md, "Exit codes"):
/// `do --file` on a missing file and two malformed `server.json`s. (Six commands over a log with
/// invalid UTF-8 were here too until fixture v3 made them a corrupt log, exit 3.) Pinned so the rule
/// can't quietly start covering other steps.
const EXPECTED_DELIBERATE: usize = 3;

/// What `status` adds to a running server's entry (the session key is only in the link `serve`
/// printed, never in `server.json`).
const STATUS_LINK_NOTE: &str =
    "url has no session key: open the link `spine serve` printed (http://127.0.0.1:PORT/#t=...)";

/// Steps where `status` shows a running server (the reference saw pid 1 as alive).
const EXPECTED_LINK_NOTES: usize = 1;

/// Which deliberate difference, if any, a step's expectation was adjusted for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Deliberate {
    None,
    Exit70,
    LinkNote,
}

/// The expected result for spine: the recorded one, adjusted for exactly one of the deliberate
/// differences when it applies.
fn deliberate(argv: &Value, expect: &Value) -> (Value, Deliberate) {
    let kind = expect["err"][0].as_str();
    if expect["code"] == 1 && kind.is_some_and(|k| !TYPED_KINDS.contains(&k)) {
        // Same kind and message; exit 70 instead of the reference's uncaught exit 1.
        let mut e = expect.clone();
        e["code"] = Value::from(70);
        return (e, Deliberate::Exit70);
    }
    if argv[0] == "status" && expect["code"] == 0 {
        let stdout = expect["stdout"].as_str().unwrap();
        let mut v = loads(stdout).unwrap();
        // The transform must be lossless: re-encoding the recorded value gives the same bytes.
        assert_eq!(format!("{}\n", dumps(&v, &DumpOptions::PRETTY)), stdout);
        if let Some(server) = v["server"].as_object_mut() {
            server.insert("link".into(), Value::from(STATUS_LINK_NOTE));
            let mut e = expect.clone();
            e["stdout"] = Value::from(format!("{}\n", dumps(&v, &DumpOptions::PRETTY)));
            return (e, Deliberate::LinkNote);
        }
    }
    (expect.clone(), Deliberate::None)
}

struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cli_matches_the_recorded_reference() {
    let raw = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cli_golden.jsonl.gz"),
    )
    .unwrap();
    let text = String::from_utf8(gunzip::gunzip(&raw).unwrap()).unwrap();
    let base = std::env::temp_dir().join(format!("spine-golden-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let guard = Repo(base.clone());
    std::fs::create_dir_all(base.join("repo/.git")).unwrap();
    let root_path = std::fs::canonicalize(base.join("repo")).unwrap();
    let root = root_path.to_string_lossy().into_owned();
    let mut failures: Vec<String> = Vec::new();
    let (mut cli, mut files, mut exit70, mut link_notes) = (0, 0, 0, 0);
    for (n, line) in text.lines().enumerate() {
        let op: Value = serde_json::from_str(line).unwrap();
        let seq = op["seq"].as_str().unwrap_or("");
        match op["op"].as_str().unwrap() {
            "write" => {
                let data = decode(op["b64"].as_str().unwrap());
                let data = replace_bytes(&data, b"<ROOT>", root.as_bytes());
                let p = root_path.join(op["rel"].as_str().unwrap());
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .append(op["append"].as_bool().unwrap())
                    .truncate(!op["append"].as_bool().unwrap())
                    .open(&p)
                    .unwrap();
                f.write_all(&data).unwrap();
            }
            "rm" => {
                let p = root_path.join(op["rel"].as_str().unwrap());
                if p.is_dir() {
                    std::fs::remove_dir_all(&p).unwrap();
                } else if p.exists() {
                    std::fs::remove_file(&p).unwrap();
                }
            }
            "user" => {
                let paths = Paths::new(&root_path, op["name"].as_str()).unwrap();
                // Outcome as the reference's: applied, or refused without a write.
                let _ =
                    Store::new(paths).transact(Actor::User, Some(&op["raw"]), &SystemClock.now());
            }
            "file" => {
                files += 1;
                let p = root_path.join(op["rel"].as_str().unwrap());
                let got = std::fs::read(&p)
                    .ok()
                    .map(|b| norm(&root, &String::from_utf8_lossy(&b)));
                let want = op["expect"].as_str().map(str::to_string);
                if got != want {
                    failures.push(format!(
                        "op {n} [{seq}] file {}:\n  want {want:?}\n  got  {got:?}",
                        op["rel"]
                    ));
                }
            }
            "cli" => {
                cli += 1;
                let mut args: Vec<String> = op["argv"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| a.as_str().unwrap().replace("<ROOT>", &root))
                    .collect();
                if op["root_arg"].as_bool().unwrap() {
                    args.extend(["--root".to_string(), root.clone()]);
                }
                let stdin = op["stdin"].as_str();
                let mut child = Command::new(env!("CARGO_BIN_EXE_spine"))
                    .args(&args)
                    .current_dir(&root_path)
                    .stdin(if stdin.is_some() {
                        Stdio::piped()
                    } else {
                        Stdio::null()
                    })
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                if let Some(s) = stdin {
                    child.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
                }
                let out = child.wait_with_output().unwrap();
                let code = out.status.code().unwrap_or(-1);
                let got = serde_json::json!({
                    "code": code,
                    "stdout": norm(&root, &String::from_utf8_lossy(&out.stdout)),
                    "err": norm_err(&root, err_of(code, &String::from_utf8_lossy(&out.stderr))),
                });
                let (want, why) = deliberate(&op["argv"], &op["expect"]);
                exit70 += usize::from(why == Deliberate::Exit70);
                link_notes += usize::from(why == Deliberate::LinkNote);
                if got != want {
                    failures.push(format!(
                        "op {n} [{seq}] spine {:?}:\n  want {want}\n  got  {got}",
                        op["argv"]
                    ));
                }
            }
            other => panic!("unknown op {other}"),
        }
    }
    drop(guard);
    assert!(
        cli > 300 && files > 30,
        "fixture too small: {cli} cli steps, {files} file checks"
    );
    assert_eq!(
        exit70, EXPECTED_DELIBERATE,
        "steps where the reference's uncaught exception (exit 1) is expected as exit 70"
    );
    assert_eq!(
        link_notes, EXPECTED_LINK_NOTES,
        "`status` steps showing a running server"
    );
    assert!(
        failures.is_empty(),
        "{} of {cli} CLI steps / {files} file checks diverge from the reference; first ones:\n{}",
        failures.len(),
        failures
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
