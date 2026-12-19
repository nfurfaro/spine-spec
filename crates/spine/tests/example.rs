//! The worked example (`examples/notes-sync/`) stays true: its log replays, and rendering it gives
//! exactly the committed ledger. If the renderer changes on purpose, regenerate the example with
//! `node scripts/demo/record.mjs` (see `scripts/demo/README.md`).

mod common;

use common::*;

#[test]
fn the_worked_example_replays_to_its_committed_ledger() {
    let example = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/notes-sync/docs/spec");
    let repo = TempRepo::new();
    let paths = repo.paths();
    std::fs::create_dir_all(&paths.spec_dir).unwrap();
    std::fs::copy(example.join("ledger.events.jsonl"), &paths.log).unwrap();
    let out = spine(&["render", "--root", &repo.root_str()], None);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        read(&paths.ledger),
        read(&example.join("ledger.md")),
        "examples/notes-sync/docs/spec/ledger.md is not what its log renders to"
    );
}
