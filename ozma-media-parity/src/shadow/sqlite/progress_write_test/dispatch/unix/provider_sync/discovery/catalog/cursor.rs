// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Match MediaIndex search cursors using the disposable database's own key.
use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use hmac::{Hmac, Mac};
use std::fmt::Write;
type Signer = Hmac<Sha256>;

pub(super) fn signer(tx: &Transaction) -> Result<Signer> {
    let hex: String = tx.query_row(
        "SELECT value FROM main.media_index_meta WHERE key='cursor_secret'",
        [],
        |r| r.get(0),
    )?;
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(InvalidQuery);
    }
    let mut key = [0; 32];
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| InvalidQuery)?;
    }
    Signer::new_from_slice(&key).map_err(|_| InvalidQuery)
}

pub(in super::super::super::super) fn compact(mut value: Value) -> String {
    value.sort_all_objects();
    let mut body = String::new();
    for unit in value.to_string().encode_utf16() {
        if unit < 127 {
            body.push(unit as u8 as char);
        } else {
            write!(body, "\\u{unit:04x}").unwrap();
        }
    }
    body
}

pub(super) fn encode(value: Value, mut signer: Signer) -> String {
    let body = compact(value);
    signer.update(body.as_bytes());
    format!(
        "{}.{}",
        B64.encode(body),
        B64.encode(signer.finalize().into_bytes())
    )
}

pub(super) fn decode(
    text: &str,
    mut signer: Signer,
    filters: &Value,
) -> std::result::Result<(u64, [String; 3]), &'static str> {
    const BAD: &str = "Catalog cursor is malformed.";
    if text.len() > 8192 || text.matches('.').count() != 1 {
        return Err(BAD);
    }
    let (body, tag) = text.split_once('.').ok_or(BAD)?;
    let decode = |s: &str| B64.decode(s.trim_end_matches('=')).map_err(|_| BAD);
    let bytes = decode(body)?;
    let tag = decode(tag)?;
    let payload: Value = serde_json::from_slice(&bytes).map_err(|_| BAD)?;
    signer.update(&bytes);
    if !payload.is_object() || signer.verify_slice(&tag).is_err() {
        return Err("Catalog cursor signature is invalid.");
    }
    if filters
        .as_object()
        .ok_or(BAD)?
        .iter()
        .any(|(k, v)| payload[k] != *v)
    {
        return Err("Catalog cursor does not match the requested scope or filters.");
    }
    Ok((
        payload["revision"].as_u64().ok_or(BAD)?,
        serde_json::from_value(payload["after"].clone()).map_err(|_| BAD)?,
    ))
}
