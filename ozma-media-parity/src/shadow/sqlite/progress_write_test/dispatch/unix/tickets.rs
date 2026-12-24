// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Test edge: validate media cookies before the Host strips credentials.
use super::*;
use axum::http::request::Parts;
use ozma_capability::{context::SessionId, edge::Authenticator, host::Authenticated};
use ozma_controller_auth::{
    authn::{Identity, Method as AuthMethod},
    jwt,
    sessions::cookie_value,
};
use sha2::{Digest, Sha256};

pub(super) const PUBLIC: &str = "private/ticket-public";
pub(super) const AUTHORITY: &str = "private/media-authority";
pub(super) const HTTPS: &str = "private/ticket-https";
pub(super) const HLS_EXPERIMENT: &str = "private/experimental-hls-cookie";

pub(super) fn provision(root: &Path) {
    let dir = root.join(AUTHORITY);
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let ring = JwtKeyRing::open(&KeyPaths::in_dir(&dir)).unwrap();
    fs::write(root.join(PUBLIC), ring.verification_keys(None, 0)[0]).unwrap();
}

pub(super) fn issuer(root: &Path) -> Option<Arc<JwtKeyRing>> {
    if capability(root) != "media" {
        return None;
    }
    let dir = root.join(AUTHORITY);
    assert_eq!(dir.canonicalize().unwrap(), dir);
    let ring = JwtKeyRing::open(&KeyPaths::in_dir(&dir)).unwrap();
    assert!(ring.verification_keys(None, 0)[0].as_slice() == fs::read(root.join(PUBLIC)).unwrap());
    Some(Arc::new(ring))
}
struct TicketAuth {
    allow_hls: bool,
    core: Arc<dyn Authenticator>,
    key: [u8; 32],
}

pub(in super::super) fn wrap(dir: &Path, core: Arc<dyn Authenticator>) -> Arc<dyn Authenticator> {
    let path = dir.join(PUBLIC);
    if !path.exists() {
        return core;
    }
    let key = fs::read(path)
        .unwrap()
        .try_into()
        .expect("fixture verification key");
    Arc::new(TicketAuth {
        core,
        key,
        allow_hls: dir.join(HLS_EXPERIMENT).is_file(),
    })
}

// Opaque, non-bearer session identity. The worker independently derives it
// from its live authorization; no signed cookie or claims header crosses IPC.
pub(super) fn binding(
    user: &str,
    scope: &str,
    offer: &str,
    grant: &str,
    revision: &str,
) -> SessionId {
    let bytes = serde_json::to_vec(&(user, scope, offer, grant, revision)).unwrap();
    SessionId::new(format!("{:x}", Sha256::digest(bytes))).unwrap()
}

pub(super) fn single_cookie<'a>(parts: &'a Parts, name: &str) -> Option<&'a str> {
    let mut ticket = None;
    for field in parts.headers.get_all("cookie") {
        for part in field.to_str().ok()?.split(';') {
            if let Some(value) = cookie_value(part, name) {
                if ticket.replace(value).is_some() {
                    return None;
                }
            }
        }
    }
    ticket
}

impl Authenticator for TicketAuth {
    fn authenticate(&self, parts: &Parts) -> Option<Authenticated> {
        if let Some(identity) = self.core.authenticate(parts) {
            return Some(identity);
        }
        if self.allow_hls && parts.uri.path().starts_with(HLS) {
            return hls::ticket::authenticate(parts, &self.key);
        }
        if !matches!(parts.method.as_str(), "GET" | "HEAD") {
            return None;
        }
        let path = parts
            .uri
            .path()
            .strip_prefix("/api/v1/media/offers/")?
            .strip_suffix("/content")?;
        let id = path.replace("%3A", ":").replace("%3a", ":");
        if !id
            .strip_prefix("jellyfin:")
            .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return None;
        }
        let claims = jwt::verify(
            single_cookie(parts, "ozma_media_content")?,
            &self.key,
            Some(jwt::MEDIA_CONTENT_AUDIENCE),
            None,
            jwt::now_secs(),
        )?;
        let field = |k: &str| {
            claims
                .raw
                .get(k)?
                .as_str()
                .filter(|v| !v.is_empty() && v.chars().count() <= 1024)
        };
        if claims.sub.is_empty()
            || claims.sub.len() > 256
            || claims.sub == "admin"
            || claims.scopes != ["read"]
            || field("offer_id")? != id
        {
            return None;
        }
        let mut auth =
            Identity::user(&claims.sub, vec![Scope::Read], AuthMethod::Jwt).authenticated();
        auth.session = Some(binding(
            &claims.sub,
            field("principal_scope")?,
            &id,
            field("grant_id")?,
            field("source_revision")?,
        ));
        Some(auth)
    }
}
