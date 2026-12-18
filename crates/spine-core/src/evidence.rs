//! Evidence rules: two orthogonal axes, never one ladder.
//!
//! ```text
//! spec: chat-elicited < quint-simulated < mutant-tested < model-checked      (how well the MODEL is checked)
//! impl: none < unit-tested < itf-conformance < DST/fuzzed < proved           (how well the CODE is checked)
//! ```
//!
//! Bridge gate (schema 2): with a Quint model (spec above chat-elicited), the code can't claim
//! DST/fuzzed or proved before it has itf-conformance against that model.

use crate::pyunicode;
use crate::state::State;
use crate::types::{ImplLabel, SpecLabel, V1Label};

/// `impl: proved` must name these in its detail as `key=value` tokens.
pub const PROVED_DETAIL_KEYS: [&str; 4] = ["theorem", "prover", "negative_controls", "surface"];
pub const MIN_NEGATIVE_CONTROLS: u32 = 4;

/// Why an `impl: proved` detail is not acceptable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProvedDetailProblem {
    /// These keys (in `PROVED_DETAIL_KEYS` order) are absent.
    MissingKeys(Vec<&'static str>),
    /// `negative_controls` is not ASCII digits (`[0-9]+`) worth at least `MIN_NEGATIVE_CONTROLS`.
    TooFewNegativeControls,
}

impl ProvedDetailProblem {
    pub fn message(&self) -> String {
        match self {
            ProvedDetailProblem::MissingKeys(keys) => {
                let mut names = String::new();
                let mut i = 0;
                while i < keys.len() {
                    if let Some(k) = keys.get(i) {
                        if i > 0 {
                            names.push_str(", ");
                        }
                        names.push_str(k);
                        names.push('=');
                    }
                    i += 1;
                }
                format!(
                    "impl 'proved' detail must name {names} (see references/reflex-workflow.md)"
                )
            }
            ProvedDetailProblem::TooFewNegativeControls => format!(
                "impl 'proved' needs negative_controls={MIN_NEGATIVE_CONTROLS} or more that each made the prover fail"
            ),
        }
    }
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_lowercase() || c == '_'
}

fn is_separator(c: char) -> bool {
    pyunicode::is_space(c) || c == ';' || c == ','
}

/// Try `([a-z_]+)=([^\s;,]+)` at char index `start`; on success return (key, value, end).
fn match_pair(chars: &[char], start: usize) -> Option<(String, String, usize)> {
    let mut k = start;
    while let Some(&c) = chars.get(k) {
        if !is_key_char(c) {
            break;
        }
        k += 1;
    }
    if k == start || chars.get(k) != Some(&'=') {
        return None;
    }
    let vstart = k + 1;
    let mut v = vstart;
    while let Some(&c) = chars.get(v) {
        if is_separator(c) {
            break;
        }
        v += 1;
    }
    if v == vstart {
        return None;
    }
    let key: String = chars.get(start..k)?.iter().collect();
    let value: String = chars.get(vstart..v)?.iter().collect();
    Some((key, value, v))
}

/// The `key=value` tokens of a detail, as `dict(re.findall(r"(?:^|[\s;,])([a-z_]+)=([^\s;,]+)", detail))`
/// computes them: left-to-right non-overlapping matches, a repeated key keeps its last value.
pub fn detail_pairs(detail: &str) -> Vec<(String, String)> {
    let chars: Vec<char> = detail.chars().collect();
    let mut out: Vec<(String, String)> = Vec::new();
    let mut pos = 0;
    while pos < chars.len() {
        let mut found = None;
        if pos == 0 {
            found = match_pair(&chars, 0);
        }
        if found.is_none() {
            if let Some(&c) = chars.get(pos) {
                if is_separator(c) {
                    found = match_pair(&chars, pos + 1);
                }
            }
        }
        match found {
            Some((key, value, end)) => {
                let mut replaced = false;
                let mut i = 0;
                while i < out.len() {
                    if let Some(slot) = out.get_mut(i) {
                        if slot.0 == key {
                            slot.1 = value.clone();
                            replaced = true;
                        }
                    }
                    i += 1;
                }
                if !replaced {
                    out.push((key, value));
                }
                pos = end;
            }
            None => pos += 1,
        }
    }
    out
}

