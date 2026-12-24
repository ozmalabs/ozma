// SPDX-License-Identifier: AGPL-3.0-only
//! Request authentication: who is calling, with which scopes.
//!
//! [`CoreAuth`] holds the auth configuration, the user store, the key
//! store's JWT key ring and deny-list (C4), the session store and the node
//! token lookup, and turns request headers into an [`Identity`]:
//!
//! * auth disabled: every request is the `auth-disabled` user principal
//!   with every scope and `auth_method: none` (Python's
//!   `auth_method="none"`);
//! * a source address in a WireGuard bypass subnet: the `wireguard:<ip>`
//!   user principal with every scope and `auth_method: wireguard`.
//!
//!   Both are `user` principals: A4.4 never admits a `service` principal on
//!   an http route (the host refuses it, and the Python SDK refuses it from
//!   ABI 1.1 on), and Python treated both as a user with every scope. The
//!   capability tells them from a logged-in user by `auth_method`;
//! * `Authorization: Bearer <JWT>` (on a WebSocket upgrade also the
//!   `token` query parameter, EDGE-WS-AUTH): a user principal. The token is
//!   checked against the user store on every request (D3): the user must
//!   still exist, and its scopes are capped at the current role. The legacy
//!   password-only token (`sub: "admin"`) stays valid while a legacy admin
//!   password is configured. Any published JWT key verifies (the one the
//!   header's `kid` names, or each for a kid-less token), and a token on the
//!   deny-list is refused;
//! * a per-node bearer token or the controller-wide node token, only where
//!   the caller asks for node credentials (the core `node_credentials`
//!   policy): a node principal (`<node id>` or `controller`).
//!
//! The `ozma_session` cookie is resolved by [`CoreAuth::session_user`] but
//! never authenticates an API request.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::http::HeaderMap;
use ozma_capability::context::{Principal, PrincipalId, PrincipalKind};
use ozma_capability::host::Authenticated;
use ozma_controller_keystore::revocation::RevocationList;
use ozma_controller_keystore::JwtKeyRing;
use serde_json::Value;

use crate::jwt::{self, LEGACY_ADMIN_SUBJECT};
use crate::scopes::{self, Role, Scope, ALL};
use crate::sessions::{cookie_value, SessionStore, SESSION_COOKIE};
use crate::users::{User, UserStore};

/// Principal ID of every request when auth is disabled.
pub const AUTH_DISABLED_PRINCIPAL: &str = "auth-disabled";
/// Prefix of the WireGuard-bypass principal (`wireguard:<source ip>`).
pub const WIREGUARD_PRINCIPAL_PREFIX: &str = "wireguard:";
/// Node principal ID for the controller-wide node token.
pub const CONTROLLER_NODE_PRINCIPAL: &str = "controller";

/// How a request was authenticated (Python's `auth_method`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Jwt,
    WireGuard,
    Node,
    Disabled,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Jwt => "jwt",
            Method::WireGuard => "wireguard",
            Method::Node => "node",
            Method::Disabled => "none",
        }
    }

    /// The A4.4 `auth_method` the edge forwards.
    pub fn auth_method(self) -> ozma_capability::context::AuthMethod {
        use ozma_capability::context::AuthMethod;
        match self {
            Method::Jwt => AuthMethod::Jwt,
            Method::WireGuard => AuthMethod::Wireguard,
            Method::Node => AuthMethod::NodeCredential,
            Method::Disabled => AuthMethod::None,
        }
    }
}

/// An authenticated caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub principal: Principal,
    /// Granted scopes (not expanded).
    pub scopes: Vec<Scope>,
    pub method: Method,
}

fn principal(kind: PrincipalKind, id: &str) -> Principal {
    Principal {
        kind,
        id: PrincipalId::new(id).unwrap_or_else(|| PrincipalId::new("invalid").expect("static")),
    }
}

impl Identity {
    pub fn user(id: &str, scopes: Vec<Scope>, method: Method) -> Self {
        Self {
            principal: principal(PrincipalKind::User, id),
            scopes,
            method,
        }
    }

    pub fn disabled() -> Self {
        Self {
            principal: principal(PrincipalKind::User, AUTH_DISABLED_PRINCIPAL),
            scopes: ALL.to_vec(),
            method: Method::Disabled,
        }
    }

    pub fn wireguard(ip: IpAddr) -> Self {
        Self {
            principal: principal(PrincipalKind::User, &format!("{WIREGUARD_PRINCIPAL_PREFIX}{ip}")),
            scopes: ALL.to_vec(),
            method: Method::WireGuard,
        }
    }

