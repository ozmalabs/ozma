// SPDX-License-Identifier: AGPL-3.0-only
//! identity-services: copied unchanged (below this note) from `ozma-mesh-connect/src/pyjson.rs`
//! (branch controller-migration/r-mesh-connect, commit 4929e3b60, sha256 of
//! that copy `933015f9…`). Its own provenance follows.
//!
//! Copied verbatim from `ozma-nodes-proxy/src/pyjson.rs` (branch
//! controller-migration/r-nodes-proxy, commit e5af47c06; sha256 of the original
//! `06780ada…`). Keep the copies identical until they move into a shared
//! crate (README, *Shared Python fidelity code*); additions for mesh-connect live
//! in `pyextra.rs`.
//!
//! JSON with the legacy controller's Python semantics.
//!
//! Values are `serde_json::Value` built with `preserve_order` and
//! `arbitrary_precision`, so member order and integers beyond 64 bits survive.
//! Around that:
//!
//! * [`scan`] is CPython's `json` scanner (the `_json` C accelerator of
//!   Python 3.12): it reports the same error message and character position
//!   as `json.loads`, which FastAPI copies into its 422 bodies.
//! * Node bodies are decoded as `json.loads` would ([`loads_node`]): `NaN`,
//!   `Infinity` and lone surrogate escapes are accepted there, because the
//!   legacy proxy accepted them; non-finite numbers become an overflowing
//!   literal so the renderers can apply Python's output rule.
//! * Client bodies ([`loads_client`]) stay strict: `NaN`/`Infinity` and lone
//!   surrogates are rejected (the JSON-fidelity rule), at the position where
//!   CPython would have accepted them.
//! * Output has two renderers: [`render_model`] is pydantic-core's JSON (what
//!   FastAPI uses for a handler's return value: shortest float text, `NaN` and
//!   infinities as `null`), and [`render_py`] is `json.dumps` (what
//!   `JSONResponse`, `HTTPException` bodies and forwarded node requests use:
//!   `float.__repr__`, non-finite numbers refused).

use serde_json::{Map, Number, Value};

/// A CPython `json.JSONDecodeError`: its `msg` and character `pos`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    pub msg: &'static str,
    pub pos: usize,
}

/// What [`scan`] found besides validity.
#[derive(Debug, Clone, Default)]
pub struct Scanned {
    /// Strict JSON equivalent: `NaN`/`Infinity` become `±1e999999`, lone
    /// surrogate escapes become `\ufffd`.
    pub text: String,
    pub nonfinite: bool,
    pub lone_surrogate: bool,
    /// Some object repeats a member name.
    pub duplicate_key: bool,
}

/// Literal that `arbitrary_precision` keeps and that parses to infinity.
const INF: &str = "1e999999";

struct Scanner<'a> {
    chars: Vec<char>,
    out: String,
    allow_nonfinite: bool,
    nonfinite: bool,
    lone_surrogate: bool,
    duplicate_key: bool,
    _src: &'a str,
}

fn ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

