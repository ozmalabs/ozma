// SPDX-License-Identifier: MIT
//! Signed-message framings. Every framing binds the domain, the algorithm and
//! the key ID into the signed bytes, so a signature cannot be replayed in a
//! different domain or relabelled as another algorithm or key.

use serde_json::Value;
use thiserror::Error;

use crate::id::AlgorithmId;

/// Prefix of the message each component of an `ozma-composite-v1` signature
/// signs.
pub const COMPOSITE_DOMAIN: &[u8] = b"ozma-composite-signature-v1";

/// v2 suite-byte framing used by component release/catalog and device-update
/// envelopes:
/// `domain || 0x00 || suite || u32be(len(key_id)) || key_id || payload`.
/// `domain` excludes the separator. Byte-compatible with the existing
/// `ozma-component` schema 2 envelopes.
pub fn suite_byte_message(domain: &[u8], suite: u8, key_id: &str, payload: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(domain.len() + 6 + key_id.len() + payload.len());
    message.extend_from_slice(domain);
    message.push(0);
    message.push(suite);
    push_len_prefixed(&mut message, key_id.as_bytes());
    message.extend_from_slice(payload);
    message
}

/// Algorithm-ID framing for new formats (for example controller capability
/// manifests):
/// `domain || 0x00 || u32be(len(id)) || id || u32be(len(key_id)) || key_id || payload`.
/// The payload is normally RFC 8785 canonical JSON.
pub fn algorithm_id_message(
    domain: &[u8],
    algorithm: &AlgorithmId,
    key_id: &str,
    payload: &[u8],
) -> Vec<u8> {
    let mut message = Vec::with_capacity(
        domain.len() + 9 + algorithm.as_str().len() + key_id.len() + payload.len(),
    );
    message.extend_from_slice(domain);
    message.push(0);
    push_len_prefixed(&mut message, algorithm.as_str().as_bytes());
    push_len_prefixed(&mut message, key_id.as_bytes());
    message.extend_from_slice(payload);
    message
}

/// The message each component of a composite signature signs:
/// `"ozma-composite-signature-v1" || 0x00 || u32be(len(id)) || id || message`.
/// Binding the composite ID stops a component signature from being lifted
/// out and presented as a stand-alone signature.
pub fn composite_component_message(composite: &AlgorithmId, message: &[u8]) -> Vec<u8> {
    let mut out =
        Vec::with_capacity(COMPOSITE_DOMAIN.len() + 5 + composite.as_str().len() + message.len());
    out.extend_from_slice(COMPOSITE_DOMAIN);
    out.push(0);
    push_len_prefixed(&mut out, composite.as_str().as_bytes());
    out.extend_from_slice(message);
    out
}

pub(crate) fn push_len_prefixed(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).expect("length-prefixed field exceeds u32");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CanonicalJsonError {
    #[error("non-integer numbers are not supported by this canonicalizer")]
    NonInteger,
    #[error("integer {0} is outside the exactly representable range +/-(2^53 - 1)")]
    IntegerOutOfRange(String),
}

const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

/// RFC 8785 (JCS) canonical JSON for documents holding only null, booleans,
/// integers within +/-(2^53 - 1), strings, arrays and objects. Object members
/// are sorted by their UTF-16 code units. Non-integer numbers are refused
/// rather than risk a formatting mismatch with ECMAScript.
pub fn canonical_json_rfc8785(value: &Value) -> Result<Vec<u8>, CanonicalJsonError> {
    let mut out = Vec::new();
    write_canonical(value, &mut out)?;
    Ok(out)
}

fn write_canonical(value: &Value, out: &mut Vec<u8>) -> Result<(), CanonicalJsonError> {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(number) => {
            let Some(int) = number
                .as_i64()
                .map(i128::from)
                .or_else(|| number.as_u64().map(i128::from))
            else {
                return Err(CanonicalJsonError::NonInteger);
            };
            if int.abs() > i128::from(MAX_SAFE_INTEGER) {
                return Err(CanonicalJsonError::IntegerOutOfRange(number.to_string()));
            }
            out.extend_from_slice(int.to_string().as_bytes());
        }
        Value::String(string) => write_string(string, out),
        Value::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_canonical(item, out)?;
            }
            out.push(b']');
        }
        Value::Object(map) => {
            let mut members: Vec<(&String, &Value)> = map.iter().collect();
            members.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            out.push(b'{');
            for (index, (key, item)) in members.into_iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_string(key, out);
                out.push(b':');
                write_canonical(item, out)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn suite_byte_framing_matches_component_v2() {
        let message = suite_byte_message(b"ozma-test-v2", 1, "k", b"{}");
        assert_eq!(message, b"ozma-test-v2\0\x01\0\0\0\x01k{}");
    }

    #[test]
    fn algorithm_id_framing() {
        let message = algorithm_id_message(b"d", &AlgorithmId::ML_DSA_65, "k1", b"{}");
        assert_eq!(message, b"d\0\0\0\0\x09ml-dsa-65\0\0\0\x02k1{}");
    }

    #[test]
    fn jcs_sorts_by_utf16_and_escapes_like_ecmascript() {
        let value =
            json!({"b": [true, null, -5], "a": "x\u{1}\n\"\u{e9}", "\u{10000}": 1, "\u{ffff}": 2});
        let out = String::from_utf8(canonical_json_rfc8785(&value).unwrap()).unwrap();
        assert_eq!(
            out,
            "{\"a\":\"x\\u0001\\n\\\"\u{e9}\",\"b\":[true,null,-5],\"\u{10000}\":1,\"\u{ffff}\":2}"
        );
        assert_eq!(
            canonical_json_rfc8785(&json!(1.5)),
            Err(CanonicalJsonError::NonInteger)
        );
        assert!(matches!(
            canonical_json_rfc8785(&json!(9_007_199_254_740_992u64)),
            Err(CanonicalJsonError::IntegerOutOfRange(_))
        ));
    }
}
