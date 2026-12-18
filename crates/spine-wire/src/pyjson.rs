//! Python-compatible JSON: `json.loads`, `json.dumps` and `repr`, over `serde_json::Value`.
//!
//! The reference implementation was Python, and its JSON behaviour is part of the contract: log
//! lines are `json.dumps(..., sort_keys=True)`, the CLI prints `json.dumps(..., indent=2)` in
//! insertion order, a corrupt log line is reported with the decoder's own message, and error
//! messages quote untrusted values with `repr`. This module reproduces all four exactly.
//!
//! `serde_json` is built with `preserve_order`, so objects keep document order as Python dicts do.
//!
//! Known gaps (Python accepts these, `serde_json::Value` cannot hold them): `NaN`/`Infinity`,
//! floats that overflow to infinity, integers outside `[-2^63, 2^64)`, lone surrogate escapes, and
//! nesting deeper than [`MAX_DEPTH`]. [`loads`] reports each as an error instead (but any decode
//! error Python would raise for the same text still wins).

use serde_json::{Map, Number, Value};

#[path = "pyrepr_tables.rs"]
mod tables;

/// Deepest nesting [`loads`] accepts (bounded so a hostile line cannot overflow the stack;
/// spine never writes more than four levels).
pub const MAX_DEPTH: usize = 128;

/// A decode failure: Python's `JSONDecodeError.msg` and the character offset it points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonError {
    pub msg: String,
    pub pos: usize,
}

impl JsonError {
    /// Python's `str(JSONDecodeError)`: `msg: line L column C (char P)`.
    pub fn full_message(&self, doc: &str) -> String {
        let mut line = 1usize;
        let mut last_nl: Option<usize> = None;
        for (i, c) in doc.chars().enumerate() {
            if i >= self.pos {
                break;
            }
            if c == '\n' {
                line += 1;
                last_nl = Some(i);
            }
        }
        let col = match last_nl {
            Some(n) => self.pos - n,
            None => self.pos + 1,
        };
        format!(
            "{}: line {} column {} (char {})",
            self.msg, line, col, self.pos
        )
    }
}

const UNSUPPORTED: &str =
    "unsupported JSON value (NaN, Infinity, a huge number, a lone surrogate, or deep nesting)";

enum ScanErr {
    /// Python's StopIteration: becomes "Expecting value".
    Stop(usize),
    Decode(&'static str, usize),
}

struct Decoder {
    s: Vec<char>,
    /// Set when Python would accept something `Value` cannot represent; reported only if the
    /// document otherwise decodes, so every Python decode error is still reported as Python does.
    unsupported: Option<usize>,
}

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

fn is_digit(c: Option<char>) -> bool {
    matches!(c, Some('0'..='9'))
}

impl Decoder {
    fn at(&self, i: usize) -> Option<char> {
        self.s.get(i).copied()
    }

    fn slice(&self, a: usize, b: usize) -> String {
        self.s
            .get(a..b)
            .map(|cs| cs.iter().collect())
            .unwrap_or_default()
    }

    fn skip_ws(&self, mut i: usize) -> usize {
        while let Some(c) = self.at(i) {
            if !is_ws(c) {
                break;
            }
            i += 1;
        }
        i
    }

    fn flag(&mut self, pos: usize) {
        if self.unsupported.is_none() {
            self.unsupported = Some(pos);
        }
    }

    fn starts_with(&self, i: usize, lit: &str) -> bool {
        lit.chars()
            .enumerate()
            .all(|(k, c)| self.at(i + k) == Some(c))
    }