    pub fn node(id: &str, scopes: Vec<Scope>) -> Self {
        Self {
            principal: principal(PrincipalKind::Node, id),
            scopes,
            method: Method::Node,
        }
    }

    /// Python's `AuthContext.user_id`: the user's ID, or `""` for the legacy
    /// admin, WireGuard, node and auth-disabled callers.
    pub fn user_id(&self) -> &str {
        match self.principal.kind {
            PrincipalKind::User if self.method == Method::Jwt && self.principal.id.as_wire() != LEGACY_ADMIN_SUBJECT => {
                self.principal.id.as_wire()
            }
            _ => "",
        }
    }

    pub fn has(&self, required: Scope) -> bool {
        scopes::satisfies(&self.scopes, required)
    }

    pub fn authenticated(&self) -> Authenticated {
        Authenticated {
            principal: self.principal.clone(),
            scopes: self.scopes.clone(),
            session: None,
            auth_method: Some(self.method.auth_method()),
        }
    }
}

/// An IPv4 or IPv6 network (`ipaddress.ip_network(s, strict=False)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subnet {
    addr: IpAddr,
    prefix: u8,
}

impl Subnet {
    pub fn parse(s: &str) -> Option<Subnet> {
        let (a, p) = s.trim().split_once('/').unwrap_or((s.trim(), ""));
        let addr: IpAddr = a.parse().ok()?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = if p.is_empty() { max } else { p.parse().ok()? };
        (prefix <= max).then_some(Subnet { addr, prefix })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).filter(|_| self.addr.is_ipv4()).unwrap_or(ip),
            v4 => v4,
        };
        match (self.addr, ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                let mask = if self.prefix == 0 { 0 } else { u32::MAX << (32 - self.prefix) };
                u32::from(n) & mask == u32::from(a) & mask
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                let mask = if self.prefix == 0 { 0 } else { u128::MAX << (128 - self.prefix) };
                u128::from(n) & mask == u128::from(a) & mask
            }
            _ => false,
        }
    }
}

/// Auth configuration (`AuthConfig` plus the node token settings).
#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub enabled: bool,
    /// Legacy single-admin password record; empty when none is configured.
    pub legacy_password_hash: String,
    pub jwt_expiry_seconds: i64,
    pub wireguard_bypass: Vec<Subnet>,
    /// `OZMA_NODE_API_TOKEN`, the controller-wide node token.
    pub node_api_token: String,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            legacy_password_hash: String::new(),
            jwt_expiry_seconds: 86_400,
            wireguard_bypass: vec![Subnet::parse("10.200.0.0/16").expect("static")],
            node_api_token: String::new(),
        }
    }
}

/// Lookup of per-node bearer tokens (C2's registry owns the store).
pub trait NodeTokens: Send + Sync + 'static {
    /// The node whose active token equals `token` (constant time per entry).
    fn find_by_token(&self, token: &str) -> Option<String>;
}

/// (device, inode, mtime, mtime ns) of a file.
type FileStamp = (u64, u64, i64, i64);

/// Read-only view of the Python token store `node_tokens.json`, re-read
/// when the file changes. Stands in until C2 serves the registry.
#[derive(Debug)]
pub struct NodeTokenFile {
    path: PathBuf,
    cache: Mutex<(Option<FileStamp>, BTreeMap<String, String>)>,
}

impl NodeTokenFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            cache: Mutex::new((None, BTreeMap::new())),
        }
    }

    fn load(&self) -> BTreeMap<String, String> {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return BTreeMap::new();
        };
        let Ok(data) = serde_json::from_str::<Value>(&text) else {
            return BTreeMap::new();
        };
        let nodes = match data.get("nodes") {
            Some(Value::Object(m)) => m.clone(),
            _ => data.as_object().cloned().unwrap_or_default(),
        };
        // `revoked` lists only nodes without a token (`revoked - set(loaded)`),
        // so every loaded token is active.
        nodes
            .into_iter()
            .filter_map(|(id, e)| {
                let token = e.get("token").and_then(Value::as_str)?.trim().to_string();
                (!token.is_empty()).then_some((id, token))
            })
            .collect()
    }
}

