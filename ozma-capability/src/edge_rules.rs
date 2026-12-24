// SPDX-License-Identifier: AGPL-3.0-only
//! The HTTP edge's revision 5 to 7 rules, without I/O:
//!
//! * [`connection_listed`]: headers a `connection` header names, which are
//!   hop-by-hop too (RFC 9110 §7.6.1);
//! * [`edge_credential`]: a credential route's credential (ABI 1.2), taken
//!   from the declared sources, which are removed from the forwarded
//!   headers and query;
//! * [`edge_optional_session`]: the optional browser session of a
//!   `browser_session: optional` route (ABI 1.4);
//! * [`set_cookie_allowed_at`]: the `set-cookie` filter with plain-http
//!   routes and deletions (revision 5);
//! * [`forward_inspect`], [`typed_match`] and [`edge_forward`]: how the
//!   edge renders an `ozma-node-forward` answer (ABI 1.2 `forward`, ABI 1.3
//!   `pass_typed`).

use serde_json::{json, Value};

use crate::context::{AuthMethod, Credential, HttpContext, Principal, PrincipalId, PrincipalKind, SessionId};
use crate::manifest::{
    forward_header_forbidden, json_type_is, CredentialIn, CredentialScheme, ForwardErrors, Method, Route, TypedBody,
    FORWARD_HEADERS_DEFAULT,
};
use crate::scopes::Scope;

/// The browser session cookie.
pub const SESSION_COOKIE: &str = "ozma_session";

/// Bytes of a node error body the edge reads to decide (revision 6).
pub const FORWARD_INSPECT_BYTES: usize = 64 * 1024;

/// Header names a `connection` header lists (lowercase).
pub fn connection_listed(headers: &[(String, String)]) -> Vec<String> {
    headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("connection"))
        .flat_map(|(_, v)| v.split(','))
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect()
}

/// The edge on a credential route (ABI 1.6): `(credentials, headers, query)`.
/// Every present source, in declaration order, is a credential (ABI 1.6
/// appends each one; ABI 1.2-1.5 take the first entry). Every declared
/// source is removed from the headers and the query, present or not. A
/// bearer source without the `Bearer` scheme counts as absent. Header names
/// in the result are lowercase.
pub fn edge_credentials(
    route: &Route,
    headers: &[(String, String)],
    query: &str,
) -> (Vec<Credential>, Vec<(String, String)>, String) {
    let lowered: Vec<(String, String)> = headers.iter().map(|(n, v)| (n.to_ascii_lowercase(), v.clone())).collect();
    let Some(declared) = &route.credential else {
        return (Vec::new(), lowered, query.to_string());
    };
    let pairs: Vec<&str> = query.split('&').filter(|p| !p.is_empty()).collect();
    let mut found = Vec::new();
    for source in &declared.sources {
        match source.in_ {
            CredentialIn::Header => {
                if let Some((_, value)) = lowered.iter().find(|(n, _)| n.eq_ignore_ascii_case(&source.name)) {
                    let mut value = value.trim().to_string();
                    if source.scheme == Some(CredentialScheme::Bearer) {
                        value = match value.split_once(' ') {
                            Some((scheme, token)) if scheme.eq_ignore_ascii_case("bearer") => token.trim().to_string(),
                            _ => String::new(),
                        };
                    }
                    if !value.is_empty() {
                        found.push(Credential {
                            kind: declared.kind.clone(),
                            in_: CredentialIn::Header,
                            name: source.name.clone(),
                            value,
                        });
                    }
                }
            }
            CredentialIn::Query => {
                for pair in &pairs {
                    let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                    if key == source.name && !value.is_empty() {
                        found.push(Credential {
                            kind: declared.kind.clone(),
                            in_: CredentialIn::Query,
                            name: key.to_string(),
                            value: percent_decode(value),
                        });
                        break;
                    }
                }
            }
        }
    }
    let header_names: Vec<String> =
        declared.sources.iter().filter(|s| s.in_ == CredentialIn::Header).map(|s| s.name.to_ascii_lowercase()).collect();
    let params: Vec<&str> = declared.sources.iter().filter(|s| s.in_ == CredentialIn::Query).map(|s| s.name.as_str()).collect();
    let out_headers = lowered.into_iter().filter(|(n, _)| !header_names.contains(n)).collect();
    let out_query = pairs
        .into_iter()
        .filter(|p| !params.contains(&p.split_once('=').map_or(*p, |(k, _)| k)))
        .collect::<Vec<_>>()
        .join("&");
    (found, out_headers, out_query)
}

