//! ISO-8601 timestamps with an explicit offset, parsed exactly as the reference does.
//!
//! The reference full-matches `(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d{1,9})?(Z|[+-]\d{2}:\d{2})`
//! with `\d` restricted to ASCII `0-9` (corpus v3; the Python reference accepted any Unicode decimal
//! digit), and nothing may follow (not even a final `"\n"`). Day 31 is accepted in every month and second 60 is accepted; the offset is not
//! range-checked.

use crate::pyjson::repr_str;
use spine_core::{SpineError, Timestamp};

struct Cursor<'a> {
    s: &'a [char],
    i: usize,
}

impl Cursor<'_> {
    fn digits(&mut self, n: usize) -> Option<i64> {
        let mut v: i64 = 0;
        for _ in 0..n {
            let c = *self.s.get(self.i)?;
            if !c.is_ascii_digit() {
                return None;
            }
            v = v * 10 + i64::from(u32::from(c) - u32::from('0'));
            self.i += 1;
        }
        Some(v)
    }

    fn lit(&mut self, c: char) -> Option<()> {
        if self.s.get(self.i) == Some(&c) {
            self.i += 1;
            Some(())
        } else {
            None
        }
    }
}

struct Fields {
    y: i64,
    mo: i64,
    d: i64,
    hh: i64,
    mm: i64,
    ss: i64,
    offset: i64,
}

fn match_iso(body: &[char]) -> Option<Fields> {
    let mut c = Cursor { s: body, i: 0 };
    let y = c.digits(4)?;
    c.lit('-')?;
    let mo = c.digits(2)?;
    c.lit('-')?;
    let d = c.digits(2)?;
    c.lit('T')?;
    let hh = c.digits(2)?;
    c.lit(':')?;
    let mm = c.digits(2)?;
    c.lit(':')?;
    let ss = c.digits(2)?;
    if c.s.get(c.i) == Some(&'.') {
        c.i += 1;
        let start = c.i;
        while c.s.get(c.i).is_some_and(char::is_ascii_digit) {
            c.i += 1;
        }
        let n = c.i - start;
        if !(1..=9).contains(&n) {
            return None;
        }
    }
    let offset = match c.s.get(c.i) {
        Some('Z') => {
            c.i += 1;
            0
        }
        Some(&sign @ ('+' | '-')) => {
            c.i += 1;
            let oh = c.digits(2)?;
            c.lit(':')?;
            let om = c.digits(2)?;
            let off = oh * 3600 + om * 60;
            if sign == '+' { off } else { -off }
        }
        _ => return None,
    };
    if c.i != body.len() {
        return None;
    }
    Some(Fields {
        y,
        mo,
        d,
        hh,
        mm,
        ss,
        offset,
    })
}

/// Unix seconds of an ISO-8601 timestamp with an explicit offset (proleptic Gregorian).
pub fn epoch_seconds(iso: &str) -> Result<i64, SpineError> {
    let chars: Vec<char> = iso.chars().collect();
    let f = match match_iso(&chars) {
        Some(f) => f,
        None => {
            return Err(SpineError::Invalid(format!(
                "timestamp {} is not ISO-8601 with an offset",
                repr_str(iso)
            )));
        }
    };
    if !((1..=12).contains(&f.mo)
        && (1..=31).contains(&f.d)
        && f.hh <= 23
        && f.mm <= 59
        && f.ss <= 60)
    {
        return Err(SpineError::Invalid(format!(
            "timestamp {} is out of range",
            repr_str(iso)
        )));
    }
    // days_from_civil (Howard Hinnant): days since 1970-01-01.
    let y2 = f.y - i64::from(f.mo <= 2);
    let era = (if y2 >= 0 { y2 } else { y2 - 399 }).div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (f.mo + if f.mo > 2 { -3 } else { 9 }) + 2).div_euclid(5) + f.d - 1;
    let doe = yoe * 365 + yoe.div_euclid(4) - yoe.div_euclid(100) + doy;
    let days = era * 146097 + doe - 719468;
    Ok(days * 86400 + f.hh * 3600 + f.mm * 60 + f.ss - f.offset)
}

/// Parse a timestamp into the core's [`Timestamp`] (the text is kept verbatim).
pub fn parse_timestamp(iso: &str) -> Result<Timestamp, SpineError> {
    Ok(Timestamp {
        iso: iso.to_string(),
        epoch: epoch_seconds(iso)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epochs() {
        assert_eq!(epoch_seconds("2026-01-01T00:00:00Z"), Ok(1_767_225_600));
        assert_eq!(
            epoch_seconds("2026-01-01T05:30:00+05:30"),
            Ok(1_767_225_600)
        );
        assert_eq!(
            epoch_seconds("2026-01-01T00:00:00.123456789Z"),
            Ok(1_767_225_600)
        );
        // Whole-string match: a final newline (which Python's `$` let through) is not ISO-8601.
        assert_eq!(
            epoch_seconds("2026-01-01T00:00:00Z\n"),
            Err(SpineError::Invalid(
                "timestamp '2026-01-01T00:00:00Z\\n' is not ISO-8601 with an offset".into()
            ))
        );
        assert!(epoch_seconds("2026-01-01T00:00:00+05:30\n").is_err());
        assert!(epoch_seconds("2026-01-01T00:00:00.1234567890Z").is_err());
        // ASCII digits only (corpus v3): Arabic-Indic, fullwidth and superscript digits are not ISO-8601.
        assert!(epoch_seconds("\u{662}\u{660}\u{662}\u{666}-01-01T00:00:00Z").is_err());
        assert!(epoch_seconds("2026-01-01T00:00:00.\u{ff11}Z").is_err());
        assert!(epoch_seconds("2026-01-01T00:00:00+0\u{b2}:00").is_err());
        assert_eq!(
            epoch_seconds("2026-13-01T00:00:00Z"),
            Err(SpineError::Invalid(
                "timestamp '2026-13-01T00:00:00Z' is out of range".into()
            ))
        );
    }
}