impl NodeTokens for NodeTokenFile {
    fn find_by_token(&self, token: &str) -> Option<String> {
        use subtle::ConstantTimeEq;
        let candidate = token.trim();
        if candidate.is_empty() {
            return None;
        }
        let stamp = std::fs::metadata(&self.path).ok().map(|m| (m.dev(), m.ino(), m.mtime(), m.mtime_nsec()));
        let mut cache = self.cache.lock().unwrap();
        if cache.0 != stamp || stamp.is_none() {
            *cache = (stamp, self.load());
        }
        let mut found = None;
        for (id, t) in &cache.1 {
            if t.len() == candidate.len() && bool::from(t.as_bytes().ct_eq(candidate.as_bytes())) && found.is_none() {
                found = Some(id.clone());
            }
        }
        found
    }
}

/// No node tokens (tests, or a core without a registry).
#[derive(Debug, Default)]
pub struct NoNodeTokens;

impl NodeTokens for NoNodeTokens {
    fn find_by_token(&self, _token: &str) -> Option<String> {
        None
    }
}

/// The authentication service.
#[derive(Clone)]
pub struct CoreAuth {
    pub config: Arc<AuthConfig>,
    pub users: Arc<UserStore>,
    jwt: Arc<JwtKeyRing>,
    revocations: Arc<RevocationList>,
    pub sessions: Arc<SessionStore>,
    node_tokens: Arc<dyn NodeTokens>,
}

impl std::fmt::Debug for CoreAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreAuth").field("enabled", &self.config.enabled).finish_non_exhaustive()
    }
}

/// The token in an `Authorization: Bearer` header, as the JWT path of the
/// Python middleware reads it (case-sensitive `Bearer `, no trimming).
pub fn bearer_jwt(headers: &HeaderMap) -> Option<&str> {
    headers.get("authorization")?.to_str().ok()?.strip_prefix("Bearer ")
}

/// The token in an `Authorization` header as `_node_bearer_identity` reads
/// it (case-insensitive scheme, trimmed).
pub fn bearer_node(headers: &HeaderMap) -> Option<&str> {
    let h = headers.get("authorization")?.to_str().ok()?;
    if h.len() < 7 || !h[..7].eq_ignore_ascii_case("bearer ") {
        return None;
    }
    Some(h[7..].trim()).filter(|t| !t.is_empty())
}

impl CoreAuth {
    pub fn new(
        config: AuthConfig,
        users: Arc<UserStore>,
        jwt: Arc<JwtKeyRing>,
        revocations: Arc<RevocationList>,
        sessions: Arc<SessionStore>,
        node_tokens: Arc<dyn NodeTokens>,
    ) -> Self {
        Self {
            config: Arc::new(config),
            users,
            jwt,
            revocations,
            sessions,
            node_tokens,
        }
    }

    pub fn enabled(&self) -> bool {
        self.config.enabled
    }

    /// Public key of the current JWT signing key.
    pub fn public_key(&self) -> [u8; 32] {
        self.jwt.current_public_key()
    }

    pub fn jwt_ring(&self) -> &Arc<JwtKeyRing> {
        &self.jwt
    }

    /// JWKS: the current and every overlapping JWT key.
    pub fn jwks(&self) -> Value {
        self.jwt.jwks(jwt::now_secs() as i64)
    }

    /// Issue a JWT (`create_jwt` with the configured expiry, plus `kid` and `jti`).
    pub fn issue(&self, subject: &str, scopes: &[Scope]) -> String {
        jwt::create_core(&self.jwt, &scopes::names(scopes), self.config.jwt_expiry_seconds, subject, jwt::now_secs() as i64)
    }

    /// Put a token on the deny-list until it expires.
    pub fn revoke_token(&self, token: &str) -> Result<(), ozma_controller_keystore::KeyError> {
        self.revocations.revoke_token(token, self.config.jwt_expiry_seconds, jwt::now_secs() as i64)
    }

    /// Revoke every token of `subject` issued until now (all its sessions).
    pub fn revoke_subject(&self, subject: &str) -> Result<(), ozma_controller_keystore::KeyError> {
        self.revocations.revoke_subject(subject, self.config.jwt_expiry_seconds, jwt::now_secs() as i64)
    }

    /// Verify a JWT, refuse revoked ones, and revalidate it against the user store (D3).
    pub fn verify_token(&self, token: &str) -> Option<Identity> {
        let now = jwt::now_secs();
        let claims = jwt::verify_ring(token, &self.jwt, None, None, now)?;
        if self.revocations.is_revoked(token, &claims.raw, now as i64) {
            return None;
        }
        let granted: Vec<Scope> = claims.scopes.iter().filter_map(|s| scopes::parse(s)).collect();
        if claims.sub == LEGACY_ADMIN_SUBJECT {
            if self.config.legacy_password_hash.is_empty() {
                return None;
            }
            return Some(Identity::user(LEGACY_ADMIN_SUBJECT, granted, Method::Jwt));
        }
        let user = self.users.get(&claims.sub)?;
        Some(Identity::user(&user.id, scopes::effective(&granted, user.role()), Method::Jwt))
    }