    fn scan_once(&mut self, idx: usize, depth: usize) -> Result<(Value, usize), ScanErr> {
        let c = match self.at(idx) {
            Some(c) => c,
            None => return Err(ScanErr::Stop(idx)),
        };
        match c {
            '"' => {
                let (s, end) = self.scan_string(idx + 1)?;
                return Ok((Value::String(s), end));
            }
            '{' | '[' => {
                if depth >= MAX_DEPTH {
                    self.flag(idx);
                    return self.skip_deep(idx);
                }
                return if c == '{' {
                    self.parse_object(idx + 1, depth + 1)
                } else {
                    self.parse_array(idx + 1, depth + 1)
                };
            }
            'n' if self.starts_with(idx, "null") => return Ok((Value::Null, idx + 4)),
            't' if self.starts_with(idx, "true") => return Ok((Value::Bool(true), idx + 4)),
            'f' if self.starts_with(idx, "false") => return Ok((Value::Bool(false), idx + 5)),
            'N' if self.starts_with(idx, "NaN") => {
                self.flag(idx);
                return Ok((Value::Null, idx + 3));
            }
            'I' if self.starts_with(idx, "Infinity") => {
                self.flag(idx);
                return Ok((Value::Null, idx + 8));
            }
            '-' if self.starts_with(idx, "-Infinity") => {
                self.flag(idx);
                return Ok((Value::Null, idx + 9));
            }
            _ => {}
        }
        self.match_number(idx)
    }

    /// Past the depth limit: find the end of this nested value by bracket counting, without
    /// recursing (an approximation; the document is reported as unsupported anyway).
    fn skip_deep(&mut self, idx: usize) -> Result<(Value, usize), ScanErr> {
        let mut level = 0usize;
        let mut i = idx;
        while let Some(c) = self.at(i) {
            match c {
                '"' => {
                    let (_, end) = self.scan_string(i + 1)?;
                    i = end;
                    continue;
                }
                '[' | '{' => level += 1,
                ']' | '}' => {
                    level = level.saturating_sub(1);
                    if level == 0 {
                        return Ok((Value::Null, i + 1));
                    }
                }
                _ => {}
            }
            i += 1;
        }
        Err(ScanErr::Stop(i))
    }

    /// `_match_number_unicode`: ASCII digits only; a dangling `.` or exponent is left unread.
    fn match_number(&mut self, start: usize) -> Result<(Value, usize), ScanErr> {
        let len = self.s.len();
        let mut idx = start;
        if self.at(idx) == Some('-') {
            idx += 1;
            if idx >= len {
                return Err(ScanErr::Stop(start));
            }
        }
        match self.at(idx) {
            Some('1'..='9') => {
                idx += 1;
                while is_digit(self.at(idx)) {
                    idx += 1;
                }
            }
            Some('0') => idx += 1,
            _ => return Err(ScanErr::Stop(start)),
        }
        let mut is_float = false;
        if idx + 1 < len && self.at(idx) == Some('.') && is_digit(self.at(idx + 1)) {
            is_float = true;
            idx += 2;
            while is_digit(self.at(idx)) {
                idx += 1;
            }
        }
        if idx + 1 < len && matches!(self.at(idx), Some('e' | 'E')) {
            let e_start = idx;
            idx += 1;
            if idx + 1 < len && matches!(self.at(idx), Some('-' | '+')) {
                idx += 1;
            }
            while is_digit(self.at(idx)) {
                idx += 1;
            }
            if is_digit(self.at(idx - 1)) {
                is_float = true;
            } else {
                idx = e_start;
            }
        }
        let text = self.slice(start, idx);
        let value = if is_float {
            match text
                .parse::<f64>()
                .ok()
                .filter(|x| x.is_finite())
                .and_then(Number::from_f64)
            {
                Some(n) => Value::Number(n),
                None => {
                    self.flag(start);
                    Value::Null
                }
            }
        } else if let Ok(i) = text.parse::<i64>() {
            Value::Number(i.into())
        } else if let Ok(u) = text.parse::<u64>() {
            Value::Number(u.into())
        } else {
            self.flag(start);
            Value::Null
        };
        Ok((value, idx))
    }

    fn hex4(&self, from: usize) -> Option<u32> {
        let mut v = 0u32;
        for k in 0..4 {
            let d = self.at(from + k)?.to_digit(16)?;
            v = v * 16 + d;
        }
        Some(v)
    }

