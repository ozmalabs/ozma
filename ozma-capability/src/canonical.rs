// SPDX-License-Identifier: AGPL-3.0-only
//! RFC 8785 canonical JSON and the request digest used by receipts.
//!
//! Manifests hold only integers, so signing uses the crypto suite's
//! canonicalizer (which refuses non-integers). Wire payloads may carry
//! floating-point numbers (`{"level": 0.4}`), so the receipt digest needs the
//! full RFC 8785 number form, which is implemented here.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// RFC 8785 canonical bytes of any JSON value. Object members are sorted by
/// UTF-16 code units; numbers use the ECMAScript `Number.prototype.toString`
/// form.
pub fn canonical(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write(value, &mut out);
    out
}

fn write(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Value::Number(n) => {
            const SAFE: i128 = (1 << 53) - 1;
            let int = n.as_i64().map(i128::from).or_else(|| n.as_u64().map(i128::from));
            if let Some(i) = int.filter(|i| i.abs() <= SAFE) {
                out.extend_from_slice(i.to_string().as_bytes());
            } else if let Some(i) = int {
                // Beyond 2^53 - 1: the IEEE 754 double it parses to.
                out.extend_from_slice(es_number(i as f64).as_bytes());
            } else {
                out.extend_from_slice(es_number(n.as_f64().unwrap_or(0.0)).as_bytes());
            }
        }
        Value::String(s) => write_string(s, out),
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write(item, out);
            }
            out.push(b']');
        }
        Value::Object(map) => write_object(map, out),
    }
}

fn write_object(map: &Map<String, Value>, out: &mut Vec<u8>) {
    let mut members: Vec<(&String, &Value)> = map.iter().collect();
    members.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    out.push(b'{');
    for (i, (key, item)) in members.into_iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        write_string(key, out);
        out.push(b':');
        write(item, out);
    }
    out.push(b'}');
}

fn write_string(value: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    for ch in value.chars() {
        match ch {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\u{8}' => out.extend_from_slice(b"\\b"),
            '\u{c}' => out.extend_from_slice(b"\\f"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            c if (c as u32) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes())
            }
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

/// ECMAScript number formatting of a finite f64 (RFC 8785 section 3.2.2.3).
pub fn es_number(value: f64) -> String {
    if value == 0.0 || !value.is_finite() {
        // Non-finite numbers never reach here: strict JSON rejects them.
        return "0".into();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    // `{:e}` prints the shortest round-trip digits, e.g. `1.5e300`, `4e-1`.
    let sci = format!("{:e}", value.abs());
    let (mantissa, exponent) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let k = digits.len() as i32;
    let n = exponent + 1;
    let text = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let tail = if k > 1 {
            format!(".{}", &digits[1..])
        } else {
            String::new()
        };
        format!(
            "{}{tail}e{}{}",
            &digits[..1],
            if e > 0 { "+" } else { "-" },
            e.abs()
        )
    };
    format!("{sign}{text}")
}

/// Identity of a request for retry: SHA-256 of the canonical JSON of
/// `{operation, payload}` with `timeout_ms` removed from the payload. Key
/// order and a shorter remaining timeout do not change it.
pub fn request_digest(operation: &str, payload: &Value) -> [u8; 32] {
    let mut payload = payload.clone();
    if let Value::Object(map) = &mut payload {
        map.remove("timeout_ms");
    }
    let mut doc = Map::new();
    doc.insert("operation".into(), Value::String(operation.into()));
    doc.insert("payload".into(), payload);
    Sha256::digest(canonical(&Value::Object(doc))).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rfc8785_numbers() {
        for (v, t) in [
            (1e21, "1e+21"),
            (1e20, "100000000000000000000"),
            (1e-7, "1e-7"),
            (0.000001, "0.000001"),
            (-0.5, "-0.5"),
            (0.0, "0"),
            (1.5e300, "1.5e+300"),
            (0.4, "0.4"),
            (123.456, "123.456"),
        ] {
            assert_eq!(es_number(v), t, "{v}");
        }
        assert_eq!(
            String::from_utf8(canonical(&json!({"b": 1, "a": [true, null, "é"]}))).unwrap(),
            r#"{"a":[true,null,"é"],"b":1}"#
        );
    }

    #[test]
    fn digest_ignores_timeout_and_key_order() {
        let a = json!({"method": "m", "timeout_ms": 10, "args": {"x": 1, "y": 2}});
        let b = json!({"args": {"y": 2, "x": 1}, "timeout_ms": 99, "method": "m"});
        assert_eq!(request_digest("rpc", &a), request_digest("rpc", &b));
        assert_ne!(request_digest("rpc", &a), request_digest("event", &a));
    }
}