impl Scanner<'_> {
    fn at(&self, i: usize) -> Option<char> {
        self.chars.get(i).copied()
    }

    fn skip_ws(&mut self, mut i: usize) -> usize {
        while let Some(c) = self.at(i) {
            if !ws(c) {
                break;
            }
            self.out.push(c);
            i += 1;
        }
        i
    }

    fn lit(&self, i: usize, word: &str) -> bool {
        word.chars().enumerate().all(|(k, c)| self.at(i + k) == Some(c))
    }

    /// `scan_once`: Err(pos) is a StopIteration ("Expecting value" there).
    fn value(&mut self, i: usize) -> Result<usize, ScanErr> {
        match self.at(i) {
            None => Err(ScanErr::Stop(i)),
            Some('"') => self.string(i + 1),
            Some('{') => self.object(i + 1),
            Some('[') => self.array(i + 1),
            Some('n') if self.lit(i, "null") => {
                self.out.push_str("null");
                Ok(i + 4)
            }
            Some('t') if self.lit(i, "true") => {
                self.out.push_str("true");
                Ok(i + 4)
            }
            Some('f') if self.lit(i, "false") => {
                self.out.push_str("false");
                Ok(i + 5)
            }
            Some('N') if self.lit(i, "NaN") && self.allow_nonfinite => {
                self.nonfinite = true;
                self.out.push_str(INF);
                Ok(i + 3)
            }
            Some('I') if self.lit(i, "Infinity") && self.allow_nonfinite => {
                self.nonfinite = true;
                self.out.push_str(INF);
                Ok(i + 8)
            }
            Some('-') if self.lit(i, "-Infinity") && self.allow_nonfinite => {
                self.nonfinite = true;
                self.out.push('-');
                self.out.push_str(INF);
                Ok(i + 9)
            }
            Some(c) if c == '-' || c.is_ascii_digit() => self.number(i),
            Some(_) => Err(ScanErr::Stop(i)),
        }
    }

    fn number(&mut self, start: usize) -> Result<usize, ScanErr> {
        let digit = |s: &Self, i: usize| s.at(i).is_some_and(|c| c.is_ascii_digit());
        let mut i = start;
        if self.at(i) == Some('-') {
            i += 1;
        }
        match self.at(i) {
            Some('0') => i += 1,
            Some(c) if c.is_ascii_digit() => {
                while digit(self, i) {
                    i += 1;
                }
            }
            _ => return Err(ScanErr::Stop(start)),
        }
        if self.at(i) == Some('.') && digit(self, i + 1) {
            i += 1;
            while digit(self, i) {
                i += 1;
            }
        }
        if matches!(self.at(i), Some('e' | 'E')) {
            let mut j = i + 1;
            if matches!(self.at(j), Some('+' | '-')) {
                j += 1;
            }
            if digit(self, j) {
                while digit(self, j) {
                    j += 1;
                }
                i = j;
            }
        }
        let text: String = self.chars[start..i].iter().collect();
        self.out.push_str(&text);
        Ok(i)
    }

    /// `scanstring` with `strict=True`; `i` is just after the opening quote.
    fn string(&mut self, mut i: usize) -> Result<usize, ScanErr> {
        let begin = i - 1;
        self.out.push('"');
        loop {
            let Some(c) = self.at(i) else {
                return Err(ScanErr::Msg("Unterminated string starting at", begin));
            };
            match c {
                '"' => {
                    self.out.push('"');
                    return Ok(i + 1);
                }
                '\\' => {
                    let Some(e) = self.at(i + 1) else {
                        return Err(ScanErr::Msg("Unterminated string starting at", begin));
                    };
                    match e {
                        '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' => {
                            self.out.push('\\');
                            self.out.push(e);
                            i += 2;
                        }
                        'u' => {
                            let (unit, next) = self.hex4(i + 2, i + 1)?;
                            if (0xD800..0xDC00).contains(&unit)
                                && self.at(next) == Some('\\')
                                && self.at(next + 1) == Some('u')
                            {
                                if let Ok((low, after)) = self.hex4(next + 2, next + 1) {
                                    if (0xDC00..0xE000).contains(&low) {
                                        self.out.push_str(&format!("\\u{unit:04x}\\u{low:04x}"));
                                        i = after;
                                        continue;
                                    }
                                }
                            }
                            if (0xD800..0xE000).contains(&unit) {
                                self.lone_surrogate = true;
                                self.out.push_str("\\ufffd");
                            } else {
                                self.out.push_str(&format!("\\u{unit:04x}"));
                            }
                            i = next;
                        }
                        _ => return Err(ScanErr::Msg("Invalid \\escape", i)),
                    }
                }
                c if (c as u32) < 0x20 => return Err(ScanErr::Msg("Invalid control character at", i)),
                c => {
                    self.out.push(c);
                    i += 1;
                }
            }
        }
    }

    /// Four hex digits at `i`; `u_at` is the index of the `u`.
    fn hex4(&self, i: usize, u_at: usize) -> Result<(u32, usize), ScanErr> {
        if i + 4 >= self.chars.len() {
            return Err(ScanErr::Msg("Invalid \\uXXXX escape", u_at));
        }
        let mut v = 0u32;
        for k in 0..4 {
            let d = self.chars[i + k]
                .to_digit(16)
                .ok_or(ScanErr::Msg("Invalid \\uXXXX escape", u_at))?;
            v = v * 16 + d;
        }
        Ok((v, i + 4))
    }

    fn object(&mut self, i: usize) -> Result<usize, ScanErr> {
        self.out.push('{');
        let mut i = self.skip_ws(i);
        match self.at(i) {
            Some('"') => {}
            Some('}') => {
                self.out.push('}');
                return Ok(i + 1);
            }
            _ => return Err(ScanErr::Msg("Expecting property name enclosed in double quotes", i)),
        }
        let mut keys = std::collections::HashSet::new();
        loop {
            let key_start = self.out.len();
            i = self.string(i + 1)?;
            let key: String = serde_json::from_str(&self.out[key_start..]).unwrap_or_default();
            if !keys.insert(key) {
                self.duplicate_key = true;
            }
            i = self.skip_ws(i);
            if self.at(i) != Some(':') {
                return Err(ScanErr::Msg("Expecting ':' delimiter", i));
            }
            self.out.push(':');
            i = self.skip_ws(i + 1);
            i = self.value(i).map_err(ScanErr::expecting)?;
            i = self.skip_ws(i);
            match self.at(i) {
                Some('}') => {
                    self.out.push('}');
                    return Ok(i + 1);
                }
                Some(',') => {
                    self.out.push(',');
                    i = self.skip_ws(i + 1);
                    if self.at(i) != Some('"') {
                        return Err(ScanErr::Msg("Expecting property name enclosed in double quotes", i));
                    }
                }
                _ => return Err(ScanErr::Msg("Expecting ',' delimiter", i)),
            }
        }
    }

    fn array(&mut self, i: usize) -> Result<usize, ScanErr> {
        self.out.push('[');
        let mut i = self.skip_ws(i);
        if self.at(i) == Some(']') {
            self.out.push(']');
            return Ok(i + 1);
        }
        loop {
            i = self.value(i).map_err(ScanErr::expecting)?;
            i = self.skip_ws(i);
            match self.at(i) {
                Some(']') => {
                    self.out.push(']');
                    return Ok(i + 1);
                }
                Some(',') => {
                    self.out.push(',');
                    i = self.skip_ws(i + 1);
                }
                _ => return Err(ScanErr::Msg("Expecting ',' delimiter", i)),
            }
        }
    }
}