    /// `scanstring_unicode` with `strict=True`; `end` is just past the opening quote.
    fn scan_string(&mut self, mut end: usize) -> Result<(String, usize), ScanErr> {
        let begin = end - 1;
        let len = self.s.len();
        let mut out = String::new();
        loop {
            let mut next = end;
            let mut term = None;
            while let Some(c) = self.at(next) {
                if c == '"' || c == '\\' {
                    term = Some(c);
                    break;
                }
                if (c as u32) <= 0x1f {
                    return Err(ScanErr::Decode("Invalid control character at", next));
                }
                next += 1;
            }
            let term = match term {
                Some(t) => t,
                None => return Err(ScanErr::Decode("Unterminated string starting at", begin)),
            };
            out.push_str(&self.slice(end, next));
            next += 1;
            if term == '"' {
                return Ok((out, next));
            }
            let esc = match self.at(next) {
                Some(c) => c,
                None => return Err(ScanErr::Decode("Unterminated string starting at", begin)),
            };
            if esc != 'u' {
                end = next + 1;
                let c = match esc {
                    '"' => '"',
                    '\\' => '\\',
                    '/' => '/',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    _ => return Err(ScanErr::Decode("Invalid \\escape", end - 2)),
                };
                out.push(c);
                continue;
            }
            next += 1;
            end = next + 4;
            if end >= len {
                return Err(ScanErr::Decode("Invalid \\uXXXX escape", next - 1));
            }
            let mut c = match self.hex4(next) {
                Some(v) => v,
                None => return Err(ScanErr::Decode("Invalid \\uXXXX escape", end - 5)),
            };
            if (0xD800..=0xDBFF).contains(&c)
                && end + 6 < len
                && self.at(end) == Some('\\')
                && self.at(end + 1) == Some('u')
            {
                let c2 = match self.hex4(end + 2) {
                    Some(v) => v,
                    None => return Err(ScanErr::Decode("Invalid \\uXXXX escape", end + 1)),
                };
                if (0xDC00..=0xDFFF).contains(&c2) {
                    c = 0x10000 + (((c - 0xD800) << 10) | (c2 - 0xDC00));
                    end += 6;
                }
            }
            match char::from_u32(c) {
                Some(ch) => out.push(ch),
                None => {
                    // A lone surrogate: Python keeps it; a Rust String cannot.
                    self.flag(begin);
                    out.push('\u{FFFD}');
                }
            }
        }
    }

    fn parse_object(&mut self, idx: usize, depth: usize) -> Result<(Value, usize), ScanErr> {
        let mut map = Map::new();
        let mut idx = self.skip_ws(idx);
        if self.at(idx) != Some('}') {
            loop {
                if self.at(idx) != Some('"') {
                    return Err(ScanErr::Decode(
                        "Expecting property name enclosed in double quotes",
                        idx,
                    ));
                }
                let (key, next) = self.scan_string(idx + 1)?;
                idx = self.skip_ws(next);
                if self.at(idx) != Some(':') {
                    return Err(ScanErr::Decode("Expecting ':' delimiter", idx));
                }
                idx = self.skip_ws(idx + 1);
                let (val, next) = self.scan_once(idx, depth)?;
                // A repeated key keeps its first position and its last value, as in a Python dict.
                map.insert(key, val);
                idx = self.skip_ws(next);
                if self.at(idx) == Some('}') {
                    break;
                }
                if self.at(idx) != Some(',') {
                    return Err(ScanErr::Decode("Expecting ',' delimiter", idx));
                }
                let comma = idx;
                idx = self.skip_ws(idx + 1);
                if self.at(idx) == Some('}') {
                    return Err(ScanErr::Decode(
                        "Illegal trailing comma before end of object",
                        comma,
                    ));
                }
            }
        }
        Ok((Value::Object(map), idx + 1))
    }