    fn wireguard_source(&self, peer: Option<IpAddr>) -> Option<IpAddr> {
        let ip = peer?;
        self.config.wireguard_bypass.iter().any(|n| n.contains(ip)).then_some(ip)
    }

    /// A user credential: auth disabled, WireGuard source, or a bearer JWT
    /// (plus `query_token` on a WebSocket upgrade). `None` when there is
    /// no valid one.
    pub fn authenticate(&self, headers: &HeaderMap, peer: Option<IpAddr>, query_token: Option<&str>) -> Option<Identity> {
        if !self.config.enabled {
            return Some(Identity::disabled());
        }
        if let Some(ip) = self.wireguard_source(peer) {
            return Some(Identity::wireguard(ip));
        }
        if let Some(id) = query_token.filter(|t| !t.is_empty()).and_then(|t| self.verify_token(t)) {
            return Some(id);
        }
        bearer_jwt(headers).and_then(|t| self.verify_token(t))
    }

    /// A node credential: a per-node bearer token or the controller-wide
    /// node token. `scopes` are the route's scope.
    pub fn authenticate_node(&self, headers: &HeaderMap, scopes: Vec<Scope>) -> Option<Identity> {
        use subtle::ConstantTimeEq;
        let token = bearer_node(headers)?;
        if let Some(node) = self.node_tokens.find_by_token(token) {
            return Some(Identity::node(&node, scopes));
        }
        let global = self.config.node_api_token.as_str();
        if !global.is_empty() && global.len() == token.len() && bool::from(global.as_bytes().ct_eq(token.as_bytes())) {
            return Some(Identity::node(CONTROLLER_NODE_PRINCIPAL, scopes));
        }
        None
    }

    /// The user named by a valid `ozma_session` cookie (not an API credential).
    pub fn session_user(&self, headers: &HeaderMap) -> Option<User> {
        let sid = self.session_id(headers)?;
        let uid = self.sessions.validate(sid)?;
        self.users.get(&uid)
    }

    pub fn session_id<'a>(&self, headers: &'a HeaderMap) -> Option<&'a str> {
        headers
            .get_all("cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|c| cookie_value(c, SESSION_COOKIE))
    }

    /// Check a legacy password-only login.
    pub fn verify_legacy_password(&self, password: &str) -> bool {
        !self.config.legacy_password_hash.is_empty() && crate::password::verify_password(password, &self.config.legacy_password_hash)
    }

    /// Scopes a login with `role` gets.
    pub fn login_scopes(role: Role) -> Vec<Scope> {
        role.scopes().to_vec()
    }
}

/// The TCP peer address, inserted into request extensions by the edge so
/// [`CoreAuthenticator`] can apply the WireGuard bypass.
#[derive(Debug, Clone, Copy)]
pub struct PeerAddr(pub IpAddr);

/// An authentication decision the edge already made for this request
/// (route-dependent rules such as node credentials). When present,
/// [`CoreAuthenticator`] returns it unchanged.
#[derive(Debug, Clone)]
pub struct Decided(pub Option<Identity>);

/// The `ozma_capability` edge authenticator backed by [`CoreAuth`].
#[derive(Debug, Clone)]
pub struct CoreAuthenticator(pub CoreAuth);

impl ozma_capability::edge::Authenticator for CoreAuthenticator {
    fn authenticate(&self, parts: &axum::http::request::Parts) -> Option<Authenticated> {
        if let Some(Decided(d)) = parts.extensions.get::<Decided>() {
            return d.as_ref().map(Identity::authenticated);
        }
        let peer = parts.extensions.get::<PeerAddr>().map(|p| p.0);
        let upgrade = parts
            .headers
            .get(axum::http::header::UPGRADE)
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"));
        let query_token = if upgrade { query_param(parts.uri.query().unwrap_or(""), "token") } else { None };
        self.0
            .authenticate(&parts.headers, peer, query_token.as_deref())
            .map(|i| i.authenticated())
    }
}

/// First value of `name` in a query string (form-decoded).
pub fn query_param(query: &str, name: &str) -> Option<String> {
    form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
}

