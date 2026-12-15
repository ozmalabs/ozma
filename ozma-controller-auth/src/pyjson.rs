// SPDX-License-Identifier: AGPL-3.0-only
//! JSON text exactly as CPython's `json.dumps` writes it.
//!
//! The Python controller hashes and stores JSON produced by `json.dumps`, so
//! byte compatibility matters in three places:
//!
//! * audit v2 preimages: `sort_keys=True, separators=(",", ":"),
//!   ensure_ascii=False, allow_nan=False` ([`canonical`]);
//! * audit v1 preimages: `json.dumps(data, sort_keys=True)` with the default
//!   `", "`/`": "` separators and `ensure_ascii=True` ([`legacy_v1`]);
//! * `users.json`: `json.dumps(data, indent=2)` in insertion order
//!   ([`indent2`]), and JWT segments: `separators=(",", ":")` in insertion
//!   order ([`compact`]).
//!
//! Floats use Python's `repr` (shortest round trip; exponent form when the
//! decimal exponent is below -4 or at least 16, `e+XX`/`e-XX` with at least
//! two digits; `.0` on integral values). Non-finite floats are refused, as
//! with `allow_nan=False`. Integers outside `i64`/`u64` cannot be read back
//! exactly (serde_json without `arbitrary_precision`), so a Python record
//! holding one does not reproduce; none of the controller's records do.

use serde_json::Value;

/// A JSON value with object members in a chosen order.
#[derive(Debug, Clone, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Int(i128),
    Float(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    /// From a serde_json value; object members sorted by key (code point
    /// order, as Python's `sort_keys`) when `sort` is set, else in the map's
    /// iteration order.
    pub fn from_value(v: &Value, sort: bool) -> J {
        match v {
            Value::Null => J::Null,
            Value::Bool(b) => J::Bool(*b),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    J::Int(i as i128)
                } else if let Some(u) = n.as_u64() {
                    J::Int(u as i128)
                } else {
                    J::Float(n.as_f64().unwrap_or(f64::NAN))
                }
            }
            Value::String(s) => J::Str(s.clone()),
            Value::Array(a) => J::Arr(a.iter().map(|x| J::from_value(x, sort)).collect()),
            Value::Object(m) => {
                let mut members: Vec<(String, J)> = m.iter().map(|(k, x)| (k.clone(), J::from_value(x, sort))).collect();
                if sort {
                    // Rust string order is UTF-8 byte order, which equals code point order.
                    members.sort_by(|a, b| a.0.cmp(&b.0));
                }
                J::Obj(members)
            }
        }
    }

    /// An object from ordered members.
    pub fn obj<I: IntoIterator<Item = (&'static str, J)>>(members: I) -> J {
        J::Obj(members.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    pub fn str(s: impl Into<String>) -> J {
        J::Str(s.into())
    }
}

/// Error for values `json.dumps(..., allow_nan=False)` refuses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("out of range float values are not JSON compliant")]
pub struct NonFinite;

#[derive(Clone, Copy)]
struct Style {
    item_sep: &'static str,
    key_sep: &'static str,
    indent: Option<usize>,
    ensure_ascii: bool,
}

/// `json.dumps(v, sort_keys=True, separators=(",", ":"), ensure_ascii=False, allow_nan=False)`.
pub fn canonical(v: &Value) -> Result<String, NonFinite> {
    let style = Style {
        item_sep: ",",
        key_sep: ":",
        indent: None,
        ensure_ascii: false,
    };
    write(&J::from_value(v, true), style)
}

/// `json.dumps(v, sort_keys=True)` (default separators, `ensure_ascii=True`).
/// Python allows NaN here; the audit log never wrote one.
pub fn legacy_v1(v: &Value) -> Result<String, NonFinite> {
    let style = Style {
        item_sep: ", ",
        key_sep: ": ",
        indent: None,
        ensure_ascii: true,
    };
    write(&J::from_value(v, true), style)
}

/// `json.dumps(v, separators=(",", ":"))` in the given member order.
pub fn compact(v: &J) -> Result<String, NonFinite> {
    let style = Style {
        item_sep: ",",
        key_sep: ":",
        indent: None,
        ensure_ascii: true,
    };
    write(v, style)
}

/// FastAPI's `JSONResponse` body: `json.dumps(v, ensure_ascii=False,
/// allow_nan=False, separators=(",", ":"))` in the given member order.
pub fn fastapi(v: &J) -> Result<String, NonFinite> {
    let style = Style {
        item_sep: ",",
        key_sep: ":",
        indent: None,
        ensure_ascii: false,
    };
    write(v, style)
}

/// `json.dumps(v, indent=2)` in the given member order.
pub fn indent2(v: &J) -> Result<String, NonFinite> {
    let style = Style {
        item_sep: ",",
        key_sep: ": ",
        indent: Some(2),
        ensure_ascii: true,
    };
    write(v, style)
}

fn write(v: &J, style: Style) -> Result<String, NonFinite> {
    let mut out = String::new();
    write_value(&mut out, v, style, 0)?;
    Ok(out)
}

fn newline(out: &mut String, style: Style, level: usize) {
    if let Some(n) = style.indent {
        out.push('\n');
        for _ in 0..n * level {
            out.push(' ');
        }
    }
}

fn write_value(out: &mut String, v: &J, style: Style, level: usize) -> Result<(), NonFinite> {
    match v {
        J::Null => out.push_str("null"),
        J::Bool(true) => out.push_str("true"),
        J::Bool(false) => out.push_str("false"),
        J::Int(i) => out.push_str(&i.to_string()),
        J::Float(f) => out.push_str(&float_repr(*f).ok_or(NonFinite)?),
        J::Str(s) => write_str(out, s, style.ensure_ascii),
        J::Arr(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return Ok(());
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(style.item_sep);
                }
                newline(out, style, level + 1);
                write_value(out, item, style, level + 1)?;
            }
            newline(out, style, level);
            out.push(']');
        }
        J::Obj(members) => {
            if members.is_empty() {
                out.push_str("{}");
                return Ok(());
            }
            out.push('{');
            for (i, (k, item)) in members.iter().enumerate() {
                if i > 0 {
                    out.push_str(style.item_sep);
                }
                newline(out, style, level + 1);
                write_str(out, k, style.ensure_ascii);
                out.push_str(style.key_sep);
                write_value(out, item, style, level + 1)?;
            }
            newline(out, style, level);
            out.push('}');
        }
    }
    Ok(())
}

