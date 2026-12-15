// SPDX-License-Identifier: AGPL-3.0-only
//! Canonical JSON and the request digest used by receipts.
//!
//! * [`canonical`]: RFC 8785. Manifest signing uses the crypto suite's
//!   canonicalizer (manifests hold only integers); this one writes any
//!   number the RFC 8785 way and is digest v1's form.
//! * [`canonical_exact`]: RFC 8785 except numbers keep their exact value and
//!   token class (receipt digest v2, from contract revision 5, applied at
//!   every ABI because v1 let two requests that differ only in an integer
//!   beyond 2^53 - 1 share a receipt).
//!
//! Values are serde_json values built with `preserve_order` and
//! `arbitrary_precision`, so a number keeps the token it arrived as and
//! member order is the sender's; both canonical forms sort members by
//! UTF-16 code units themselves and never replace the value.

use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};

/// RFC 8785 canonical bytes of any JSON value. Object members are sorted by
/// UTF-16 code units; numbers use the ECMAScript `Number.prototype.toString`
/// form.
pub fn canonical(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write(value, &mut out);
    out
}

/// Exact canonical JSON (receipt digest v2): RFC 8785, except that an
/// integer token (no fraction, no exponent) is written as its decimal
/// digits (`-0` as `0`) and any other number token in normalised
/// scientific form (`1.0` → `1e0`, `123.4500` → `1.2345e2`, zero `0e0`).
pub fn canonical_exact(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write_with(value, &mut out, Numbers::Exact);
    out
}

#[derive(Clone, Copy)]
enum Numbers {
    Rfc8785,
    Exact,
}

/// The exact canonical text of one number token.
pub fn exact_number(token: &str) -> String {
    let (negative, body) = match token.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, token.strip_prefix('+').unwrap_or(token)),
    };
    let sign = if negative { "-" } else { "" };
    if !body.contains(['.', 'e', 'E']) {
        let digits = body.trim_start_matches('0');
        return if digits.is_empty() { "0".into() } else { format!("{sign}{digits}") };
    }
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], body[i + 1..].parse::<i64>().unwrap_or(0)),
        None => (body, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut digits: Vec<u8> = int.bytes().chain(frac.bytes()).collect();
    let mut exp = exponent - frac.len() as i64;
    let lead = digits.iter().take_while(|d| **d == b'0').count();
    digits.drain(..lead);
    if digits.is_empty() {
        return "0e0".into();
    }
    while digits.last() == Some(&b'0') {
        digits.pop();
        exp += 1;
    }
    let e = exp + digits.len() as i64 - 1;
    let head = digits[0] as char;
    let rest = std::str::from_utf8(&digits[1..]).unwrap_or("");
    if rest.is_empty() {
        format!("{sign}{head}e{e}")
    } else {
        format!("{sign}{head}.{rest}e{e}")
    }
}

/// A number's value in one normalised form, whatever its token class
/// (`1`, `1.0` and `10e-1` are all `1e0`): two numbers are equal by value
/// exactly when their forms are equal.
pub fn number_value_form(n: &serde_json::Number) -> String {
    let t = n.to_string();
    if t.contains(['.', 'e', 'E']) {
        exact_number(&t)
    } else {
        exact_number(&format!("{t}.0"))
    }
}

/// Whether a number has a zero fractional part (JSON Schema `integer`:
/// `1.0` is one).
pub fn number_is_integral(n: &serde_json::Number) -> bool {
    let form = number_value_form(n);
    let Some((mantissa, exp)) = form.split_once('e') else { return true };
    let frac = mantissa.split_once('.').map_or(0, |(_, f)| f.len() as i64);
    exp.parse::<i64>().is_ok_and(|e| e >= frac)
}

/// Whether RFC 8785 writes every number in `value` exactly as received:
/// only integer tokens within ±(2^53 - 1). A receipt recorded under digest
/// v1 replays only a retry for which this holds.
pub fn exact_in_v1(value: &Value) -> bool {
    match value {
        Value::Object(m) => m.values().all(exact_in_v1),
        Value::Array(a) => a.iter().all(exact_in_v1),
        Value::Number(n) => {
            const SAFE: u64 = (1 << 53) - 1;
            let t = n.to_string();
            !t.contains(['.', 'e', 'E'])
                && (n.as_u64().is_some_and(|u| u <= SAFE) || n.as_i64().is_some_and(|i| i.unsigned_abs() <= SAFE))
        }
        _ => true,
    }
}

