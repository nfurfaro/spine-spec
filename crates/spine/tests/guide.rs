//! The embedded agent guide (`spine skill`): the binary carries every file under `guide/`, the
//! installed skill is only a pointer to it, and the versions the manifests declare agree.

mod common;

use common::*;
use spine_spec::guide::{FILES, MAIN};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn files_under(dir: &Path, base: &Path, out: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_under(&path, base, out);
        } else {
            let rel = path
                .strip_prefix(base)
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();
            if !rel.ends_with(".DS_Store") {
                out.insert(rel);
            }
        }
    }
}

#[test]
fn every_guide_file_on_disk_is_embedded_and_nothing_else() {
    let guide = repo_root().join("guide");
    let mut on_disk = BTreeSet::new();
    files_under(&guide, &guide, &mut on_disk);
    let embedded: BTreeSet<String> = FILES.iter().map(|f| f.path.to_string()).collect();
    assert_eq!(
        embedded, on_disk,
        "guide::FILES and guide/ differ; add or remove the entry in crates/spine/src/guide.rs"
    );
    assert_eq!(embedded.len(), FILES.len(), "a path is listed twice");
    assert_eq!(FILES[0].path, MAIN);
    for f in &FILES {
        assert_eq!(f.text, read(&guide.join(f.path)), "{}", f.path);
    }
}

#[test]
fn skill_show_prints_each_file_as_is() {
    let main = spine(&["skill", "show"], None);
    assert_eq!(main.status.code(), Some(0));
    assert_eq!(String::from_utf8(main.stdout).unwrap(), FILES[0].text);
    for f in &FILES {
        let out = spine(&["skill", "show", f.path], None);
        assert_eq!(out.status.code(), Some(0), "{}", f.path);
        assert_eq!(String::from_utf8(out.stdout).unwrap(), f.text, "{}", f.path);
    }
    let missing = spine(&["skill", "show", "references/nope.md"], None);
    assert_eq!(missing.status.code(), Some(2));
    assert_eq!(
        stderr_json(&missing),
        serde_json::json!({"ok": false, "error": "SpineInvalid",
            "message": "unknown guide file 'references/nope.md'; `skill list` shows them"})
    );
}

#[test]
fn skill_list_names_every_file_and_the_version() {
    let out = spine(&["skill", "list"], None);
    assert_eq!(out.status.code(), Some(0));
    let v = stdout_json(&out);
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(v["main"], MAIN);
    let listed: Vec<&str> = v["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    let want: Vec<&str> = FILES.iter().map(|f| f.path).collect();
    assert_eq!(listed, want);
    let extra = spine(&["skill", "list", "spine.md"], None);
    assert_eq!(extra.status.code(), Some(2));
}

#[test]
fn version_flag_prints_the_workspace_version() {
    let out = spine(&["--version"], None);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("spine {}\n", env!("CARGO_PKG_VERSION"))
    );
}

/// Every `references/<file>` a guide file names is one `skill show` can print.
#[test]
fn every_reference_the_guide_names_exists() {
    let known: BTreeSet<&str> = FILES.iter().map(|f| f.path).collect();
    for f in FILES.iter().filter(|f| f.path.ends_with(".md")) {
        for (at, _) in f.text.match_indices("references/") {
            let rest = &f.text[at..];
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || "/._-".contains(c)))
                .unwrap_or(rest.len());
            let named = rest[..end].trim_end_matches('.');
            if named == "references/" || named.ends_with('/') {
                continue; // prose such as `references/<file>`
            }
            assert!(
                known.contains(named),
                "{} names {named}, which is not an embedded guide file",
                f.path
            );
        }
    }
}

/// The skill a harness installs stays a pointer: the method lives only in `guide/`.
#[test]
fn the_installed_skill_is_a_stub_that_points_at_the_binary() {
    let stub = read(&repo_root().join("skills/spine/SKILL.md"));
    assert!(stub.starts_with("---\nname: spine\n"), "frontmatter");
    assert!(stub.contains("`spine skill show`"));
    assert!(
        stub.len() < 2500,
        "skills/spine/SKILL.md has grown ({} bytes): instructions belong in guide/spine.md",
        stub.len()
    );
    let mut beside = BTreeSet::new();
    let dir = repo_root().join("skills/spine");
    files_under(&dir, &dir, &mut beside);
    assert_eq!(
        beside,
        BTreeSet::from(["SKILL.md".to_string()]),
        "reference files belong in guide/, where the binary embeds them"
    );
}

#[test]
fn the_plugin_manifest_declares_the_binary_version() {
    let manifest: serde_json::Value =
        serde_json::from_str(&read(&repo_root().join(".claude-plugin/plugin.json"))).unwrap();
    assert_eq!(
        manifest["version"],
        env!("CARGO_PKG_VERSION"),
        ".claude-plugin/plugin.json and the workspace version differ"
    );
}
