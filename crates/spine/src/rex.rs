//! Optional Rex integration: typing a one-line nudge into the agent's pane, and opening the
//! server in a split beside it (`spine pane`). Nothing else depends on Rex.

use crate::error::{Error, Result};
use crate::paths::Paths;
use crate::proc::run_checked;
use crate::py::{is_rex_id, shlex_quote};
use spine_core::MessageKind;
use std::time::Duration;

/// Something that can deliver a nudge line to the agent (Rex, or a test double).
pub trait Nudger: Send + Sync {
    /// Deliver `line`. Failures are reported on stderr, never raised: the UI keeps showing the
    /// message as pending.
    fn send(&self, line: &str);
}

/// A one-line shell *comment*: harmless even if the pane fell back to a raw prompt.
///
/// `program` is the `spine` executable the agent should run (absolute path).
pub fn format_rex_nudge(
    seq: u64,
    kind: &str,
    ref_: Option<&str>,
    paths: &Paths,
    lapsed: bool,
    program: &str,
) -> String {
    let safe_kind = if MessageKind::parse(kind).is_some() {
        kind
    } else {
        "message"
    };
    let safe_ref: String = ref_
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(16)
        .collect();
    let safe_ref = if safe_ref.is_empty() {
        "-".to_string()
    } else {
        safe_ref
    };
    let script = shlex_quote(program);
    let label = match &paths.name {
        Some(n) => format!("spine:{n}"),
        None => "spine".to_string(),
    };
    let what = if lapsed {
        format!("{safe_kind}, claim lapsed")
    } else {
        safe_kind.to_string()
    };
    let line = format!(
        "# [{label}] #{seq} ({what}) on {safe_ref} -- run: {script} inbox {} --claim",
        paths.cli_args()
    );
    collapse_controls(&line)
}

/// `re.sub(r"[\x00-\x1f\x7f]+", " ", s)`.
fn collapse_controls(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_run = false;
    for c in s.chars() {
        if matches!(c as u32, 0x00..=0x1f | 0x7f) {
            if !in_run {
                out.push(' ');
            }
            in_run = true;
        } else {
            out.push(c);
            in_run = false;
        }
    }
    out
}

/// The agent's Rex pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RexTarget {
    pub session: String,
    pub block: String,
    pub press_enter: bool,
}

impl RexTarget {
    pub fn new(session: &str, block: &str, press_enter: bool) -> Result<RexTarget> {
        if !is_rex_id(session) || !is_rex_id(block) {
            return Err(Error::invalid(
                "rex session/block ids contain unexpected characters",
            ));
        }
        Ok(RexTarget {
            session: session.to_string(),
            block: block.to_string(),
            press_enter,
        })
    }

    fn argv(&self, verb: &str, last: &str) -> Vec<String> {
        ["rex", verb, "-s", &self.session, "-b", &self.block, last]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }
}

impl Nudger for RexTarget {
    fn send(&self, line: &str) {
        let timeout = Duration::from_secs(5);
        let mut result = run_checked(&self.argv("send", line), timeout);
        if result.is_ok() && self.press_enter {
            result = run_checked(&self.argv("send-key", "enter"), timeout);
        }
        if let Err(e) = result {
            // A failed nudge is surfaced, not hidden: the UI keeps showing the message as pending.
            crate::error::report(&format!("[spine] rex nudge failed: {}\n", e.0));
        }
    }
}

/// The `rex split` argv that runs `serve` in a new pane beside the agent's. Nudges name the
/// agent's pane explicitly: the new pane's own `$REX_BLOCK` is the server's, not the agent's.
#[allow(clippy::too_many_arguments)]
pub fn rex_pane_argv(
    paths: &Paths,
    agent_session: &str,
    agent_block: &str,
    split: &str,
    ratio: i128,
    open_browser: bool,
    nudge: bool,
    program: &str,
) -> Result<Vec<String>> {
    for v in [agent_session, agent_block] {
        if !is_rex_id(v) {
            return Err(Error::invalid(
                "rex session/block ids contain unexpected characters",
            ));
        }
    }
    if !(10..=90).contains(&ratio) {
        return Err(Error::invalid("--ratio must be between 10 and 90"));
    }
    let root = paths.root.to_string_lossy().into_owned();
    let mut serve: Vec<String> = vec![
        program.to_string(),
        "serve".into(),
        "--root".into(),
        root,
        "--status".into(),
        "on".into(),
    ];
    if let Some(n) = &paths.name {
        serve.extend(["--name".to_string(), n.clone()]);
    }
    if open_browser {
        serve.push("--open".into());
    }
    if nudge {
        serve.extend([
            "--rex-session".to_string(),
            agent_session.to_string(),
            "--rex-block".to_string(),
            agent_block.to_string(),
        ]);
    }
    let label = match &paths.name {
        Some(n) => format!("spine:{n}"),
        None => "spine".to_string(),
    };
    let mut argv: Vec<String> = [
        "rex",
        "split",
        "-s",
        agent_session,
        "-b",
        agent_block,
        "--split",
        split,
        "--ratio",
        &ratio.to_string(),
        "--focus=false",
        "--keep-open",
        "--shell",
        "none",
        "--label",
        &label,
        "--json",
        "--",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    argv.extend(serve);
    Ok(argv)
}