    fn parse_array(&mut self, idx: usize, depth: usize) -> Result<(Value, usize), ScanErr> {
        let mut list = Vec::new();
        let mut idx = self.skip_ws(idx);
        if self.at(idx) != Some(']') {
            loop {
                let (val, next) = self.scan_once(idx, depth)?;
                list.push(val);
                idx = self.skip_ws(next);
                if self.at(idx) == Some(']') {
                    break;
                }
                if self.at(idx) != Some(',') {
                    return Err(ScanErr::Decode("Expecting ',' delimiter", idx));
                }
                let comma = idx;
                idx = self.skip_ws(idx + 1);
                if self.at(idx) == Some(']') {
                    return Err(ScanErr::Decode(
                        "Illegal trailing comma before end of array",
                        comma,
                    ));
                }
            }
        }
        Ok((Value::Array(list), idx + 1))
    }
}

/// `json.loads(text)`, with CPython's C scanner's error messages.
pub fn loads(text: &str) -> Result<Value, JsonError> {
    let mut d = Decoder {
        s: text.chars().collect(),
        unsupported: None,
    };
    if d.at(0) == Some('\u{feff}') {
        return Err(JsonError {
            msg: "Unexpected UTF-8 BOM (decode using utf-8-sig)".to_string(),
            pos: 0,
        });
    }
    let start = d.skip_ws(0);
    let (value, end) = match d.scan_once(start, 0) {
        Ok(v) => v,
        Err(ScanErr::Stop(pos)) => {
            return Err(JsonError {
                msg: "Expecting value".to_string(),
                pos,
            });
        }
        Err(ScanErr::Decode(msg, pos)) => {
            return Err(JsonError {
                msg: msg.to_string(),
                pos,
            });
        }
    };
    let end = d.skip_ws(end);
    if end != d.s.len() {
        return Err(JsonError {
            msg: "Extra data".to_string(),
            pos: end,
        });
    }
    if let Some(pos) = d.unsupported {
        return Err(JsonError {
            msg: UNSUPPORTED.to_string(),
            pos,
        });
    }
    Ok(value)
}

// ---------------------------------------------------------------------------
// json.dumps
// ---------------------------------------------------------------------------

/// The `json.dumps` keyword arguments spine uses.
#[derive(Clone, Copy, Debug)]
pub struct DumpOptions {
    pub indent: Option<usize>,
    pub sort_keys: bool,
    pub ensure_ascii: bool,
    pub item_separator: &'static str,
    pub key_separator: &'static str,
}

impl DumpOptions {
    /// `json.dumps(v)`: ASCII-escaped, `", "` and `": "` separators, insertion order.
    pub const DEFAULT: DumpOptions = DumpOptions {
        indent: None,
        sort_keys: false,
        ensure_ascii: true,
        item_separator: ", ",
        key_separator: ": ",
    };
    /// `json.dumps(v, ensure_ascii=False, sort_keys=True, separators=(",", ":"))`: a log line.
    pub const LOG_LINE: DumpOptions = DumpOptions {
        indent: None,
        sort_keys: true,
        ensure_ascii: false,
        item_separator: ",",
        key_separator: ":",
    };
    /// `json.dumps(v, indent=2, ensure_ascii=False)`: what the CLI prints.
    pub const PRETTY: DumpOptions = DumpOptions {
        indent: Some(2),
        sort_keys: false,
        ensure_ascii: false,
        item_separator: ",",
        key_separator: ": ",
    };
}

/// `json.dumps(value, ...)` byte for byte.
pub fn dumps(value: &Value, opts: &DumpOptions) -> String {
    let mut out = String::new();
    dump_into(&mut out, value, opts, 0);
    out
}

fn newline_indent(out: &mut String, opts: &DumpOptions, level: usize) {
    if let Some(n) = opts.indent {
        out.push('\n');
        for _ in 0..n * level {
            out.push(' ');
        }
    }
}

fn dump_into(out: &mut String, value: &Value, opts: &DumpOptions, level: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&number_repr(n)),
        Value::String(s) => dump_str(out, s, opts.ensure_ascii),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(opts.item_separator);
                }
                newline_indent(out, opts, level + 1);
                dump_into(out, item, opts, level + 1);
            }
            newline_indent(out, opts, level);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            if opts.sort_keys {
                // Python sorts by code point; UTF-8 byte order is the same order.
                entries.sort_by(|a, b| a.0.cmp(b.0));
            }
            out.push('{');
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(opts.item_separator);
                }
                newline_indent(out, opts, level + 1);
                dump_str(out, k, opts.ensure_ascii);
                out.push_str(opts.key_separator);
                dump_into(out, v, opts, level + 1);
            }
            newline_indent(out, opts, level);
            out.push('}');
        }
    }
}

