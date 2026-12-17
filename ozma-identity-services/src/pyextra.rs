// SPDX-License-Identifier: AGPL-3.0-only
//! identity-services: copied unchanged (below this note) from `ozma-mesh-connect/src/pyextra.rs`
//! (branch controller-migration/r-mesh-connect, commit 4929e3b60, sha256 of
//! that copy `715aa24b…`). Its own provenance follows.
//!
//! Copied from `ozma-observability/src/pyextra.rs` (branch
//! controller-migration/r-observability, commit aec270d8d), unchanged apart
//! from this comment and the mesh-connect additions at the end (marked).
//! Python semantics beyond the copied nodes-proxy modules: `json.dumps` with
//! its defaults (and `indent`), `round(x, 1)`, `format(x, ".1f")`,
//! `isinstance(v, (int, float))`, dict-key identity, the rich comparisons, and
//! [`unmagic`] (the B1.1 `StrictJson` number workaround).

use std::cmp::Ordering;

use serde_json::{Number, Value};

use crate::pyjson::{is_int, py_float_repr};

/// Literal that `arbitrary_precision` keeps and that parses to infinity
/// (the same sentinel `pyjson` uses for non-finite node values).
const INF: &str = "1e999999";

/// A Python `TypeError`/`ValueError`/`AttributeError` the legacy handler did
/// not catch: FastAPI answers 500.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PyError;

/// `float(n)` for a JSON number (`OverflowError` for an int beyond f64).
pub fn number_f64(n: &Number) -> Result<f64, PyError> {
    let x: f64 = n.to_string().parse().map_err(|_| PyError)?;
    if is_int(n) && !x.is_finite() {
        return Err(PyError);
    }
    Ok(x)
}

/// `isinstance(v, (int, float))` (bool is an int) and `float(v)`.
pub fn as_float(v: &Value) -> Option<Result<f64, PyError>> {
    match v {
        Value::Bool(b) => Some(Ok(if *b { 1.0 } else { 0.0 })),
        Value::Number(n) => Some(number_f64(n)),
        _ => None,
    }
}

/// A Python float as a JSON value; infinities stay representable (the
/// renderers print them as Python would: pydantic `null`, `json.dumps`
/// `Infinity`).
pub fn float_value(x: f64) -> Value {
    if x.is_finite() {
        Number::from_f64(x).map(Value::Number).unwrap_or(Value::Null)
    } else {
        let t = if x > 0.0 { INF.to_string() } else { format!("-{INF}") };
        serde_json::from_str(&t).unwrap_or(Value::Null)
    }
}

/// `round(x, 1)`: correctly rounded, like `format(x, ".1f")`.
pub fn round1(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.1}").parse().unwrap_or(x)
}

/// `format(v, ".1f")` for an int, float or bool; `None` is Python's error.
pub fn format_1f(v: &Value) -> Result<String, PyError> {
    let x = match as_float(v) {
        Some(Ok(x)) => x,
        Some(Err(_)) if matches!(v, Value::Number(_)) => {
            // An int too large for a float: Python formats the int through float() too.
            return Err(PyError);
        }
        _ => return Err(PyError),
    };
    Ok(if x.is_nan() {
        "nan".into()
    } else if x.is_infinite() {
        if x > 0.0 { "inf".into() } else { "-inf".into() }
    } else {
        format!("{x:.1}")
    })
}

/// Python rich comparison of two decoded JSON values (`<`, `<=`, `>=`):
/// numbers (bool included) compare numerically, strings by code point;
/// anything else raises `TypeError`.
pub fn py_cmp(a: &Value, b: &Value) -> Result<Ordering, PyError> {
    match (as_float(a), as_float(b)) {
        (Some(x), Some(y)) => {
            let (x, y) = (x.unwrap_or(f64::INFINITY), y.unwrap_or(f64::INFINITY));
            x.partial_cmp(&y).ok_or(PyError)
        }
        _ => match (a, b) {
            (Value::String(x), Value::String(y)) => Ok(x.chars().cmp(y.chars())),
            _ => Err(PyError),
        },
    }
}

/// Identity of a value used as a Python dict key: `1`, `1.0` and `True` are
/// one key; lists and objects are unhashable (`None`).
#[derive(Debug, Clone, PartialEq)]
pub enum PyKey {
    Null,
    Num(f64),
    Str(String),
}