enum ScanErr {
    Stop(usize),
    Msg(&'static str, usize),
}

impl ScanErr {
    fn expecting(self) -> ScanErr {
        match self {
            ScanErr::Stop(p) => ScanErr::Msg("Expecting value", p),
            m => m,
        }
    }
}

/// `json.loads(text)` validity with CPython's error, and the strict copy.
pub fn scan(text: &str, allow_nonfinite: bool) -> Result<Scanned, DecodeError> {
    let mut s = Scanner {
        chars: text.chars().collect(),
        out: String::with_capacity(text.len()),
        allow_nonfinite,
        nonfinite: false,
        lone_surrogate: false,
        duplicate_key: false,
        _src: text,
    };
    let start = s.skip_ws(0);
    let end = match s.value(start) {
        Ok(e) => e,
        Err(ScanErr::Stop(p)) => return Err(DecodeError { msg: "Expecting value", pos: p }),
        Err(ScanErr::Msg(m, p)) => return Err(DecodeError { msg: m, pos: p }),
    };
    let end = s.skip_ws(end);
    if end != s.chars.len() {
        return Err(DecodeError { msg: "Extra data", pos: end });
    }
    Ok(Scanned {
        text: s.out,
        nonfinite: s.nonfinite,
        lone_surrogate: s.lone_surrogate,
        duplicate_key: s.duplicate_key,
    })
}

fn strip_bom(raw: &[u8]) -> &[u8] {
    raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw)
}