fn push_u_escape(out: &mut String, unit: u32) {
    out.push_str(&format!("\\u{unit:04x}"));
}

fn dump_str(out: &mut String, s: &str, ensure_ascii: bool) {
    out.push('"');
    for c in s.chars() {
        let cp = c as u32;
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            _ if cp < 0x20 => push_u_escape(out, cp),
            _ if ensure_ascii && cp > 0x7e => {
                if cp >= 0x10000 {
                    let v = cp - 0x10000;
                    push_u_escape(out, 0xD800 | (v >> 10));
                    push_u_escape(out, 0xDC00 | (v & 0x3FF));
                } else {
                    push_u_escape(out, cp);
                }
            }
            _ => out.push(c),
        }
    }
    out.push('"');
}

// ---------------------------------------------------------------------------
// repr / str
// ---------------------------------------------------------------------------

/// Python's `float.__repr__`: the shortest digits that round-trip, fixed notation when the decimal
/// point position is in (-4, 16], else `d.ddde+XX`.
pub fn float_repr(x: f64) -> String {
    // Rust's `{:e}` also prints the shortest round-trip digits.
    let sci = format!("{x:e}");
    let (mant, exp) = match sci.split_once('e') {
        Some(p) => p,
        None => return sci,
    };
    let (neg, mant) = match mant.strip_prefix('-') {
        Some(m) => (true, m),
        None => (false, mant),
    };
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let exp: i64 = exp.parse().unwrap_or(0);
    let decpt = exp + 1;
    let n = digits.len() as i64;
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if -4 < decpt && decpt <= 16 {
        if decpt <= 0 {
            out.push_str("0.");
            for _ in 0..(-decpt) {
                out.push('0');
            }
            out.push_str(&digits);
        } else if decpt >= n {
            out.push_str(&digits);
            for _ in 0..(decpt - n) {
                out.push('0');
            }
            out.push_str(".0");
        } else {
            let (a, b) = digits.split_at(decpt as usize);
            out.push_str(a);
            out.push('.');
            out.push_str(b);
        }
    } else {
        let (first, rest) = digits.split_at(1);
        out.push_str(first);
        if !rest.is_empty() {
            out.push('.');
            out.push_str(rest);
        }
        out.push('e');
        out.push(if exp < 0 { '-' } else { '+' });
        out.push_str(&format!("{:02}", exp.abs()));
    }
    out
}

fn number_repr(n: &Number) -> String {
    if let Some(i) = n.as_i64() {
        i.to_string()
    } else if let Some(u) = n.as_u64() {
        u.to_string()
    } else {
        float_repr(n.as_f64().unwrap_or(0.0))
    }
}

/// `str.isprintable()` for one character.
pub fn is_printable(c: char) -> bool {
    let cp = c as u32;
    let t = &tables::NON_PRINTABLE;
    // Binary search over sorted, disjoint, inclusive ranges.
    let (mut lo, mut hi) = (0usize, t.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        let (a, b) = t[mid];
        if cp < a {
            hi = mid;
        } else if cp > b {
            lo = mid + 1;
        } else {
            return false;
        }
    }
    true
}

/// `repr(s)` for a Python `str`.
pub fn repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for c in s.chars() {
        let cp = c as u32;
        if c == quote || c == '\\' {
            out.push('\\');
            out.push(c);
        } else if c == '\t' {
            out.push_str("\\t");
        } else if c == '\n' {
            out.push_str("\\n");
        } else if c == '\r' {
            out.push_str("\\r");
        } else if cp < 0x20 || cp == 0x7f {
            out.push_str(&format!("\\x{cp:02x}"));
        } else if cp < 0x7f || is_printable(c) {
            out.push(c);
        } else if cp <= 0xff {
            out.push_str(&format!("\\x{cp:02x}"));
        } else if cp <= 0xffff {
            out.push_str(&format!("\\u{cp:04x}"));
        } else {
            out.push_str(&format!("\\U{cp:08x}"));
        }
    }
    out.push(quote);
    out
}