fn write_str(out: &mut String, s: &str, ensure_ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            // ensure_ascii escapes everything outside ' '..='~' (DEL included).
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

/// `repr(f)` for a finite float, or `None` for NaN and infinities.
pub fn float_repr(f: f64) -> Option<String> {
    if !f.is_finite() {
        return None;
    }
    if f == 0.0 {
        return Some(if f.is_sign_negative() { "-0.0" } else { "0.0" }.to_string());
    }
    // Ryu's shortest round-trip digits. Rust's own `{:e}` breaks exact ties
    // differently from CPython (…0039063 for repr's …0039062); Ryu agrees
    // with repr, as serde_json's float output does.
    let mut buf = ryu::Buffer::new();
    let text = buf.format_finite(f);
    let (negative, text) = match text.strip_prefix('-') {
        Some(t) => (true, t),
        None => (false, text),
    };
    let (mantissa, e) = match text.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i32>().ok()?),
        None => (text, 0),
    };
    let (int_part, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{int_part}{frac}");
    let lead = all.len() - all.trim_start_matches('0').len();
    let digits = all.trim_start_matches('0').trim_end_matches('0').to_string();
    let point = int_part.len() as i32 + e - lead as i32;
    let exp = point - 1;
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if (-4..16).contains(&exp) {
        let n = digits.len() as i32;
        if exp < 0 {
            out.push_str("0.");
            for _ in 0..(-exp - 1) {
                out.push('0');
            }
            out.push_str(&digits);
        } else if exp + 1 >= n {
            out.push_str(&digits);
            for _ in 0..(exp + 1 - n) {
                out.push('0');
            }
            out.push_str(".0");
        } else {
            let point = (exp + 1) as usize;
            out.push_str(&digits[..point]);
            out.push('.');
            out.push_str(&digits[point..]);
        }
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if exp < 0 { '-' } else { '+' });
        out.push_str(&format!("{:02}", exp.abs()));
    }
    Some(out)
}

/// `str(v)` for the scalar values the v1 audit preimage interpolates.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => i.to_string(),
            (_, Some(u)) => u.to_string(),
            _ => n.as_f64().and_then(float_repr).unwrap_or_else(|| "nan".into()),
        },
        // Containers never appear in the fields interpolated.
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn floats_match_python_repr() {
        let cases = [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (1765762457.1234567, "1765762457.1234567"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1.5e16, "1.5e+16"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1.25e-7, "1.25e-07"),
            (-2.5, "-2.5"),
            (123456789.0, "123456789.0"),
            (1e100, "1e+100"),
            (5e-324, "5e-324"),
            (-0.0, "-0.0"),
            // A tie CPython's repr resolves to the even digit.
            (f64::from_bits(0x41da_c827_6a80_4000), "1797299626.0039062"),
        ];
        for (f, want) in cases {
            assert_eq!(float_repr(f).unwrap(), want, "{f}");
        }
        assert!(float_repr(f64::NAN).is_none());
    }

    /// Parsing must be exact (serde_json `float_roundtrip`): the default
    /// parser reads this Python timestamp one ulp off, and the audit
    /// preimage then no longer matches.
    #[test]
    fn python_timestamps_round_trip_through_the_parser() {
        for text in ["1797299200.9856687", "1797299626.0039062", "1e-05", "1e+16"] {
            let v: Value = serde_json::from_str(text).unwrap();
            assert_eq!(canonical(&v).unwrap(), text);
        }
    }

    #[test]
    fn canonical_and_legacy_forms() {
        let v = json!({"b": [1, 2.5, "é\u{1}"], "a": {"z": null, "y": true}});
        assert_eq!(canonical(&v).unwrap(), "{\"a\":{\"y\":true,\"z\":null},\"b\":[1,2.5,\"é\\u0001\"]}");
        assert_eq!(
            legacy_v1(&v).unwrap(),
            "{\"a\": {\"y\": true, \"z\": null}, \"b\": [1, 2.5, \"\\u00e9\\u0001\"]}"
        );
        let emoji = json!("😀\u{7f}");
        assert_eq!(legacy_v1(&emoji).unwrap(), "\"\\ud83d\\ude00\\u007f\"");
        assert_eq!(canonical(&emoji).unwrap(), "\"😀\u{7f}\"");
    }

    #[test]
    fn indent_form() {
        let v = J::obj([("users", J::Arr(vec![J::obj([("id", J::str("x")), ("n", J::Float(1.0))])])), ("e", J::Arr(vec![]))]);
        assert_eq!(
            indent2(&v).unwrap(),
            "{\n  \"users\": [\n    {\n      \"id\": \"x\",\n      \"n\": 1.0\n    }\n  ],\n  \"e\": []\n}"
        );
    }
}