fn parse_strict(text: &str) -> Value {
    // The scanner already accepted the text; serde accepts the strict copy.
    serde_json::from_str(text).unwrap_or(Value::Null)
}

/// A node body decoded as the legacy proxy decoded it.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeValue {
    /// `json.loads(body)`, or the body as text (`decode("utf-8", "replace")`).
    pub value: Value,
    pub is_json: bool,
    /// The JSON held a lone surrogate: any Python output of it fails (500).
    pub unencodable: bool,
}

/// `json.loads(payload)` falling back to `payload.decode("utf-8", "replace")`.
pub fn loads_node(raw: &[u8]) -> NodeValue {
    let text_value = || NodeValue {
        value: Value::String(String::from_utf8_lossy(raw).into_owned()),
        is_json: false,
        unencodable: false,
    };
    let Ok(text) = std::str::from_utf8(strip_bom(raw)) else {
        return text_value();
    };
    match scan(text, true) {
        Ok(s) => NodeValue {
            value: parse_strict(&s.text),
            is_json: true,
            unencodable: s.lone_surrogate,
        },
        Err(_) => text_value(),
    }
}

/// Why a client body is not JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientJsonError {
    /// Not UTF-8 (Python `UnicodeDecodeError`).
    Utf8,
    /// `json.JSONDecodeError`; `NaN`, `Infinity` and lone surrogates are
    /// reported as "Expecting value" / "Invalid \uXXXX escape" there.
    Syntax(DecodeError),
    /// A repeated member name, where the legacy reader used
    /// `object_pairs_hook=reject_duplicate_keys`.
    Duplicate,
}

/// `json.loads(body)` for a client body, under the JSON-fidelity rule.
pub fn loads_client(raw: &[u8]) -> Result<Value, ClientJsonError> {
    loads_client_with(raw, false)
}

/// [`loads_client`] that also refuses repeated member names.
pub fn loads_client_unique(raw: &[u8]) -> Result<Value, ClientJsonError> {
    loads_client_with(raw, true)
}

fn loads_client_with(raw: &[u8], unique: bool) -> Result<Value, ClientJsonError> {
    let text = std::str::from_utf8(strip_bom(raw)).map_err(|_| ClientJsonError::Utf8)?;
    let s = scan(text, false).map_err(ClientJsonError::Syntax)?;
    if unique && s.duplicate_key {
        return Err(ClientJsonError::Duplicate);
    }
    if s.lone_surrogate {
        let pos = text.find("\\u").map(|b| text[..b].chars().count() + 1).unwrap_or(0);
        return Err(ClientJsonError::Syntax(DecodeError {
            msg: "Invalid \\uXXXX escape",
            pos,
        }));
    }
    Ok(parse_strict(&s.text))
}

// ------------------------------------------------------------------ numbers

/// Whether a JSON number's text is a Python `int` (no fraction, no exponent).
pub fn is_int(n: &Number) -> bool {
    !n.to_string().contains(['.', 'e', 'E'])
}

/// An integer's text as Python prints it (`-0` is `0`).
fn int_text(n: &Number) -> String {
    let t = n.to_string();
    if t == "-0" {
        "0".into()
    } else {
        t
    }
}

fn float_of(n: &Number) -> f64 {
    n.to_string().parse::<f64>().unwrap_or(f64::NAN)
}

