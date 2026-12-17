// SPDX-License-Identifier: AGPL-3.0-only
//! identity-services: copied unchanged (below this note) from `ozma-mesh-connect/src/pyhttp.rs`
//! (branch controller-migration/r-mesh-connect, commit 4929e3b60, sha256 of
//! that copy `59465be2…`). Its own provenance follows.
//!
//! Copied verbatim from `ozma-nodes-proxy/src/pyhttp.rs` (branch
//! controller-migration/r-nodes-proxy, commit e5af47c06; sha256 of the original
//! `8253e802…`). Keep the copies identical until they move into a shared
//! crate (README, *Shared Python fidelity code*); additions for mesh-connect live
//! in `pyextra.rs`.
//!
//! Request parsing with the legacy controller's semantics: Starlette query
//! parameters, `urllib.parse` quoting, pydantic's lax `int`/`bool` parsing of
//! query and path values, Python's `int()` and `str.strip()`.

/// `urllib.parse.unquote(s, errors="replace")`.
pub fn unquote(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (b.get(i + 1).and_then(|c| hex(*c)), b.get(i + 2).and_then(|c| hex(*c))) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `urllib.parse.parse_qsl(q, keep_blank_values=True)` as Starlette uses it.
pub fn parse_qsl(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (unquote(&k.replace('+', " ")), unquote(&v.replace('+', " ")))
        })
        .collect()
}

/// Starlette `QueryParams`: ordered pairs; `get` is the last value of a key.
#[derive(Debug, Clone, Default)]
pub struct Query(pub Vec<(String, String)>);

impl Query {
    pub fn parse(raw: &str) -> Self {
        Self(parse_qsl(raw))
    }

    /// `query_params.get(key)` / `query_params[key]`: the last value.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub fn getlist(&self, key: &str) -> Vec<&str> {
        self.0.iter().filter(|(k, _)| k == key).map(|(_, v)| v.as_str()).collect()
    }

    /// Distinct keys in first-seen order (iteration over `query_params`).
    pub fn keys(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for (k, _) in &self.0 {
            if !out.contains(&k.as_str()) {
                out.push(k);
            }
        }
        out
    }

    /// `dict(query_params)`: first-seen key order, last value.
    pub fn dict(&self) -> Vec<(&str, &str)> {
        self.keys().into_iter().map(|k| (k, self.get(k).unwrap_or(""))).collect()
    }

    pub fn contains(&self, key: &str) -> bool {
        self.0.iter().any(|(k, _)| k == key)
    }
}

fn quote_with(s: &str, safe: &str, plus: bool) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric() || "_.-~".contains(c) || (b < 0x80 && safe.contains(c)) {
            out.push(c);
        } else if plus && c == ' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `urllib.parse.quote(s, safe=safe)`.
pub fn quote(s: &str, safe: &str) -> String {
    quote_with(s, safe, false)
}