/// The edge on a credential route (ABI 1.2 compatibility view):
/// `(credential, headers, query)`, the first entry of
/// [`edge_credentials`] and the same stripped headers and query.
pub fn edge_credential(route: &Route, headers: &[(String, String)], query: &str) -> (Option<Credential>, Vec<(String, String)>, String) {
    let (credentials, headers, query) = edge_credentials(route, headers, query);
    let first = credentials.into_iter().next();
    (first, headers, query)
}

/// `%XX` decoding of a query value (`+` stays: the edge does not apply
/// form encoding). Invalid escapes and invalid UTF-8 are kept as they are.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// The values of cookie `name` across every `cookie` field, in order; an
/// empty value counts as absent.
pub fn cookie_values(headers: &[(String, String)], name: &str) -> Vec<String> {
    headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("cookie"))
        .flat_map(|(_, v)| v.split(';'))
        .filter_map(|pair| {
            let (k, v) = pair.trim().split_once('=')?;
            (k == name && !v.trim().is_empty()).then(|| v.trim().to_string())
        })
        .collect()
}

/// A valid browser session, as the core's session store gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub user: String,
    /// The user's current grant.
    pub scopes: Vec<Scope>,
    /// The core's reference to the session.
    pub session: String,
    /// Verified end-user authentication time, not session creation time.
    pub authenticated_at_ms: Option<u64>,
}

/// The core's browser-session store, as the edge consults it. The cookie
/// value is a secret: implementations never log it.
pub trait SessionStore: Send + Sync + 'static {
    /// The session a cookie value names, if it is valid now.
    fn lookup(&self, cookie_value: &str) -> Option<SessionRecord>;
}

/// What the edge adds to the context of a `browser_session: optional`
/// route (ABI 1.4), from the request's cookies: nothing without an
/// `ozma_session` value; the user principal, its current scopes, the
/// session and `auth_method: browser_session` for one value (or several
/// equal ones) naming a valid session whose user holds a scope; otherwise
/// `auth_failed: true`. Never an edge status, and on any other route
/// nothing.
pub fn edge_optional_session(route: &Route, headers: &[(String, String)], store: &dyn SessionStore) -> HttpContext {
    let mut context = HttpContext::anonymous();
    if !route.optional_session() {
        return context;
    }
    let values = cookie_values(headers, SESSION_COOKIE);
    let Some(first) = values.first() else { return context };
    let record = if values.iter().all(|v| v == first) { store.lookup(first) } else { None };
    let authenticated_at_ms = record.as_ref().and_then(|r| r.authenticated_at_ms);
    let valid = record.filter(|r| !r.scopes.is_empty()).and_then(|r| {
        Some((PrincipalId::new(r.user)?, SessionId::new(r.session)?, r.scopes))
    });
    match valid {
        Some((id, session, scopes)) => {
            context.principal = Some(Principal { kind: PrincipalKind::User, id });
            context.scopes = Some(scopes);
            context.session = Some(session);
            context.auth_method = Some(AuthMethod::BrowserSession);
            context.authenticated_at_ms = authenticated_at_ms;
        }
        None => context.auth_failed = Some(true),
    }
    context
}

fn cookie_deletion(attrs: &[(String, String)], now_s: i64) -> bool {
    if let Some((_, v)) = attrs.iter().find(|(k, _)| k == "max-age") {
        let digits = v.strip_prefix('-').unwrap_or(v);
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return v.starts_with('-') || digits.bytes().all(|b| b == b'0');
        }
    }
    if let Some((_, v)) = attrs.iter().find(|(k, _)| k == "expires") {
        return http_date(v).is_some_and(|t| t < now_s);
    }
    false
}

/// Seconds since the epoch of an IMF-fixdate (`Thu, 01 Jan 1970 00:00:00
/// GMT`), the form cookies use; also RFC 850 and asctime as `email.utils`
/// reads them is not needed for deletions in practice.
fn http_date(s: &str) -> Option<i64> {
    let s = s.trim();
    let rest = s.split_once(',').map_or(s, |(_, r)| r).trim();
    let parts: Vec<&str> = rest.split([' ', '-']).filter(|p| !p.is_empty()).collect();
    if parts.len() < 4 {
        return None;
    }
    let day: i64 = parts[0].parse().ok()?;
    let month = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"]
        .iter()
        .position(|m| parts[1].to_ascii_lowercase().starts_with(m))? as i64
        + 1;
    let mut year: i64 = parts[2].parse().ok()?;
    if year < 100 {
        year += if year < 70 { 2000 } else { 1900 };
    }
    let hms: Vec<i64> = parts[3].split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    if hms.len() != 3 {
        return None;
    }
    // Days from civil (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hms[0] * 3600 + hms[1] * 60 + hms[2])
}

