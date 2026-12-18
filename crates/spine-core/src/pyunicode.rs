//! Python's notion of whitespace and digits, so string rules match the reference exactly.
//!
//! Python's `str.strip()`, `str.isspace()` and the regex class `\s` share one whitespace set, which
//! differs from Rust's `char::is_whitespace` (Python adds U+001C..U+001F). `\d` and `int()` accept
//! every decimal digit (category Nd), not just ASCII.
//!
//! The tables in `pyunicode_tables.rs` were generated with CPython 3.14 (Unicode 16.0.0):
//!
//! ```text
//! zeros = [c for c in range(0x110000) if chr(c).isdecimal() and unicodedata.decimal(chr(c)) == 0]
//! digit_not_decimal = ranges(c for c in range(0x110000) if chr(c).isdigit() and not chr(c).isdecimal())
//! ```

#[path = "pyunicode_tables.rs"]
mod tables;

/// `str.isspace()` for one character.
pub fn is_space(c: char) -> bool {
    matches!(
        c as u32,
        0x09..=0x0D
            | 0x1C..=0x20
            | 0x85
            | 0xA0
            | 0x1680
            | 0x2000..=0x200A
            | 0x2028
            | 0x2029
            | 0x202F
            | 0x205F
            | 0x3000
    )
}

/// `str.strip()` with no arguments.
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `str.rstrip()` with no arguments.
pub fn rstrip(s: &str) -> &str {
    s.trim_end_matches(is_space)
}

/// The digit value of a decimal digit (`str.isdecimal()`, regex `\d`), or `None`.
pub fn decimal_value(c: char) -> Option<u32> {
    let cp = c as u32;
    let mut i = 0;
    while i < tables::DECIMAL_ZEROS.len() {
        if let Some(&zero) = tables::DECIMAL_ZEROS.get(i) {
            if cp >= zero && cp <= zero.saturating_add(9) {
                return Some(cp - zero);
            }
            if zero > cp {
                return None;
            }
        }
        i += 1;
    }
    None
}

/// `str.isdigit()` for one character: decimal digits plus superscripts, circled digits and the like.
pub fn is_digit(c: char) -> bool {
    if decimal_value(c).is_some() {
        return true;
    }
    let cp = c as u32;
    let mut i = 0;
    while i < tables::DIGIT_NOT_DECIMAL.len() {
        if let Some(&(lo, hi)) = tables::DIGIT_NOT_DECIMAL.get(i) {
            if cp >= lo && cp <= hi {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_matches_python() {
        assert!(is_space('\u{1c}') && is_space('\u{3000}') && is_space('\u{85}'));
        assert!(!is_space('\u{200b}') && !is_space('a'));
        assert_eq!(strip("\u{1c} x \u{2028}"), "x");
    }

    #[test]
    fn digits_match_python() {
        assert_eq!(decimal_value('7'), Some(7));
        assert_eq!(decimal_value('\u{0664}'), Some(4));
        assert_eq!(decimal_value('\u{00b2}'), None);
        assert!(is_digit('\u{00b2}') && is_digit('\u{2460}') && !is_digit('x'));
    }
}