/// `urllib.parse.urlencode(pairs)` (`quote_plus`, `safe=""`).
pub fn urlencode<'a, I: IntoIterator<Item = (&'a str, &'a str)>>(pairs: I) -> String {
    pairs
        .into_iter()
        .map(|(k, v)| format!("{}={}", quote_with(k, "", true), quote_with(v, "", true)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Python `str.isspace` for one character.
pub fn py_isspace(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python `str.strip()`.
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(py_isspace)
}

/// An arbitrary-size Python `int`, kept as sign and canonical digits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyInt {
    pub negative: bool,
    /// No leading zeros; "0" for zero.
    pub digits: String,
}

impl PyInt {
    fn new(negative: bool, digits: &str) -> Self {
        let d = digits.trim_start_matches('0');
        let digits = if d.is_empty() { "0".to_string() } else { d.to_string() };
        let negative = negative && digits != "0";
        Self { negative, digits }
    }

    pub fn from_i64(v: i64) -> Self {
        Self::new(v < 0, &v.unsigned_abs().to_string())
    }

    /// Python `int.__str__`.
    pub fn text(&self) -> String {
        format!("{}{}", if self.negative { "-" } else { "" }, self.digits)
    }

    fn cmp_abs(&self, other: &Self) -> std::cmp::Ordering {
        self.digits
            .len()
            .cmp(&other.digits.len())
            .then_with(|| self.digits.cmp(&other.digits))
    }

    /// Numeric order.
    pub fn compare(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering::*;
        match (self.negative, other.negative) {
            (false, true) => Greater,
            (true, false) => Less,
            (false, false) => self.cmp_abs(other),
            (true, true) => other.cmp_abs(self),
        }
    }

    /// `max(lo, min(self, hi))`.
    pub fn clamp(&self, lo: i64, hi: i64) -> Self {
        let (lo, hi) = (Self::from_i64(lo), Self::from_i64(hi));
        if self.compare(&lo).is_lt() {
            lo
        } else if self.compare(&hi).is_gt() {
            hi
        } else {
            self.clone()
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        if self.negative {
            return None;
        }
        self.digits.parse().ok()
    }
}

/// Digits with single underscores between digits (Python numeric literal rule).
fn underscored_digits(s: &str) -> Option<String> {
    if s.is_empty() || s.starts_with('_') || s.ends_with('_') || s.contains("__") {
        return None;
    }
    if !s.chars().all(|c| c.is_ascii_digit() || c == '_') {
        return None;
    }
    Some(s.replace('_', ""))
}

/// Python `int(s)` for base-10 text (used on `Content-Length`).
pub fn py_int(s: &str) -> Option<PyInt> {
    let t = py_strip(s);
    let (neg, rest) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    underscored_digits(rest).map(|d| PyInt::new(neg, &d))
}

/// pydantic's lax `int` from a query or path string: `int()` rules plus an
/// all-zero fraction (`"1.00"`).
pub fn pydantic_int(s: &str) -> Option<PyInt> {
    let t = py_strip(s);
    let (neg, rest) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let (int_part, frac) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    if let Some(f) = frac {
        if f.is_empty() || !f.chars().all(|c| c == '0') {
            return None;
        }
    }
    underscored_digits(int_part).map(|d| PyInt::new(neg, &d))
}

/// pydantic's lax `bool` from a string.
pub fn pydantic_bool(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
        "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
        _ => None,
    }
}

/// FastAPI's JSON body decision (`strict_content_type=True`): parse as JSON
/// only for `application/json` or `application/*+json`.
pub fn is_json_content_type(value: Option<&str>) -> bool {
    let Some(v) = value else { return false };
    let main = v.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match main.split_once('/') {
        Some(("application", sub)) => sub == "json" || sub.ends_with("+json"),
        _ => false,
    }
}

/// Python `str.isdigit()` restricted by `isascii()`: ASCII digits only.
pub fn ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pydantic_int_rules() {
        for (s, want) in [
            ("1.00", Some("1")),
            ("1_0", Some("10")),
            (" -7 ", Some("-7")),
            ("+0", Some("0")),
            ("00012", Some("12")),
            ("-1.0", Some("-1")),
            ("99999999999999999999999", Some("99999999999999999999999")),
            ("1.5", None),
            ("1__0", None),
            ("_1", None),
            ("1.", None),
            (".5", None),
            ("1e3", None),
            ("", None),
            ("1 0", None),
            ("\u{ff11}", None),
        ] {
            assert_eq!(pydantic_int(s).map(|i| i.text()), want.map(str::to_string), "{s:?}");
        }
        assert_eq!(pydantic_int("-0").unwrap().text(), "0");
        assert_eq!(pydantic_int("500").unwrap().clamp(1, 100).text(), "100");
        assert_eq!(pydantic_int("-5").unwrap().clamp(16, 240).text(), "16");
    }

    #[test]
    fn quoting() {
        assert_eq!(quote("a b/é~", ""), "a%20b%2F%C3%A9~");
        assert_eq!(urlencode([("lines", "a b"), ("x/", "~1")]), "lines=a+b&x%2F=~1");
        assert_eq!(Query::parse("x=1&y=a%20b&x=2&z").get("x"), Some("2"));
        assert_eq!(Query::parse("z").get("z"), Some(""));
        assert_eq!(py_strip("\u{1f} 30 \u{a0}"), "30");
    }
}