/// Whether the edge forwards one `set-cookie` (revision 5): a name the
/// capability may set and no `Domain`; then a deletion (`Max-Age` zero or
/// negative, or a past `Expires`) passes whatever its flags, and any other
/// cookie needs `HttpOnly`, `SameSite` `Lax` or `Strict` and `Secure`,
/// which may be missing only over plain http on a `set_cookie_insecure`
/// route (`insecure`).
pub fn set_cookie_allowed_at(value: &str, names: &[String], plain_http: bool, insecure: bool, now_s: i64) -> bool {
    let mut parts = value.split(';').map(str::trim);
    let name = parts.next().unwrap_or("").split('=').next().unwrap_or("").trim().to_string();
    let attrs: Vec<(String, String)> = parts
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (k.trim().to_ascii_lowercase(), v.trim().to_string())
        })
        .collect();
    if !names.contains(&name) || attrs.iter().any(|(k, _)| k == "domain") {
        return false;
    }
    if cookie_deletion(&attrs, now_s) {
        return true;
    }
    let has = |k: &str| attrs.iter().any(|(a, _)| a == k);
    let same_site = attrs
        .iter()
        .find(|(k, _)| k == "samesite")
        .is_some_and(|(_, v)| v.eq_ignore_ascii_case("lax") || v.eq_ignore_ascii_case("strict"));
    let secure = has("secure") || (plain_http && insecure);
    secure && has("httponly") && same_site
}

/// Only the canonical UTF-8 spelling used by quote(offer_id, safe='').
/// Reject encoded separators and nested escapes even when spelled canonically.
fn canonical_offer(offer: &str) -> bool {
    let literal = |b: u8| b.is_ascii_alphanumeric() || b"-._~".contains(&b);
    let mut bytes = offer.bytes();
    let mut decoded = Vec::with_capacity(offer.len());
    while let Some(b) = bytes.next() {
        if literal(b) {
            decoded.push(b);
            continue;
        }
        let hex = |b: u8| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        };
        let (b'%', Some(hi), Some(lo)) = (b, bytes.next().and_then(hex), bytes.next().and_then(hex)) else {
            return false;
        };
        let octet = hi * 16 + lo;
        if literal(octet) || matches!(octet, b'/' | b'\\' | b'%') {
            return false;
        }
        decoded.push(octet);
    }
    !matches!(offer, "" | "." | "..") && std::str::from_utf8(&decoded).is_ok_and(|s| !s.contains(char::is_control))
}

pub(crate) fn media_cookie_path<'a>(capability: &str, route_id: &str, method: Method, path: &'a str) -> Option<&'a str> {
    if capability != "media" || route_id != "media.offers.offer_id.content-ticket.read" || method != Method::Post {
        return None;
    }
    let content = path.strip_suffix("-ticket")?;
    // User agents may ignore an attribute value longer than 1024 bytes,
    // falling back to the broader default directory for a discarded Path.
    if content.len() > 1024 {
        return None;
    }
    let offer = content.strip_prefix("/api/v1/media/offers/")?.strip_suffix("/content")?;
    canonical_offer(offer).then_some(content)
}

/// Closed attribute set for the media issuer. Even a deletion must satisfy
/// every scope and security check; expiry never relaxes these rules.
pub(crate) fn media_cookie_allowed(value: &str, names: &[String], path: &str, allow_plain: bool) -> bool {
    const NAME: &str = "ozma_media_content";
    if !names.iter().any(|n| n == NAME) || !value.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return false;
    }
    let mut parts = value.split(';').map(str::trim);
    let Some((NAME, token)) = parts.next().and_then(|p| p.split_once('=')) else { return false; };
    if token.bytes().any(|b| matches!(b, b' ' | b',' | b'"' | b'\\')) {
        return false;
    }
    let (mut scoped, mut secure, mut http_only, mut strict, mut age) = (false, false, false, false, false);
    for attr in parts {
        let (key, arg) = attr.split_once('=').map_or((attr, None), |(k, v)| (k, Some(v)));
        match (key.to_ascii_lowercase().as_str(), arg) {
            ("path", Some(p)) if !scoped && p == path => scoped = true,
            ("secure", None) if !secure => secure = true,
            ("httponly", None) if !http_only => http_only = true,
            ("samesite", Some(v)) if !strict && v.eq_ignore_ascii_case("strict") => strict = true,
            ("max-age", Some(v)) if !age && !v.starts_with('+') && v.parse::<i64>().is_ok() => age = true,
            _ => return false,
        }
    }
    scoped && (secure || allow_plain) && http_only && strict
}