/// The longest JSON number token on the wire (contract revision 5, at
/// every ABI): a longer token makes the frame invalid.
pub const MAX_NUMBER_CHARS: usize = 1024;

/// Whether every number token in `value` is at most [`MAX_NUMBER_CHARS`].
pub fn numbers_within_limit(value: &Value) -> bool {
    match value {
        Value::Object(m) => m.values().all(numbers_within_limit),
        Value::Array(a) => a.iter().all(numbers_within_limit),
        Value::Number(n) => n.to_string().len() <= MAX_NUMBER_CHARS,
        _ => true,
    }
}

fn write(value: &Value, out: &mut Vec<u8>) {
    write_with(value, out, Numbers::Rfc8785)
}

fn write_with(value: &Value, out: &mut Vec<u8>, numbers: Numbers) {
    match value {
        Value::Number(n) if matches!(numbers, Numbers::Exact) => {
            out.extend_from_slice(exact_number(&n.to_string()).as_bytes());
        }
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
                write_with(item, out, numbers);
            }
            out.push(b']');
        }
        Value::Object(map) => write_object(map, out, numbers),
    }
}

fn write_object(map: &Map<String, Value>, out: &mut Vec<u8>, numbers: Numbers) {
    let mut members: Vec<(&String, &Value)> = map.iter().collect();
    members.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    out.push(b'{');
    for (i, (key, item)) in members.into_iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        write_string(key, out);
        out.push(b':');
        write_with(item, out, numbers);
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

/// Receipt digest versions. New receipts are v2; v1 (draft 1 to revision
/// 4, RFC 8785) is kept only to compare receipts recorded before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DigestVersion {
    V1,
    V2,
}

/// A request's identity for retry under both digest versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Digest {
    /// SHA-256 of the exact canonical JSON (v2).
    pub v2: [u8; 32],
    /// SHA-256 of the RFC 8785 canonical JSON (v1).
    pub v1: [u8; 32],
    /// Whether v1 wrote every number of the request exactly.
    pub v1_exact: bool,
}

impl Digest {
    pub fn get(&self, version: DigestVersion) -> [u8; 32] {
        match version {
            DigestVersion::V1 => self.v1,
            DigestVersion::V2 => self.v2,
        }
    }
}

/// Identity of a request for retry: SHA-256 of the canonical JSON of
/// `{operation, payload}` with `timeout_ms` removed from the payload, under
/// both digest versions. Key order and a shorter remaining timeout do not
/// change it.
pub fn request_digest(operation: &str, payload: &Value) -> Digest {
    let mut payload = payload.clone();
    if let Value::Object(map) = &mut payload {
        map.remove("timeout_ms");
    }
    let v1_exact = exact_in_v1(&payload);
    let mut doc = Map::new();
    doc.insert("operation".into(), Value::String(operation.into()));
    doc.insert("payload".into(), payload);
    let doc = Value::Object(doc);
    Digest {
        v2: Sha256::digest(canonical_exact(&doc)).into(),
        v1: Sha256::digest(canonical(&doc)).into(),
        v1_exact,
    }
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

    #[test]
    fn exact_numbers() {
        for (t, want) in [
            ("0", "0"),
            ("-0", "0"),
            ("9007199254740993", "9007199254740993"),
            ("1.0", "1e0"),
            ("10e-1", "1e0"),
            ("123.4500", "1.2345e2"),
            ("0.0", "0e0"),
            ("-0.5", "-5e-1"),
            ("1E+21", "1e21"),
            ("0.10000000000000001", "1.0000000000000001e-1"),
        ] {
            assert_eq!(exact_number(t), want, "{t}");
        }
        let a: Value = serde_json::from_str(r#"{"q":9007199254740993}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"q":9007199254740992}"#).unwrap();
        let (da, db) = (request_digest("rpc", &a), request_digest("rpc", &b));
        assert_eq!(da.v1, db.v1);
        assert_ne!(da.v2, db.v2);
        assert!(!da.v1_exact && !db.v1_exact);
        assert!(request_digest("rpc", &serde_json::json!({"q": 9007199254740991u64})).v1_exact);
        // Member order is preserved in the value and sorted only here.
        let o: Value = serde_json::from_str(r#"{"z":1,"a":{"y":2,"b":3}}"#).unwrap();
        assert_eq!(serde_json::to_string(&o).unwrap(), r#"{"z":1,"a":{"y":2,"b":3}}"#);
        assert_eq!(canonical_exact(&o), br#"{"a":{"b":3,"y":2},"z":1}"#);
    }
}
