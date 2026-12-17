// SPDX-License-Identifier: AGPL-3.0-only
//! One arm per identity-services route retained after core-owned login,
//! logout and JWKS routes were removed.
//!
//! The edge authenticates optional browser sessions on OIDC routes from the
//! core-owned session store; identity-services never reads the cookie.

use bytes::Bytes;
use ozma_capability::context::{AuthMethod, HttpContext};
use ozma_capability::fault::FaultError;
use ozma_capability::{CoreClient, HttpResponse};
use serde_json::{json, Map, Value};

use crate::config::IdpConfig;
use crate::cookies;
use crate::core::{self, UserRef};
use crate::federation::Callback;
use crate::form::Form;
use crate::oidc::{self, Authorize};
use crate::out::Out;
use crate::page;
use crate::pydantic;
use crate::pyhttp;
use crate::request::Req;
use crate::util::B64;
use crate::IdentityServices;

/// Route IDs.
pub const DISCOVERY: &str = "well-known.openid-configuration.public";
pub const VAULT_BACKUP_PATHS: &str = "vault.backup-paths.read";
pub const VAULT_OIDC: &str = "vault.oidc.admin";
pub const VAULT_STATUS: &str = "vault.status.read";
pub const CALLBACK: &str = "auth.callback.provider.public";
pub const LOGIN: &str = "auth.login.public";
pub const SOCIAL: &str = "auth.login.provider.public";
pub const TOKEN: &str = "auth.token.public";
pub const USERINFO: &str = "auth.userinfo.public";
pub const AUTHORIZE: &str = "auth.authorize.public";

/// The largest form body read (login, token).
pub const FORM_LIMIT: usize = 64 * 1024;

const STARLETTE_REDIRECT_SAFE: &str = ":/%#?=@[]!$&'()*+,;";

/// The caller as the edge established it.
#[derive(Debug, Clone, Default)]
pub struct Who {
    pub principal: Option<String>,
    pub session: Option<String>,
    pub auth_method: Option<AuthMethod>,
    pub authenticated_at_ms: Option<u64>,
}

impl Who {
    pub fn from_context(c: &HttpContext) -> Who {
        Who {
            principal: c.principal.as_ref().map(|p| p.id.as_wire().to_string()),
            session: c.session.as_ref().map(|s| s.as_wire().to_string()),
            auth_method: c.auth_method,
            authenticated_at_ms: c.authenticated_at_ms,
        }
    }

    /// The browser session ID, when the edge authenticated by it.
    pub fn browser_session(&self) -> Option<&str> {
        if self.auth_method == Some(AuthMethod::BrowserSession) {
            self.session.as_deref()
        } else {
            None
        }
    }
}

fn not_enabled() -> Out {
    Out::detail(404, "IdP not enabled")
}

fn html(status: u16, text: String) -> Out {
    Out::Text { status, content_type: "text/html; charset=utf-8".into(), body: Bytes::from(text) }
}

/// Starlette `RedirectResponse(url, status)`.
fn redirect(status: u16, url: &str, cookies: &[String]) -> Out {
    let mut r = HttpResponse::new(status, Bytes::new()).header("location", &pyhttp::quote(url, STARLETTE_REDIRECT_SAFE));
    for c in cookies {
        r = r.header("set-cookie", c);
    }
    Out::Raw(r)
}

fn json_response(status: u16, value: Value, extra: &[(&str, &str)]) -> Out {
    let text = crate::pyjson::render_py(&value, crate::pyjson::STARLETTE).unwrap_or_default();
    let mut r = HttpResponse::new(status, Bytes::from(text)).header("content-type", "application/json");
    for (k, v) in extra {
        r = r.header(k, v);
    }
    Out::Raw(r)
}

fn core_unavailable(e: &FaultError) -> Out {
    tracing::warn!("core call failed: {}", ozma_capability::fault::fault_name(e.fault));
    Out::detail(503, "Identity service unavailable")
}

