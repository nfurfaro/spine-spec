//! OSC 7501 program-status reports: what a terminal tab should show for this session.
//!
//! A terminal-level protocol, not a Rex API: terminals that don't know OSC 7501 ignore it.
//! Spec: program-status.md (revision 0.4).

use spine_core::pyunicode::{rstrip, strip};
use spine_core::{ProgramStatus, SpineError};

pub const OSC7501_APP: &str = "spine";
/// Longest title, in decoded bytes.
pub const OSC7501_TITLE_MAX: usize = 192;
/// Longest message, in decoded bytes.
pub const OSC7501_MSG_MAX: usize = 2048;

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
pub fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for k in 0..4 {
            if k <= chunk.len() {
                out.push(B64[((n >> (18 - 6 * k)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn is_control(c: char) -> bool {
    matches!(c as u32, 0x00..=0x1f | 0x7f..=0x9f)
}

/// Base64 of UTF-8 text with control characters (which void the report) folded to spaces, cut
/// at a character boundary so it fits; a cut ends in an ellipsis.
fn osc_text(text: &str, max_bytes: usize) -> Result<String, SpineError> {
    let mut clean = String::new();
    let mut in_run = false;
    for c in text.chars() {
        if is_control(c) {
            if !in_run {
                clean.push(' ');
            }
            in_run = true;
        } else {
            clean.push(c);
            in_run = false;
        }
    }
    let clean = strip(&clean);
    let mut raw = clean.as_bytes().to_vec();
    if raw.len() > max_bytes {
        let mut cut = max_bytes - 3;
        while !clean.is_char_boundary(cut) {
            cut -= 1;
        }
        raw = rstrip(&clean[..cut]).as_bytes().to_vec();
        raw.extend_from_slice("\u{2026}".as_bytes());
    }
    if raw.len() > max_bytes {
        return Err(SpineError::Invariant(
            "OSC 7501 text fits its limit".to_string(),
        ));
    }
    Ok(base64(&raw))
}

/// `[A-Za-z0-9_.+-]{1,32}(?:/[A-Za-z0-9_.+-]{1,32}){0,7}`, whole string, at most 128 chars.
fn valid_record_id(id: &str) -> bool {
    let segments: Vec<&str> = id.split('/').collect();
    segments.len() <= 8
        && segments.iter().all(|s| {
            (1..=32).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-'))
        })
        && id.chars().count() <= 128
}

/// One OSC 7501 report for `record_id`; `None` clears that record (and only records beneath it).
/// An illegal record id is a bug in the caller (an invariant violation).
pub fn encode_osc7501(
    status: Option<&ProgramStatus>,
    record_id: &str,
) -> Result<String, SpineError> {
    if !valid_record_id(record_id) {
        return Err(SpineError::Invariant(
            "OSC 7501 id matches the protocol grammar".to_string(),
        ));
    }
    let mut pairs: Vec<String> = Vec::new();
    match status {
        None => {
            pairs.push("state=clear".into());
            pairs.push(format!("id={record_id}"));
        }
        Some(s) => {
            pairs.push(format!("state={}", s.state.as_str()));
            pairs.push(format!("id={record_id}"));
            pairs.push(format!("app={OSC7501_APP}"));
            if let Some(k) = s.state.kind() {
                pairs.push(format!("kind={}", k.as_str()));
            }
            pairs.push(format!("title={}", osc_text(&s.title, OSC7501_TITLE_MAX)?));
            pairs.push(format!("msg={}", osc_text(&s.msg, OSC7501_MSG_MAX)?));
        }
    }
    let seq = format!("\u{1b}]7501;{}\u{1b}\\", pairs.join(":"));
    if !seq.is_ascii() || seq.len() > 4096 {
        return Err(SpineError::Invariant(
            "OSC 7501 report fits 4096 bytes".to_string(),
        ));
    }
    Ok(seq)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn record_ids() {
        assert!(valid_record_id("spine") && valid_record_id("spine/a-1"));
        // Whole-string match: Python's `$` would also have accepted a final newline.
        assert!(!valid_record_id("spine\n") && !valid_record_id("spine/a\n"));
        assert!(!valid_record_id("") && !valid_record_id("a//b") && !valid_record_id("bad id"));
        assert!(!valid_record_id("a/b/c/d/e/f/g/h/i"));
    }
}