/// `query` without any `name` parameter, other parameters byte-for-byte.
pub fn strip_query_param(query: &str, name: &str) -> String {
    query
        .split('&')
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or("");
            let decoded: String = form_urlencoded::parse(key.as_bytes()).map(|(k, _)| k.into_owned()).next().unwrap_or_default();
            !(decoded == name || (key.is_empty() && name.is_empty()))
        })
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::http::HeaderValue;

    pub(crate) fn test_auth(enabled: bool) -> (tempfile::TempDir, CoreAuth) {
        let dir = tempfile::tempdir().unwrap();
        let users = Arc::new(UserStore::open(dir.path().join("users.json")));
        std::fs::write(dir.path().join("jwt.key"), [3u8; 32]).unwrap();
        std::fs::set_permissions(dir.path().join("jwt.key"), std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let mut paths = ozma_controller_keystore::KeyPaths::in_dir(dir.path());
        paths.jwt_key = dir.path().join("jwt.key");
        let jwt = Arc::new(JwtKeyRing::open(&paths).unwrap());
        let revocations = Arc::new(RevocationList::open(paths.jwt_revocations()).unwrap());
        let tokens = dir.path().join("node_tokens.json");
        std::fs::write(&tokens, r#"{"nodes": {"n1": {"token": "node-tok-1"}}, "revoked": []}"#).unwrap();
        let config = AuthConfig {
            enabled,
            legacy_password_hash: crate::password::hash_password("legacy-pw"),
            node_api_token: "global-node-token".into(),
            wireguard_bypass: vec![Subnet::parse("10.200.0.0/16").unwrap(), Subnet::parse("fd12:3456:789a::/48").unwrap()],
            ..Default::default()
        };
        let auth = CoreAuth::new(config, users, jwt, revocations, Arc::new(SessionStore::new(3600)), Arc::new(NodeTokenFile::new(tokens)));
        (dir, auth)
    }

    fn bearer(t: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("authorization", HeaderValue::from_str(&format!("Bearer {t}")).unwrap());
        h
    }

    #[test]
    fn jwt_revalidated_against_current_user_and_role() {
        let (_d, auth) = test_auth(true);
        let u = auth.users.create_user("milo", "Milo", "pw", "", "member").unwrap();
        let tok = auth.issue(&u.id, Role::Member.scopes());
        let id = auth.authenticate(&bearer(&tok), None, None).unwrap();
        assert_eq!(id.scopes, [Scope::Read, Scope::Write]);
        assert_eq!(id.user_id(), u.id);
        // Role change: write is gone at once (D3).
        auth.users
            .update_user(&u.id, crate::users::UserUpdate { role: Some("guest".into()), ..Default::default() })
            .unwrap();
        assert_eq!(auth.authenticate(&bearer(&tok), None, None).unwrap().scopes, [Scope::Read]);
        // Deletion: the token no longer authenticates (D3).
        auth.users.delete_user(&u.id).unwrap();
        assert!(auth.authenticate(&bearer(&tok), None, None).is_none());
        // The legacy admin token keeps working.
        let admin = auth.issue("admin", &ALL);
        let id = auth.authenticate(&bearer(&admin), None, None).unwrap();
        assert_eq!((id.user_id(), id.scopes.len()), ("", 3));
    }

    #[test]
    fn media_content_audience_is_not_a_bearer_credential() {
        let (_d, auth) = test_auth(true);
        let u = auth.users.create_user("media-viewer", "Media Viewer", "pw", "", "guest").unwrap();
        let now = jwt::now_secs() as i64;
        let media = jwt::create(
            auth.jwt_ring(),
            &["read"],
            600,
            &u.id,
            Some(jwt::MEDIA_CONTENT_AUDIENCE),
            None,
            now,
        );
        assert!(auth.verify_token(&media).is_none());
        assert!(auth.authenticate(&bearer(&media), None, None).is_none());
        // The same ticket with an audience list is refused as well.
        let list_payload = jwt::b64url(
            serde_json::json!({
                "sub": u.id,
                "scopes": ["read"],
                "iat": now,
                "exp": now + 600,
                "aud": ["other", jwt::MEDIA_CONTENT_AUDIENCE],
            })
            .to_string()
            .as_bytes(),
        );
        let listed = auth.jwt_ring().sign_token(&list_payload, false).unwrap();
        assert!(auth.verify_token(&listed).is_none());
        assert!(auth.authenticate(&bearer(&listed), None, None).is_none());
        // Non-media audience tokens keep authenticating as ordinary bearers.
        let ordinary = jwt::create(auth.jwt_ring(), &["read"], 600, &u.id, Some("ozma-test"), None, now);
        assert!(auth.authenticate(&bearer(&ordinary), None, None).is_some());
    }

    #[test]
    fn revoked_tokens_and_rotated_keys() {
        let (d, auth) = test_auth(true);
        let u = auth.users.create_user("ria", "Ria", "pw", "", "member").unwrap();
        let a = auth.issue(&u.id, Role::Member.scopes());
        std::thread::sleep(std::time::Duration::from_millis(5));
        let b = auth.issue(&u.id, Role::Member.scopes());
        assert!(auth.verify_token(&a).is_some() && auth.verify_token(&b).is_some());
        auth.revoke_token(&a).unwrap();
        assert!(auth.verify_token(&a).is_none(), "revoked by jti");
        assert!(auth.verify_token(&b).is_some(), "other tokens unaffected");
        auth.revoke_subject(&u.id).unwrap();
        assert!(auth.verify_token(&b).is_none(), "every session of the subject");
        // An operator-provisioned raw key does not rotate; a wrapped key does,
        // and earlier tokens keep verifying under the overlap.
        assert!(auth.jwt_ring().rotate(jwt::now_secs() as i64).is_err());
        let paths = ozma_controller_keystore::KeyPaths::in_dir(&d.path().join("state"));
        let ring = Arc::new(JwtKeyRing::open(&paths).unwrap());
        let rev = Arc::new(RevocationList::open(paths.jwt_revocations()).unwrap());
        let auth2 = CoreAuth::new(AuthConfig { enabled: true, legacy_password_hash: crate::password::hash_password("x"), ..Default::default() }, auth.users.clone(), ring.clone(), rev, auth.sessions.clone(), Arc::new(NodeTokenFile::new(d.path().join("none.json"))));
        let v = auth2.users.create_user("vi", "Vi", "pw", "", "member").unwrap();
        let old = auth2.issue(&v.id, Role::Member.scopes());
        ring.rotate(jwt::now_secs() as i64).unwrap();
        assert!(auth2.verify_token(&old).is_some());
        assert_eq!(auth2.jwks()["keys"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn wireguard_disabled_ws_and_node_credentials() {
        let (_d, auth) = test_auth(true);
        let none = HeaderMap::new();
        assert!(auth.authenticate(&none, Some("192.168.1.5".parse().unwrap()), None).is_none());
        let wg = auth.authenticate(&none, Some("10.200.3.4".parse().unwrap()), None).unwrap();
        assert_eq!(wg.method, Method::WireGuard);
        // B2.6 / INT-1: user principals with auth_method, never service.
        let a = wg.authenticated();
        assert_eq!(a.principal.kind, PrincipalKind::User);
        assert_eq!(a.auth_method, Some(ozma_capability::context::AuthMethod::Wireguard));
        assert_eq!(wg.user_id(), "");
        let off = Identity::disabled().authenticated();
        assert_eq!(off.principal.kind, PrincipalKind::User);
        assert_eq!(off.auth_method, Some(ozma_capability::context::AuthMethod::None));
        assert_eq!(Identity::disabled().user_id(), "");
        assert!(auth.authenticate(&none, Some("fd12:3456:789a::9".parse().unwrap()), None).is_some());
        let tok = auth.issue("admin", &ALL);
        assert!(auth.authenticate(&none, None, Some(&tok)).is_some());
        assert!(auth.authenticate(&none, None, Some("not-a-jwt")).is_none());
        assert_eq!(auth.authenticate_node(&bearer("node-tok-1"), vec![Scope::Write]).unwrap().principal.id.as_wire(), "n1");
        let mut lower = HeaderMap::new();
        lower.insert("authorization", HeaderValue::from_static("bearer   global-node-token "));
        assert_eq!(auth.authenticate_node(&lower, vec![]).unwrap().principal.id.as_wire(), "controller");
        assert!(auth.authenticate_node(&bearer("nope"), vec![]).is_none());
        let (_d2, open) = test_auth(false);
        assert_eq!(open.authenticate(&bearer("garbage"), None, None).unwrap().method, Method::Disabled);
    }

    #[test]
    fn query_helpers() {
        assert_eq!(query_param("a=1&token=x%20y", "token").as_deref(), Some("x y"));
        assert_eq!(strip_query_param("a=1&token=abc&b=%41", "token"), "a=1&b=%41");
        assert_eq!(strip_query_param("token=abc", "token"), "");
        assert_eq!(strip_query_param("to%6Ben=abc&c", "token"), "c");
    }
}