pub fn py_key(v: &Value) -> Option<PyKey> {
    match v {
        Value::Null => Some(PyKey::Null),
        Value::Bool(_) | Value::Number(_) => as_float(v).map(|x| PyKey::Num(x.unwrap_or(f64::INFINITY))),
        Value::String(s) => Some(PyKey::Str(s.clone())),
        _ => None,
    }
}

/// `str(v)` for a key used in an f-string (`f"{pack.id}.json"`).
pub fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) if is_int(n) => n.to_string(),
        Value::Number(n) => number_f64(n).map(py_float_repr).unwrap_or_default(),
        other => dumps(other, None),
    }
}

fn escape_ascii(out: &mut String, s: &str) {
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
            c if (' '..='~').contains(&c) => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
}

/// `json.dumps(v)` with its defaults (`ensure_ascii=True`, `allow_nan=True`)
/// and optionally `indent=n` (item separator `","` then a newline).
pub fn dumps(v: &Value, indent: Option<usize>) -> String {
    let mut out = String::new();
    dumps_into(&mut out, v, indent, 0);
    out
}

fn newline(out: &mut String, indent: Option<usize>, level: usize) {
    if let Some(n) = indent {
        out.push('\n');
        out.push_str(&" ".repeat(n * level));
    }
}

fn dumps_into(out: &mut String, v: &Value, indent: Option<usize>, level: usize) {
    let item = if indent.is_some() { "," } else { ", " };
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) if is_int(n) => {
            let t = n.to_string();
            out.push_str(if t == "-0" { "0" } else { &t });
        }
        Value::Number(n) => {
            let x: f64 = n.to_string().parse().unwrap_or(f64::NAN);
            out.push_str(&if x.is_nan() {
                "NaN".to_string()
            } else if x.is_infinite() {
                if x > 0.0 { "Infinity".into() } else { "-Infinity".into() }
            } else {
                py_float_repr(x)
            });
        }
        Value::String(s) => escape_ascii(out, s),
        Value::Array(a) if a.is_empty() => out.push_str("[]"),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(item);
                }
                newline(out, indent, level + 1);
                dumps_into(out, x, indent, level + 1);
            }
            newline(out, indent, level);
            out.push(']');
        }
        Value::Object(o) if o.is_empty() => out.push_str("{}"),
        Value::Object(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push_str(item);
                }
                newline(out, indent, level + 1);
                escape_ascii(out, k);
                out.push_str(": ");
                dumps_into(out, x, indent, level + 1);
            }
            newline(out, indent, level);
            out.push('}');
        }
    }
}

/// The member name serde_json's `arbitrary_precision` uses for a number
/// while it travels through a generic visitor.
pub const NUMBER_TOKEN: &str = "$serde_json::private::Number";

/// Restore numbers that reached us as `{"$serde_json::private::Number": "1.5"}`.
///
/// The broker's frame parser (`ozma_broker_contracts::StrictJson`) has its own
/// visitor; once `arbitrary_precision` is on in this binary, serde_json hands
/// it every float and every integer beyond 64 bits as that one-member map,
/// which the visitor keeps as an object. Every value this capability
/// receives over capability IPC (rpc arguments, core results) goes through
/// here. A client object whose only member has that exact name would be
/// taken for a number.
pub fn unmagic(v: Value) -> Value {
    match v {
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(Value::String(text)) = o.get(NUMBER_TOKEN) {
                    if let Ok(Value::Number(n)) = serde_json::from_str::<Value>(text) {
                        return Value::Number(n);
                    }
                }
            }
            Value::Object(o.into_iter().map(|(k, v)| (k, unmagic(v))).collect())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(unmagic).collect()),
        other => other,
    }
}

/// `s[:n]` on a Python str (code points).
pub fn py_prefix(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// Python `str.upper()` (full case mapping, as Rust's).
pub fn py_upper(s: &str) -> String {
    s.to_uppercase()
}

/// Python `str.isprintable()` for one character, approximated without the
/// Unicode database: control (Cc), format (Cf, the assigned code points),
/// surrogate, private-use and separator characters other than the ASCII
/// space are not printable. Unassigned code points (Cn) count as printable
/// here; Python treats them as not printable.
pub fn py_isprintable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    if c.is_control() || c.is_whitespace() {
        return false;
    }
    let u = c as u32;
    let format = matches!(u,
        0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891 | 0x8E2 | 0x180E
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF
        | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
        | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F);
    let private = matches!(u, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD);
    !(format || private)
}

