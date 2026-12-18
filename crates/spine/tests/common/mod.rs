//! Shared fixtures for the shell's integration tests (no Python needed).
#![allow(dead_code)]

use serde_json::{Value, json};
use spine_core::{Actor, Timestamp};
use spine_spec::paths::Paths;
use spine_spec::store::Store;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

pub const T0: &str = "2026-01-01T00:00:00+00:00";

pub fn t0() -> Timestamp {
    spine_wire::parse_timestamp(T0).unwrap()
}

pub fn at(iso: &str) -> Timestamp {
    spine_wire::parse_timestamp(iso).unwrap()
}

/// A temporary repo root (with `.git`), removed on drop.
pub struct TempRepo {
    pub root: PathBuf,
}

static N: AtomicU64 = AtomicU64::new(0);

impl TempRepo {
    pub fn new() -> TempRepo {
        let root = std::env::temp_dir().join(format!(
            "spine-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        TempRepo {
            root: std::fs::canonicalize(&root).unwrap(),
        }
    }

    pub fn paths(&self) -> Paths {
        Paths::new(&self.root, None).unwrap()
    }

    pub fn named(&self, name: &str) -> Paths {
        Paths::new(&self.root, Some(name)).unwrap()
    }

    pub fn root_str(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub fn draft() -> Value {
    json!({
        "type": "set_draft",
        "title": "Offline notes sync",
        "boundary": {"state": "notes by id, version vector", "events": "edit, sync, delete", "effects": "persist, push", "outside": "clock, network, disk"},
        "properties": [{"text": "Replay is deterministic", "target_tier": "DST"}, {"text": "No acknowledged edit is lost"}],
        "taste": ["How conflicts look in the editor"],
    })
}

pub fn trace() -> Value {
    json!({
        "type": "push_trace",
        "lens": "hostile_world",
        "title": "Laptop clock runs fast",
        "steps": ["Ana edits on her phone.", "Her laptop's clock is two hours fast.", "Both edits sync."],
        "expected": "The newer edit wins.",
        "actual": "The laptop's edit wins because its clock claims to be newer.",
        "options": [
            {"text": "Never trust device clocks for ordering", "ruling": "never", "recommended": true},
            {"text": "Fine: last clock wins", "ruling": "fine"},
            {"text": "Depends on whether both were offline", "ruling": "depends"},
        ],
    })
}

pub fn ev(item: &str, axis: &str, label: &str, detail: &str) -> Value {
    json!({"type": "set_evidence", "item_id": item, "axis": axis, "label": label, "detail": detail})
}

pub fn agent(store: &Store, cmd: Value) {
    store.transact(Actor::Agent, Some(&cmd), &t0()).unwrap();
}

pub fn user(store: &Store, cmd: Value) {
    store.transact(Actor::User, Some(&cmd), &t0()).unwrap();
}

/// The `spine` binary built for these tests.
pub fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_spine")
}

pub fn spine(args: &[&str], stdin: Option<&str>) -> Output {
    spine_env(args, stdin, &[], &[])
}

pub fn spine_env(
    args: &[&str],
    stdin: Option<&str>,
    set: &[(&str, &str)],
    unset: &[&str],
) -> Output {
    use std::io::Write;
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for k in unset {
        cmd.env_remove(k);
    }
    for (k, v) in set {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    if let Some(s) = stdin {
        child.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
    }
    child.wait_with_output().unwrap()
}

pub fn stdout_json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}): {}\nstderr: {}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    })
}

pub fn stderr_json(o: &Output) -> Value {
    serde_json::from_slice(&o.stderr).unwrap_or_else(|e| {
        panic!(
            "stderr is not JSON ({e}): {}",
            String::from_utf8_lossy(&o.stderr)
        )
    })
}

pub fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}