/// `float.__repr__` (`repr` style "short").
pub fn py_float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let sci = format!("{:e}", x.abs());
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let sign = if x.is_sign_negative() { "-" } else { "" };
    if (-4..16).contains(&exp) {
        let n = digits.len() as i32;
        let body = if exp >= 0 {
            let int_len = exp + 1;
            if n <= int_len {
                format!("{digits}{}.0", "0".repeat((int_len - n) as usize))
            } else {
                format!("{}.{}", &digits[..int_len as usize], &digits[int_len as usize..])
            }
        } else {
            format!("0.{}{digits}", "0".repeat((-exp - 1) as usize))
        };
        format!("{sign}{body}")
    } else {
        let m = if digits.len() == 1 {
            digits.clone()
        } else {
            format!("{}.{}", &digits[..1], &digits[1..])
        };
        let es = if exp < 0 { "-" } else { "+" };
        format!("{sign}{m}e{es}{:02}", exp.abs())
    }
}

/// Python truthiness of a decoded JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => {
            if is_int(n) {
                !n.to_string().trim_start_matches('-').trim_start_matches('0').is_empty()
            } else {
                float_of(n) != 0.0
            }
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

// ------------------------------------------------------------------ output

/// A value Python cannot render (`ValueError` → 500).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unrenderable;

fn escape_into(out: &mut String, s: &str, ensure_ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if ensure_ascii && !(' '..='~').contains(&c) => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `json.dumps` options.
#[derive(Debug, Clone, Copy)]
pub struct PyStyle {
    pub ensure_ascii: bool,
    /// `separators=(",", ":")` (Starlette) instead of `(", ", ": ")`.
    pub compact: bool,
}

/// Starlette `JSONResponse`: `ensure_ascii=False`, compact, `allow_nan=False`.
pub const STARLETTE: PyStyle = PyStyle {
    ensure_ascii: false,
    compact: true,
};

/// `json.dumps(obj)` defaults, as used for request bodies sent to nodes.
pub const DUMPS: PyStyle = PyStyle {
    ensure_ascii: true,
    compact: false,
};

/// `json.dumps(value)` with `allow_nan=False`.
pub fn render_py(v: &Value, style: PyStyle) -> Result<String, Unrenderable> {
    let mut out = String::new();
    py_into(&mut out, v, style)?;
    Ok(out)
}

fn py_into(out: &mut String, v: &Value, style: PyStyle) -> Result<(), Unrenderable> {
    let (item, key) = if style.compact { (",", ":") } else { (", ", ": ") };
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) if is_int(n) => out.push_str(&int_text(n)),
        Value::Number(n) => {
            let x = float_of(n);
            if !x.is_finite() {
                return Err(Unrenderable);
            }
            out.push_str(&py_float_repr(x));
        }
        Value::String(s) => escape_into(out, s, style.ensure_ascii),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(item);
                }
                py_into(out, x, style)?;
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push_str(item);
                }
                escape_into(out, k, style.ensure_ascii);
                out.push_str(key);
                py_into(out, x, style)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// pydantic-core's JSON for a FastAPI return value (`ser_json_inf_nan="null"`).
pub fn render_model(v: &Value) -> String {
    let mut out = String::new();
    model_into(&mut out, v);
    out
}

fn model_into(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) if is_int(n) => out.push_str(&int_text(n)),
        Value::Number(n) => {
            let x = float_of(n);
            if x.is_finite() {
                out.push_str(ryu::Buffer::new().format_finite(x));
            } else {
                out.push_str("null");
            }
        }
        Value::String(s) => escape_into(out, s, false),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                model_into(out, x);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                escape_into(out, k, false);
                out.push(':');
                model_into(out, x);
            }
            out.push('}');
        }
    }
}