/// `repr(v)` for the Python object `json.loads` would build.
pub fn repr(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(b) => (if *b { "True" } else { "False" }).to_string(),
        Value::Number(n) => number_repr(n),
        Value::String(s) => repr_str(s),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(repr).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}: {}", repr_str(k), repr(v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// `repr` of a value that may be absent (`dict.get` returning `None`).
pub fn repr_opt(v: Option<&Value>) -> String {
    match v {
        Some(v) => repr(v),
        None => "None".to_string(),
    }
}

/// `str(v)`, what an f-string interpolates: strings verbatim, everything else as `repr`.
pub fn str_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(other) => repr(other),
        None => "None".to_string(),
    }
}

/// `repr` of a list (`[...]`) or tuple (`(...)`) of strings.
pub fn repr_strs(items: &[&str], tuple: bool) -> String {
    let parts: Vec<String> = items.iter().map(|s| repr_str(s)).collect();
    if tuple {
        format!("({})", parts.join(", "))
    } else {
        format!("[{}]", parts.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_repr_matches_python() {
        let cases = [
            (1.0, "1.0"),
            (1.5, "1.5"),
            (-0.0, "-0.0"),
            (0.0, "0.0"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (123456789.125, "123456789.125"),
            (0.1, "0.1"),
            (1e22, "1e+22"),
            (5e-324, "5e-324"),
            (1.5e300, "1.5e+300"),
        ];
        for (x, want) in cases {
            assert_eq!(float_repr(x), want, "{x}");
        }
    }

    #[test]
    fn repr_str_matches_python() {
        assert_eq!(repr_str("it's"), "\"it's\"");
        assert_eq!(repr_str("it's \"both\""), "'it\\'s \"both\"'");
        assert_eq!(
            repr_str("a\u{0}\u{7f}\u{85}\u{a0}é\u{2028}😀"),
            "'a\\x00\\x7f\\x85\\xa0é\\u2028😀'"
        );
        assert_eq!(repr_str("C1\n"), "'C1\\n'");
    }

    #[test]
    fn loads_errors_match_python() {
        let cases = [
            ("{\"a\":1,}", "Illegal trailing comma before end of object"),
            ("[1,]", "Illegal trailing comma before end of array"),
            ("{\"a\" 1}", "Expecting ':' delimiter"),
            ("[1 2]", "Expecting ',' delimiter"),
            ("\"abc", "Unterminated string starting at"),
            ("\"\\x\"", "Invalid \\escape"),
            ("\"\\u12\"", "Invalid \\uXXXX escape"),
            ("", "Expecting value"),
            ("01", "Extra data"),
            ("{", "Expecting property name enclosed in double quotes"),
            (
                "\u{feff}{}",
                "Unexpected UTF-8 BOM (decode using utf-8-sig)",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(
                loads(input).map_err(|e| e.msg),
                Err(want.to_string()),
                "{input:?}"
            );
        }
        assert!(loads("NaN").is_err());
        assert!(loads("\"\\ud800\"").is_err());
        assert!(loads("123456789012345678901234567890").is_err());
        let deep = "[".repeat(MAX_DEPTH + 5) + &"]".repeat(MAX_DEPTH + 5);
        assert!(loads(&deep).is_err());
        let v = loads("{\"b\":1,\"a\":2,\"b\":3}").ok();
        assert_eq!(
            v.as_ref()
                .map(|v| dumps(v, &DumpOptions::LOG_LINE))
                .as_deref(),
            Some("{\"a\":2,\"b\":3}")
        );
        assert_eq!(v.as_ref().map(repr).as_deref(), Some("{'b': 3, 'a': 2}"));
    }

    #[test]
    fn full_message_matches_python() {
        let doc = "{\n  \"a\": }";
        let err = loads(doc).err().map(|e| e.full_message(doc));
        assert_eq!(
            err.as_deref(),
            Some("Expecting value: line 2 column 8 (char 9)")
        );
    }
}
