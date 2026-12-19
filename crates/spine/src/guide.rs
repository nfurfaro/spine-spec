//! The agent guide (the `/spine` skill's instructions and reference files), embedded in the binary
//! like the UI, and printed by `spine skill show`.
//!
//! The skill an agent harness installs (`skills/spine/SKILL.md`) is a stub that says to run
//! `spine skill show`. The instructions an agent follows therefore always come from the binary
//! that will execute them, and cannot drift from it.

/// One embedded guide file.
pub struct GuideFile {
    /// Path as `skill show` takes it, relative to `guide/` in the repository.
    pub path: &'static str,
    pub summary: &'static str,
    pub text: &'static str,
}

/// The file `skill show` prints when no file is named.
pub const MAIN: &str = "spine.md";

/// Every file under `guide/`, the main guide first. A test fails if this and the directory differ.
pub const FILES: [GuideFile; 7] = [
    GuideFile {
        path: MAIN,
        summary: "the method: seed, adversary loop, audit, persist, drift, and the optional Quint and Verus phases",
        text: include_str!("../../../guide/spine.md"),
    },
    GuideFile {
        path: "references/ui-workflow.md",
        summary: "command reference and JSON shapes for the browser-UI session",
        text: include_str!("../../../guide/references/ui-workflow.md"),
    },
    GuideFile {
        path: "references/ledger-template.md",
        summary: "ledger layout, for sessions without the UI",
        text: include_str!("../../../guide/references/ledger-template.md"),
    },
    GuideFile {
        path: "references/quint-workflow.md",
        summary: "Phase 5: the executable Quint model, mutation testing and the conformance bridge",
        text: include_str!("../../../guide/references/quint-workflow.md"),
    },
    GuideFile {
        path: "references/reflex-workflow.md",
        summary: "Phase 6: Verus refinement proof of a Rust core",
        text: include_str!("../../../guide/references/reflex-workflow.md"),
    },
    GuideFile {
        path: "references/veil/Dockerfile",
        summary: "container with Quint and Veil, for invariant synthesis in Phase 5",
        text: include_str!("../../../guide/references/veil/Dockerfile"),
    },
    GuideFile {
        path: "references/how-it-works.html",
        summary: "illustrated walkthrough for people (open it in a browser)",
        text: include_str!("../../../guide/references/how-it-works.html"),
    },
];

/// The embedded file at `path`, if there is one.
pub fn find(path: &str) -> Option<&'static GuideFile> {
    FILES.iter().find(|f| f.path == path)
}