/// A node's response to an edge forward, as far as the edge has read it.
#[derive(Debug, Clone, PartialEq)]
pub enum NodeAnswer {
    /// Not reachable, or no answer before the route's `timeout_ms`.
    Unreachable,
    Response {
        status: u16,
        headers: Vec<(String, String)>,
        /// The first bytes of the body (at most [`FORWARD_INSPECT_BYTES`]
        /// plus one, to tell an over-long body) for an error; `None` when
        /// the edge did not read it.
        body: Option<Vec<u8>>,
    },
}

/// What the edge sends the client for an edge-forward answer.
#[derive(Debug, Clone, PartialEq)]
pub enum ForwardRendered {
    /// The node's status and body bytes unchanged, with these headers.
    Node { status: u16, headers: Vec<(String, String)> },
    /// An edge document (`content-type: application/json`).
    Edge { status: u16, body: Value },
}

/// The document the edge reads from a node error body, or `None`: a body
/// over 64 KiB (by `content-length` or as read), with a `content-encoding`
/// other than `identity`, or not strict JSON is no document.
pub fn forward_inspect(headers: &[(String, String)], body: &[u8]) -> Option<Value> {
    for (n, v) in headers {
        let (n, v) = (n.to_ascii_lowercase(), v.trim());
        if n == "content-encoding" && !v.eq_ignore_ascii_case("identity") {
            return None;
        }
        if n == "content-length" && (v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) || v.parse::<u64>().map_or(true, |l| l > FORWARD_INSPECT_BYTES as u64)) {
            return None;
        }
    }
    if body.len() > FORWARD_INSPECT_BYTES {
        return None;
    }
    crate::wire::strict_parse(body).ok()
}

fn json_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            crate::canonical::number_value_form(x) == crate::canonical::number_value_form(y)
        }
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Null, Value::Null) => true,
        (Value::String(x), Value::String(y)) => x == y,
        _ => false,
    }
}

fn prefixes(pattern: &str) -> Vec<String> {
    let body = pattern.strip_prefix('^').unwrap_or(pattern);
    let body = body.strip_prefix('(').and_then(|b| b.strip_suffix(')')).unwrap_or(body);
    body.split('|').map(|a| a.replace("\\.", ".")).collect()
}

/// A `pass_typed` body predicate (revision 6), the JSON Schema subset:
/// an object with the required members whose present members match their
/// property schemas (`type`, `const`, `enum`, a literal-prefix `pattern`).
pub fn typed_match(schema: &TypedBody, value: &Value) -> bool {
    let Value::Object(doc) = value else { return false };
    if schema.required.iter().any(|n| !doc.contains_key(n)) {
        return false;
    }
    for (name, prop) in schema.properties.iter().flatten() {
        let Some(v) = doc.get(name) else { continue };
        if prop.type_.is_some_and(|t| !json_type_is(v, t)) {
            return false;
        }
        if prop.const_.as_ref().is_some_and(|c| !json_equal(v, c)) {
            return false;
        }
        if prop.enum_.as_ref().is_some_and(|e| !e.iter().any(|x| json_equal(v, x))) {
            return false;
        }
        if let (Some(p), Value::String(s)) = (&prop.pattern, v) {
            if !prefixes(p).iter().any(|x| s.starts_with(x.as_str())) {
                return false;
            }
        }
    }
    true
}

/// The edge's body for a node 401 or 403.
pub fn node_credential_rejected() -> Value {
    json!({"detail": {"code": "node_credential_rejected", "message": "The node rejected the controller credential"}})
}

/// The edge's 502 body when a node body's media type is not allowed by
/// `forward.content_types` (ABI 1.5, revision 8).
pub fn node_content_type_rejected() -> Value {
    json!({"detail": {"code": "node_content_type_rejected",
                       "message": "The node answered with a content type this route does not allow"}})
}

/// Statuses that carry no content: no content type is checked or passed.
pub const NO_CONTENT_STATUSES: [u16; 2] = [204, 304];

/// `forward.content_types` requires `missing` to be denied.
pub fn route_has_content_types(route: &Route) -> bool {
    route.forward.as_ref().is_some_and(|f| f.content_types.is_some())
}

/// Headers the edge sends with its own JSON answer on an edge-forward route:
/// `content-type: application/json`, then `x-content-type-options: nosniff`
/// when the route has `forward.content_types`.
pub fn forward_edge_headers(route: &Route) -> Vec<(String, String)> {
    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
    if route_has_content_types(route) {
        headers.push(("x-content-type-options".to_string(), "nosniff".to_string()));
    }
    headers
}