/// Python `str.isalnum() or c == "_"` (the `\w` class of `re`), approximated
/// with Rust's Unicode alphanumerics.
pub fn py_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

// ------------------------------------------------------------------ mesh-connect additions

/// `json.dumps(v, separators=(",", ":"))` (ensure_ascii, allow_nan).
pub fn dumps_compact(v: &Value) -> String {
    let mut out = String::new();
    compact_into(&mut out, v);
    out
}

fn compact_into(out: &mut String, v: &Value) {
    match v {
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                compact_into(out, x);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                escape_ascii(out, k);
                out.push(':');
                compact_into(out, x);
            }
            out.push('}');
        }
        other => out.push_str(&dumps(other, None)),
    }
}

/// `sort_keys=True`: the value with every object's members in code point order.
pub fn sort_keys(v: &Value) -> Value {
    match v {
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort_by(|a, b| a.chars().cmp(b.chars()));
            Value::Object(keys.into_iter().map(|k| (k.clone(), sort_keys(&o[k]))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(sort_keys).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dumps_matches_python() {
        // json.dumps outputs from CPython 3.12.
        let v = json!({"title": "Smoke \u{2603}", "n": [1, 2.5, {"z": null}], "e": {}, "l": []});
        assert_eq!(
            dumps(&v, None),
            r#"{"title": "Smoke \u2603", "n": [1, 2.5, {"z": null}], "e": {}, "l": []}"#
        );
        assert_eq!(
            dumps(&v, Some(2)),
            "{\n  \"title\": \"Smoke \\u2603\",\n  \"n\": [\n    1,\n    2.5,\n    {\n      \"z\": null\n    }\n  ],\n  \"e\": {},\n  \"l\": []\n}"
        );
        assert_eq!(dumps(&float_value(f64::INFINITY), None), "Infinity");
        assert_eq!(dumps(&json!("\u{1f600}"), None), r#""\ud83d\ude00""#);
    }

    #[test]
    fn rounding_and_format() {
        assert_eq!(round1(0.25), 0.2);
        assert_eq!(round1(2.675), 2.7);
        assert_eq!(format_1f(&json!(5)).unwrap(), "5.0");
        assert_eq!(format_1f(&json!(true)).unwrap(), "1.0");
        assert_eq!(format_1f(&json!(-0.04)).unwrap(), "-0.0");
        assert_eq!(format_1f(&json!(99999999999999999999u128)).unwrap(), "100000000000000000000.0");
        assert!(format_1f(&json!("x")).is_err());
        assert_eq!(format_1f(&float_value(f64::INFINITY)).unwrap(), "inf");
    }

    #[test]
    fn broker_parser_numbers_are_restored() {
        // The hazard itself: the broker's strict frame parser, built with
        // arbitrary_precision, keeps floats and big integers as magic maps.
        // (mesh-connect: the parser may already be fixed by B1.1, in which
        // case `a` is a number and unmagic is a no-op; either way the
        // restored document must equal the input.)
        let v = ozma_capability::wire::strict_parse(br#"{"a":1.5,"b":2,"c":123456789012345678901234567890,"d":[0.25]}"#).unwrap();
        assert!(v["a"].is_object() || v["a"].is_number());
        assert!(v["b"].is_u64());
        let v = unmagic(v);
        assert_eq!(v.to_string(), r#"{"a":1.5,"b":2,"c":123456789012345678901234567890,"d":[0.25]}"#);
        assert_eq!(unmagic(json!({NUMBER_TOKEN: "x"})), json!({NUMBER_TOKEN: "x"}));
    }

    #[test]
    fn comparisons_and_keys() {
        assert_eq!(py_cmp(&json!(1), &json!(1.5)), Ok(Ordering::Less));
        assert_eq!(py_cmp(&json!(true), &json!(1)), Ok(Ordering::Equal));
        assert_eq!(py_cmp(&json!("a"), &json!("b")), Ok(Ordering::Less));
        assert!(py_cmp(&json!("a"), &json!(1)).is_err());
        assert!(py_cmp(&Value::Null, &json!(1)).is_err());
        assert_eq!(py_key(&json!(1)), py_key(&json!(true)));
        assert!(py_key(&json!([1])).is_none());
        assert_eq!(py_str(&json!(5)), "5");
    }
}
