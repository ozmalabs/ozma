// SPDX-License-Identifier: AGPL-3.0-only
//! The `ozma_session` cookie as Starlette writes it, under the A4.4/A4.5
//! cookie rules.
//!
//! Starlette's `set_cookie` renders a `SimpleCookie` morsel, whose
//! attributes come out sorted by name: `expires`, `HttpOnly`, `Max-Age`,
//! `Path`, `SameSite`, `Secure`. Legacy login sets
//! `ozma_session=<id>; HttpOnly; Max-Age=<ttl>; Path=/; SameSite=lax`
//! plus `Secure` when the issuer URL is https; [`session_cookie`] is
//! byte-identical.
//!
//! Legacy logout calls `delete_cookie`, which sets neither `HttpOnly` nor
//! `Secure`. A4.5 forwards a deletion on any `set_cookie` route whatever its
//! flags, but an A4.4 edge (the B1.1 host here) forwards only cookies with
//! `Secure`, `HttpOnly` and `SameSite`. [`deletion_cookie`] therefore adds
//! `HttpOnly` always and `Secure` with an https issuer, so the deletion
//! reaches the browser through either edge on TLS (difference D-COOKIE-DEL in
//! the README). Over plain http only an A4.5 edge forwards the login cookie
//! (`set_cookie_insecure`) and the deletion.

const SESSION_COOKIE: &str = "ozma_session";

/// The login cookie.
pub fn session_cookie(session_id: &str, max_age: i64, secure: bool) -> String {
    let mut c = format!("{SESSION_COOKIE}={session_id}; HttpOnly; Max-Age={max_age}; Path=/; SameSite=lax");
    if secure {
        c.push_str("; Secure");
    }
    c
}

/// The logout deletion (`delete_cookie` with `expires` = now, `Max-Age=0`).
pub fn deletion_cookie(now: f64, secure: bool) -> String {
    let mut c = format!("{SESSION_COOKIE}=\"\"; expires={}; HttpOnly; Max-Age=0; Path=/; SameSite=lax", crate::util::http_date(now));
    if secure {
        c.push_str("; Secure");
    }
    c
}

/// The value of cookie `name` in a `Cookie` header (quotes removed).
pub fn cookie_value<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.split(';').find_map(|part| {
        let (k, v) = part.trim().split_once('=')?;
        (k.trim() == name).then(|| v.trim().trim_matches('"'))
    })
}

/// A parsed `Set-Cookie` value: name, value and attributes (lower-case
/// names, in order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetCookie {
    pub name: String,
    pub value: String,
    pub attributes: Vec<(String, Option<String>)>,
}

impl SetCookie {
    pub fn parse(header: &str) -> Option<SetCookie> {
        let mut parts = header.split(';');
        let (name, value) = parts.next()?.trim().split_once('=')?;
        let attributes = parts
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|p| match p.split_once('=') {
                Some((k, v)) => (k.trim().to_ascii_lowercase(), Some(v.trim().to_string())),
                None => (p.to_ascii_lowercase(), None),
            })
            .collect();
        Some(SetCookie { name: name.trim().into(), value: value.trim().into(), attributes })
    }

    pub fn has(&self, attr: &str) -> bool {
        self.attributes.iter().any(|(k, _)| k == attr)
    }

    pub fn get(&self, attr: &str) -> Option<&str> {
        self.attributes.iter().find(|(k, _)| k == attr).and_then(|(_, v)| v.as_deref())
    }

    /// A deletion: `Max-Age` 0 (or below).
    pub fn is_deletion(&self) -> bool {
        self.get("max-age").and_then(|v| v.parse::<i64>().ok()).is_some_and(|n| n <= 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starlette_layout() {
        assert_eq!(session_cookie("abc", 3600, false), "ozma_session=abc; HttpOnly; Max-Age=3600; Path=/; SameSite=lax");
        assert_eq!(session_cookie("abc", 3600, true), "ozma_session=abc; HttpOnly; Max-Age=3600; Path=/; SameSite=lax; Secure");
        assert_eq!(deletion_cookie(0.0, false), "ozma_session=\"\"; expires=Thu, 01 Jan 1970 00:00:00 GMT; HttpOnly; Max-Age=0; Path=/; SameSite=lax");
        let c = SetCookie::parse(&deletion_cookie(0.0, true)).unwrap();
        assert!(c.is_deletion() && c.has("secure") && c.has("httponly"));
        assert_eq!(cookie_value("a=1; ozma_session=\"abc\"; b=2", SESSION_COOKIE), Some("abc"));
        assert_eq!(cookie_value("ozma_sessionx=1", SESSION_COOKIE), None);
    }
}