/// The node response's media type for `forward.content_types` (revision 8):
/// the value of its one `content-type` field before the first `;`, without
/// surrounding spaces and tabs, ASCII-lowercased. `None` when there is no
/// such field, several, or the media type is empty.
pub fn node_media_type(headers: &[(String, String)]) -> Option<String> {
    let values: Vec<&str> = headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str())
        .collect();
    if values.len() != 1 {
        return None;
    }
    let media = values[0]
        .split(';')
        .next()
        .unwrap_or("")
        .trim_matches(|c| c == ' ' || c == '\t')
        .to_ascii_lowercase();
    (!media.is_empty()).then_some(media)
}

/// How the edge renders a node's response to an edge forward on `route`
/// (ABI 1.2 `forward`, defaults without one). A node 401 or 403 is always
/// 502 `node_credential_rejected`. Under `errors: map` a node error a
/// `pass_typed` matcher accepts (ABI 1.3) passes with its status and bytes;
/// then a document with `detail` keeps its status as `{"detail": ...}`;
/// anything else is 502 `Node returned HTTP <status>`. Successful answers
/// (and errors under `relay`) keep the node's status and bytes, with the
/// kept headers and then the added ones.
pub fn edge_forward(route: &Route, node: &NodeAnswer) -> ForwardRendered {
    let policy = route.forward.clone().unwrap_or_default();
    let content_types = policy.content_types.as_deref();
    let nosniff = content_types.is_some();
    let tail = |mut headers: Vec<(String, String)>| {
        if nosniff {
            headers.push(("x-content-type-options".into(), "nosniff".into()));
        }
        headers
    };
    let (status, headers, body) = match node {
        NodeAnswer::Unreachable => return ForwardRendered::Edge { status: 502, body: json!({"detail": "Node unreachable"}) },
        NodeAnswer::Response { status, headers, body } => (*status, headers, body),
    };
    if status == 401 || status == 403 {
        return ForwardRendered::Edge { status: 502, body: node_credential_rejected() };
    }
    let h = policy.headers.clone().unwrap_or_default();
    let keep: Vec<String> = h.keep.clone().unwrap_or_else(|| FORWARD_HEADERS_DEFAULT.iter().map(|s| s.to_string()).collect());
    let add: Vec<(String, String)> =
        h.add.iter().flatten().filter_map(|(n, v)| Some((n.clone(), v.as_str()?.to_string()))).collect();
    let mut out: Vec<(String, String)> = headers
        .iter()
        .map(|(n, v)| (n.to_ascii_lowercase(), v.clone()))
        .filter(|(n, _)| keep.contains(n) && !forward_header_forbidden(n) && !add.iter().any(|(a, _)| a == n))
        .collect();
    out.extend(add);
    if status >= 400 && policy.errors.unwrap_or_default() == ForwardErrors::Map {
        let document = body.as_deref().and_then(|b| forward_inspect(headers, b));
        if let Some(doc) = &document {
            let typed = policy
                .pass_typed
                .iter()
                .flatten()
                .any(|m| m.status.iter().any(|s| s.contains(status)) && typed_match(&m.body, doc));
            if typed {
                let rest: Vec<(String, String)> = out.into_iter().filter(|(n, _)| n != "content-type").collect();
                let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
                headers.extend(rest);
                return ForwardRendered::Node { status, headers: tail(headers) };
            }
            if let Some(detail) = doc.get("detail") {
                return ForwardRendered::Edge { status, body: json!({"detail": detail}) };
            }
        }
        return ForwardRendered::Edge { status: 502, body: json!({"detail": format!("Node returned HTTP {status}")}) };
    }
    let Some(types) = content_types else {
        return ForwardRendered::Node { status, headers: out };
    };
    // ABI 1.5 forward.content_types: every passed node body other than a
    // typed document must carry one listed content type; 204/304 carry none.
    let rest: Vec<(String, String)> = out.into_iter().filter(|(n, _)| n != "content-type").collect();
    if NO_CONTENT_STATUSES.contains(&status) {
        return ForwardRendered::Node { status, headers: tail(rest) };
    }
    let Some(media_type) = node_media_type(headers) else {
        return ForwardRendered::Edge { status: 502, body: node_content_type_rejected() };
    };
    if !types.iter().any(|t| t == &media_type) {
        return ForwardRendered::Edge { status: 502, body: node_content_type_rejected() };
    }
    let mut headers = vec![("content-type".to_string(), media_type)];
    headers.extend(rest);
    ForwardRendered::Node { status, headers: tail(headers) }
}