fn login_page(cfg: &IdpConfig, error: &str, redirect_to: &str) -> Out {
    let providers: Vec<String> = cfg.social_providers.iter().map(|p| p.kind.clone()).collect();
    html(200, page::login_page(error, redirect_to, &providers))
}

/// A new core-owned session for `user` and the 303 that sets its cookie.
async fn sign_in(core: &CoreClient, cfg: &IdpConfig, user: &UserRef, auth_method: &str, authenticated_at_ms: Option<u64>, redirect_to: &str) -> Out {
    let expires_ms = u64::try_from(cfg.session_ttl_seconds).ok().and_then(|seconds| seconds.checked_mul(1000));
    let (sid, max_age) = match core::create_session(core, &user.id, auth_method, authenticated_at_ms, expires_ms).await {
        Ok(session) => session,
        Err(e) => return core_unavailable(&e),
    };
    redirect(303, redirect_to, &[cookies::session_cookie(&sid, max_age.min(i64::MAX as u64) as i64, cfg.secure_cookie())])
}

/// `{sub, preferred_username, name, email}` from a `userView`
/// (`IdentityProvider.userinfo_endpoint`).
fn userinfo_claims(view: &Value, id: &str) -> Value {
    let s = |k: &str| view.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    json!({"sub": id, "preferred_username": s("username"), "name": s("display_name"), "email": s("email")})
}

fn basic_credentials(req: &Req) -> Option<(String, String)> {
    let v = req.header("authorization")?;
    let (scheme, rest) = v.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let raw = String::from_utf8(B64.decode(rest.trim()).ok()?).ok()?;
    let (id, secret) = raw.split_once(':')?;
    // RFC 6749 2.3.1: both are form-urlencoded.
    let dec = |s: &str| pyhttp::unquote(&s.replace('+', " "));
    Some((dec(id), dec(secret)))
}

fn bearer(req: &Req) -> Option<&str> {
    let v = req.header("authorization")?;
    let (scheme, rest) = v.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| rest.trim())
}

use base64::Engine;