/// What is wrong with an `impl: proved` detail, if anything.
pub fn proved_detail_problem(detail: &str) -> Option<ProvedDetailProblem> {
    let pairs = detail_pairs(detail);
    let mut missing: Vec<&'static str> = Vec::new();
    let mut negative_controls: Option<String> = None;
    for key in PROVED_DETAIL_KEYS {
        let mut value = None;
        let mut i = 0;
        while i < pairs.len() {
            if let Some((k, v)) = pairs.get(i) {
                if k == key {
                    value = Some(v.clone());
                }
            }
            i += 1;
        }
        match value {
            None => missing.push(key),
            Some(v) => {
                if key == "negative_controls" {
                    negative_controls = Some(v);
                }
            }
        }
    }
    if !missing.is_empty() {
        return Some(ProvedDetailProblem::MissingKeys(missing));
    }
    let n = negative_controls.unwrap_or_default();
    // ASCII digits only (Python: `n.isascii() and n.isdigit()`); the value saturates, since only
    // "at least MIN_NEGATIVE_CONTROLS" matters.
    if n.is_empty() {
        return Some(ProvedDetailProblem::TooFewNegativeControls);
    }
    let bytes = n.as_bytes();
    let mut value: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let d = match bytes.get(i) {
            Some(&b) if b.is_ascii_digit() => u32::from(b - b'0'),
            Some(_) | None => return Some(ProvedDetailProblem::TooFewNegativeControls),
        };
        value = value.saturating_mul(10).saturating_add(d);
        i += 1;
    }
    if value < MIN_NEGATIVE_CONTROLS {
        return Some(ProvedDetailProblem::TooFewNegativeControls);
    }
    None
}

/// Per axis, the spec is only as verified as its weakest active property or constraint.
pub fn evidence_ceiling(st: &State) -> (SpecLabel, ImplLabel) {
    let mut spec: Option<SpecLabel> = None;
    let mut imp: Option<ImplLabel> = None;
    let mut i = 0;
    while i < st.items.len() {
        if let Some(item) = st.items.get(i) {
            if item.status.is_active() && item.is_graded() {
                spec = match spec {
                    Some(s) if s.rank() <= item.spec_evidence.rank() => Some(s),
                    Some(_) | None => Some(item.spec_evidence),
                };
                imp = match imp {
                    Some(s) if s.rank() <= item.impl_evidence.rank() => Some(s),
                    Some(_) | None => Some(item.impl_evidence),
                };
            }
        }
        i += 1;
    }
    (
        spec.unwrap_or(SpecLabel::FLOOR),
        imp.unwrap_or(ImplLabel::FLOOR),
    )
}

/// The schema-1 ceiling (used only by the format-1 ledger renderer).
pub fn v1_evidence_ceiling(st: &State) -> V1Label {
    let mut out: Option<V1Label> = None;
    let mut i = 0;
    while i < st.items.len() {
        if let Some(item) = st.items.get(i) {
            if item.status.is_active() && item.is_graded() {
                out = match out {
                    Some(s) if s.rank() <= item.v1_evidence.rank() => Some(s),
                    Some(_) | None => Some(item.v1_evidence),
                };
            }
        }
        i += 1;
    }
    out.unwrap_or(V1Label::FLOOR)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROVED: &str = "theorem=theorem_exec_core prover=verus-0.2025 negative_controls=4 surface=docs/spec/surface/";

    #[test]
    fn proved_detail() {
        assert_eq!(proved_detail_problem(PROVED), None);
        assert_eq!(
            proved_detail_problem("theorem=x"),
            Some(ProvedDetailProblem::MissingKeys(vec![
                "prover",
                "negative_controls",
                "surface"
            ]))
        );
        assert_eq!(
            proved_detail_problem("theorem=a;prover=b,negative_controls=3 surface=s"),
            Some(ProvedDetailProblem::TooFewNegativeControls)
        );
        // ASCII digits only: a superscript (`str.isdigit` but not `int()`), an Arabic-Indic or a
        // fullwidth digit is not a count.
        for n in [
            "\u{b2}", "\u{0664}", "\u{ff14}", "4\u{b2}", "\u{2463}", "four", "-5", "+5",
        ] {
            assert_eq!(
                proved_detail_problem(&format!(
                    "theorem=a prover=b negative_controls={n} surface=s"
                )),
                Some(ProvedDetailProblem::TooFewNegativeControls),
                "{n:?}"
            );
        }
        assert_eq!(
            proved_detail_problem("theorem=a prover=b negative_controls=07 surface=s"),
            None
        );
        // A key glued to a previous token is not a key: `xtheorem=` has no separator before `theorem`.
        assert!(
            proved_detail_problem("xtheorem=a prover=b negative_controls=9 surface=s").is_some()
        );
        // The last value of a repeated key wins.
        assert_eq!(
            proved_detail_problem(
                "theorem=a prover=b negative_controls=9 negative_controls=1 surface=s"
            ),
            Some(ProvedDetailProblem::TooFewNegativeControls)
        );
    }
}