/// An object from ordered pairs.
pub fn object<I: IntoIterator<Item = (&'static str, Value)>>(pairs: I) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(t: &str) -> (String, usize) {
        let e = scan(t, true).unwrap_err();
        (e.msg.to_string(), e.pos)
    }

    #[test]
    fn cpython_errors() {
        // Messages and positions from CPython 3.12 json.loads (exp3.py in the capture notes).
        assert_eq!(err("{"), ("Expecting property name enclosed in double quotes".into(), 1));
        assert_eq!(err(r#"{"a":1} x"#), ("Extra data".into(), 8));
        assert_eq!(err(r#"{"a":1,}"#), ("Expecting property name enclosed in double quotes".into(), 7));
        assert_eq!(err(r#"{"a" 1}"#), ("Expecting ':' delimiter".into(), 5));
        assert_eq!(err("[1 2]"), ("Expecting ',' delimiter".into(), 3));
        assert_eq!(err("{\"a\":\"\u{1}\"}"), ("Invalid control character at".into(), 6));
        assert_eq!(err(r#"{"a":"x"#), ("Unterminated string starting at".into(), 5));
        assert_eq!(err(r#"{"a":"\q"}"#), ("Invalid \\escape".into(), 6));
        assert_eq!(err("   "), ("Expecting value".into(), 3));
        assert_eq!(err("\n\n  {"), ("Expecting property name enclosed in double quotes".into(), 5));
        assert_eq!(err(r#"{"index":"#), ("Expecting value".into(), 9));
        assert_eq!(err("[1,]"), ("Expecting value".into(), 3));
        assert_eq!(err("01"), ("Extra data".into(), 1));
        assert_eq!(err(r#""\u12""#), ("Invalid \\uXXXX escape".into(), 2));
    }

    #[test]
    fn nonfinite_and_surrogates() {
        let v = loads_node(br#"{"a":NaN,"b":-Infinity,"c":1e400,"d":"\ud800"}"#);
        assert!(v.is_json && v.unencodable);
        assert_eq!(render_model(&v.value), r#"{"a":null,"b":null,"c":null,"d":"\u{fffd}"}"#.replace("\\u{fffd}", "\u{fffd}"));
        assert_eq!(render_py(&v.value, STARLETTE), Err(Unrenderable));
        assert!(matches!(loads_client(b"[NaN]"), Err(ClientJsonError::Syntax(DecodeError { msg: "Expecting value", pos: 1 }))));
        assert!(loads_client(br#"["\ud800"]"#).is_err());
        assert_eq!(loads_client(b"\xef\xbb\xbf{}").unwrap(), Value::Object(Map::new()));
    }

    #[test]
    fn number_and_order_fidelity() {
        let v = loads_node(br#"{"z":1,"a":2,"big":123456789012345678901234567890,"neg_zero":-0,"tiny":1E-7,"half":1.5,"huge":1e16,"a":3}"#);
        assert_eq!(
            render_model(&v.value),
            r#"{"z":1,"a":3,"big":123456789012345678901234567890,"neg_zero":0,"tiny":1e-7,"half":1.5,"huge":1e16}"#
        );
        assert_eq!(
            render_py(&v.value, STARLETTE).unwrap(),
            r#"{"z":1,"a":3,"big":123456789012345678901234567890,"neg_zero":0,"tiny":1e-07,"half":1.5,"huge":1e+16}"#
        );
        assert_eq!(
            render_py(&loads_client("{\"n\": 0.5, \"s\": \"\u{e9}\u{2603}\u{1f600}\u{7f}\"}".as_bytes()).unwrap(), DUMPS).unwrap(),
            r#"{"n": 0.5, "s": "\u00e9\u2603\ud83d\ude00\u007f"}"#
        );
    }

    #[test]
    fn float_repr_matches_python() {
        for (x, want) in [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (1.5e16, "1.5e+16"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (-0.0, "-0.0"),
            (0.0, "0.0"),
            (123456789.12345679, "123456789.12345679"),
            (1e100, "1e+100"),
            (2.5e-300, "2.5e-300"),
            (12345.678, "12345.678"),
        ] {
            assert_eq!(py_float_repr(x), want, "{x}");
        }
        assert_eq!(ryu::Buffer::new().format_finite(1e16), "1e16");
        assert_eq!(ryu::Buffer::new().format_finite(1e-7), "1e-7");
        assert_eq!(ryu::Buffer::new().format_finite(-0.0), "-0.0");
    }
}
