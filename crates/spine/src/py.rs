//! Small pieces of Python semantics the reference shell relies on, reproduced exactly.

use spine_core::pyunicode::{decimal_value, is_space, strip};

/// `shlex.quote`.
pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let safe = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if safe {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// `[a-z0-9][a-z0-9_-]{0,39}`, matching the whole string (`--name`).
pub fn is_spec_name(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => {}
        Some(_) | None => return false,
    }
    let rest: Vec<char> = chars.collect();
    rest.len() <= 39
        && rest
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-')
}

/// `[A-Za-z0-9][A-Za-z0-9:_-]{0,127}`, matching the whole string (Rex session and block ids:
/// never a flag).
pub fn is_rex_id(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphanumeric() => {}
        Some(_) | None => return false,
    }
    let rest: Vec<char> = chars.collect();
    rest.len() <= 127
        && rest
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-'))
}

/// `draft|T[1-9][0-9]{0,4}|[PCFMD][1-9][0-9]{0,4}`, matching the whole string (note targets).
pub fn is_note_target(s: &str) -> bool {
    if s == "draft" {
        return true;
    }
    let b = s.as_bytes();
    match b.first() {
        Some(b'T' | b'P' | b'C' | b'F' | b'M' | b'D') => {}
        Some(_) | None => return false,
    }
    let digits = b.get(1..).unwrap_or(&[]);
    (1..=5).contains(&digits.len())
        && digits.iter().all(u8::is_ascii_digit)
        && digits.first() != Some(&b'0')
}

/// Python's `int(text)` for base 10: surrounding whitespace, a sign, any Unicode decimal
/// digits, single underscores between digits. Saturates far outside `i128`.
pub fn py_int(text: &str) -> Option<i128> {
    let t = strip(text);
    let (neg, digits) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let mut value: i128 = 0;
    let mut prev_digit = false;
    let mut any = false;
    for c in digits.chars() {
        if c == '_' {
            if !prev_digit {
                return None;
            }
            prev_digit = false;
            continue;
        }
        let d = decimal_value(c)?;
        value = value.saturating_mul(10).saturating_add(i128::from(d));
        prev_digit = true;
        any = true;
    }
    if !any || !prev_digit {
        return None;
    }
    Some(if neg { -value } else { value })
}

/// Python's `float(text)`: whitespace, underscores between digits, Unicode decimal digits,
/// `inf`/`infinity`/`nan` in any case.
pub fn py_float(text: &str) -> Option<f64> {
    let t = strip(text);
    let mut ascii = String::new();
    let mut prev_digit = false;
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            let next_digit = chars.peek().is_some_and(|n| decimal_value(*n).is_some());
            if !prev_digit || !next_digit {
                return None;
            }
            continue;
        }
        match decimal_value(c) {
            Some(d) => {
                ascii.push(char::from(b'0' + d as u8));
                prev_digit = true;
            }
            None => {
                if c.is_whitespace() || is_space(c) || !c.is_ascii() {
                    return None;
                }
                ascii.push(c);
                prev_digit = false;
            }
        }
    }
    let lower = ascii.to_ascii_lowercase();
    let unsigned = lower.trim_start_matches(['+', '-']);
    if unsigned.len() + 1 < lower.len() {
        return None;
    }
    match unsigned {
        "inf" | "infinity" | "nan" => {}
        _ => {
            if unsigned.contains(|c: char| c.is_ascii_alphabetic() && c != 'e') {
                return None;
            }
        }
    }
    lower.parse::<f64>().ok()
}

/// Universal-newline translation, as Python's text-mode `read_text` applies it.
pub fn universal_newlines(s: String) -> String {
    if !s.contains('\r') {
        return s;
    }
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// Constant-time equality (`secrets.compare_digest`) for ASCII strings.
pub fn compare_digest(a: &[u8], b: &[u8]) -> bool {
    let mut diff: u8 = u8::from(a.len() != b.len());
    let n = a.len().max(b.len());
    for i in 0..n {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote() {
        assert_eq!(shlex_quote(""), "''");
        assert_eq!(shlex_quote("/tmp/a-b_c.d"), "/tmp/a-b_c.d");
        assert_eq!(shlex_quote("/tmp/re po"), "'/tmp/re po'");
        assert_eq!(shlex_quote("it's"), "'it'\"'\"'s'");
    }

    #[test]
    fn patterns_match_the_whole_string() {
        assert!(is_spec_name("billing"));
        assert!(!is_spec_name("Billing") && !is_spec_name("") && !is_spec_name(&"a".repeat(41)));
        assert!(is_spec_name(&"a".repeat(40)));
        assert!(is_rex_id("session:abc") && is_rex_id("b"));
        assert!(!is_rex_id("-session") && !is_rex_id("block;rm -rf"));
        assert!(is_note_target("draft") && is_note_target("T12") && is_note_target("C1"));
        // Python's `$` also matched before a final newline; these used to be accepted.
        for s in ["billing\n", "draft\n", "T1\n", "C1\n", "a\n\n"] {
            assert!(!is_spec_name(s), "{s:?}");
            assert!(!is_rex_id(s), "{s:?}");
            assert!(!is_note_target(s), "{s:?}");
        }
        assert!(!is_note_target("C0") && !is_note_target("C123456") && !is_note_target("../x"));
    }

    #[test]
    fn ints_and_floats() {
        assert_eq!(py_int(" 42 "), Some(42));
        assert_eq!(py_int("+1_000"), Some(1000));
        assert_eq!(py_int("-7"), Some(-7));
        assert_eq!(py_int("\u{663}"), Some(3));
        assert_eq!(py_int("1__0"), None);
        assert_eq!(py_int("_1"), None);
        assert_eq!(py_int("1_"), None);
        assert_eq!(py_int("x"), None);
        assert_eq!(py_int(""), None);
        assert_eq!(py_float("0.3"), Some(0.3));
        assert_eq!(py_float(" 1_0.5 "), Some(10.5));
        assert_eq!(py_float("-Infinity"), Some(f64::NEG_INFINITY));
        assert!(py_float("nan").is_some_and(f64::is_nan));
        assert_eq!(py_float("1e3"), Some(1000.0));
        assert_eq!(py_float("abc"), None);
        assert_eq!(py_float("--1"), None);
    }

    #[test]
    fn digest() {
        assert!(compare_digest(b"abc", b"abc"));
        assert!(!compare_digest(b"abc", b"abd"));
        assert!(!compare_digest(b"abc", b"ab"));
        assert!(!compare_digest(b"", b"a"));
    }
}