pub async fn dispatch(svc: &IdentityServices, core: &CoreClient, mut req: Req, who: Who) -> Out {
    let cfg = svc.idp();
    let route = req.route.clone();
    match (route.as_str(), req.method) {
        (DISCOVERY, "GET") => {
            if cfg.enabled {
                return Out::model(oidc::discovery(&cfg));
            }
            let base = cfg.public_origin.clone().unwrap_or_else(|| format!("http://{}", req.header("host").unwrap_or("localhost")));
            Out::model(oidc::minimal_discovery(&base))
        }
        (LOGIN, "GET") => {
            if !cfg.enabled {
                return not_enabled();
            }
            login_page(&cfg, req.query.get("error").unwrap_or(""), req.query.get("redirect_to").unwrap_or("/"))
        }
        (SOCIAL, "GET") => {
            if !cfg.enabled {
                return not_enabled();
            }
            let provider = req.segment(2);
            let location = svc.shared.federation.redirect(&cfg, &provider, req.query.get("redirect_to").unwrap_or("/"));
            redirect(307, &location, &[])
        }
        (CALLBACK, "GET") => {
            if !cfg.enabled {
                return not_enabled();
            }
            let provider = req.segment(2);
            match svc.shared.federation.callback(&cfg, core, &svc.shared.config.mesh, &provider, &req.query).await {
                Callback::Page { error, redirect_to } => login_page(&cfg, &error, &redirect_to),
                Callback::SignIn { user, redirect_to, authenticated_at_ms } => {
                    sign_in(core, &cfg, &user, &format!("federated:{provider}"), authenticated_at_ms, &redirect_to).await
                },
            }
        }
        (TOKEN, "POST") => {
            if !cfg.enabled {
                return not_enabled();
            }
            if !cfg.code_flow() {
                return Out::Json { status: 501, value: json!({"error": "not_implemented", "description": "Authorization code flow not yet implemented"}), unencodable: false };
            }
            let body = match req.read_bounded(FORM_LIMIT, "Request body too large", None).await {
                Ok(b) => b,
                Err(o) => return o,
            };
            let form = Form::parse(req.header("content-type"), &body);
            let a = svc.shared.oidc.token(&cfg, core, &form, basic_credentials(&req)).await;
            let mut extra = vec![("cache-control", "no-store"), ("pragma", "no-cache")];
            if a.basic_challenge {
                extra.push(("www-authenticate", "Basic realm=\"ozma\""));
            }
            json_response(a.status, a.body, &extra)
        }
        (USERINFO, "GET") => {
            if !cfg.enabled {
                return not_enabled();
            }
            if let Some(id) = who.principal.as_ref().filter(|_| who.browser_session().is_some()) {
                let user = UserRef { mesh: svc.shared.config.mesh.clone(), id: id.clone() };
                return match core::user_get(core, &user).await {
                    Ok(Some(view)) => Out::Json { status: 200, value: userinfo_claims(&view, id), unencodable: false },
                    Ok(None) => Out::Json { status: 404, value: json!({"error": "user_not_found"}), unencodable: false },
                    Err(e) => core_unavailable(&e),
                };
            }
            // An OIDC access token, when the header reaches the capability
            // (a `credential` route or in process; README IDS-USERINFO-BEARER).
            if let Some(token) = bearer(&req) {
                let invalid = || json_response(401, json!({"error": "invalid_token"}), &[("www-authenticate", "Bearer error=\"invalid_token\"")]);
                let Some(grant) = svc.shared.oidc.access(token) else { return invalid() };
                return match core::user_get(core, &grant.user).await {
                    Ok(Some(view)) => {
                        let mut c = Map::new();
                        c.insert("sub".into(), json!(grant.user.id));
                        oidc::profile_claims(&mut c, &view, &grant.scope);
                        json_response(200, Value::Object(c), &[("cache-control", "no-store")])
                    }
                    Ok(None) => invalid(),
                    Err(e) => core_unavailable(&e),
                };
            }
            Out::Json { status: 401, value: json!({"error": "unauthenticated"}), unencodable: false }
        }
        (AUTHORIZE, "GET") => {
            if !cfg.enabled {
                return not_enabled();
            }
            let session = who.browser_session().and_then(|_| {
                let id = who.principal.as_ref()?;
                Some((UserRef { mesh: svc.shared.config.mesh.clone(), id: id.clone() }, who.authenticated_at_ms.map(|ms| ms as f64 / 1000.0)))
            });
            let target = if req.raw_query.is_empty() { "/auth/authorize".to_string() } else { format!("/auth/authorize?{}", req.raw_query) };
            match svc.shared.oidc.authorize(&cfg, &req.query.0, &target, session) {
                Authorize::Error { status, error, description } => json_response(status, json!({"error": error, "error_description": description}), &[("cache-control", "no-store")]),
                Authorize::Redirect(to) => {
                    let r = HttpResponse::new(302, Bytes::new()).header("location", &to).header("cache-control", "no-store");
                    Out::Raw(r)
                }
                Authorize::Login(to) => redirect(303, &to, &[]),
            }
        }
        (VAULT_STATUS, "GET") => Out::model(svc.shared.vault.status_value()),
        (VAULT_BACKUP_PATHS, "GET") => Out::model(json!({"paths": svc.shared.vault.backup_paths()})),
        (VAULT_OIDC, "POST") => {
            let m = match pydantic::vault_oidc().read(&mut req).await {
                Ok(m) => m,
                Err(o) => return o,
            };
            let s = |k: &str| pydantic::s(&m, k).to_string();
            svc.shared.vault.configure_oidc(core, &s("client_id"), &s("client_secret"), &s("issuer_url")).await;
            Out::model(json!({"ok": true, "message": "OIDC config updated; restart container to apply"}))
        }
        _ => Out::detail(404, "Not Found"),
    }
}
