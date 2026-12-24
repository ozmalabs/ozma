//! Read-only direct-stream authorization for the disposable ControllerEdge fixture.

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};
use std::path::Path;

pub struct Catalog<'a> {
    pub viewer: &'a str,
    pub scope: &'a str,
    pub users: &'a [String],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Unauthorized,
    Forbidden,
    Unavailable,
    Login,
    Ticket { offer: String, grant: String },
}

fn digest(value: &str) -> Option<String> {
    (!value.is_empty() && value.chars().count() <= 256)
        .then(|| format!("{:x}", Sha256::digest(value.as_bytes())))
}

fn login(headers: &[(String, String)]) -> Option<&str> {
    let first = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    if let Some(token) = first("x-emby-token")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(token);
    }
    let (scheme, fields) = first("authorization")?.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("MediaBrowser") {
        return None;
    }
    fields.split(',').find_map(|field| {
        let (key, value) = field.trim_start().split_once("=\"")?;
        let (token, _) = value.split_once('"')?;
        (key.eq_ignore_ascii_case("Token") && !token.contains('\\')).then_some(token)
    })
}

/// Inputs are the decoded path, last api_key and ordered request headers.
/// Database errors must never be treated as a reason to try another credential.
pub fn authorize(
    db: &Path,
    catalog: &Catalog<'_>,
    path: &str,
    ticket: Option<&str>,
    headers: &[(String, String)],
    now: i64,
) -> rusqlite::Result<Decision> {
    let Some(item) = path
        .strip_prefix("/emby")
        .unwrap_or(path)
        .strip_prefix("/Videos/")
        .and_then(|p| p.strip_suffix("/stream"))
        .filter(|s| s.len() == 36 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
    else {
        return Ok(Decision::Unavailable);
    };
    let mut conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tx = conn.transaction()?;
    let binding = if let Some(hash) = ticket.and_then(digest) {
        tx.query_row(
            "SELECT t.user_id,t.offer_id,t.grant_id FROM compat_stream_tickets t
             JOIN compat_tokens a ON a.token_hash=t.token_hash AND a.user_id=t.user_id
             WHERE t.ticket_hash=?1 AND t.item_id=?2 AND t.expires_at>?3 AND a.expires_at>?3
             AND t.revoked_at IS NULL AND a.revoked_at IS NULL",
            params![hash, item, now],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    Decision::Ticket {
                        offer: r.get(1)?,
                        grant: r.get(2)?,
                    },
                ))
            },
        )
        .optional()?
        .filter(|(user, _)| catalog.users.contains(user))
    } else {
        None
    };
    let (user, decision) = if let Some(binding) = binding {
        binding
    } else {
        let Some(hash) = login(headers).and_then(digest) else {
            return Ok(Decision::Unauthorized);
        };
        let Some(user) = tx.query_row(
            "SELECT user_id FROM compat_tokens WHERE token_hash=? AND expires_at>? AND revoked_at IS NULL",
            params![hash, now], |r| r.get::<_, String>(0),
        ).optional()?.filter(|user| catalog.users.contains(user)) else { return Ok(Decision::Unauthorized) };
        (user, Decision::Login)
    };
    if user != catalog.viewer {
        return Ok(Decision::Forbidden);
    }
    let mapped: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM compat_item_ids WHERE compat_id=? AND user_id=? AND principal_scope=?)",
        params![item, user, catalog.scope], |r| r.get(0),
    )?;
    Ok(if mapped {
        decision
    } else {
        Decision::Unavailable
    })
}
