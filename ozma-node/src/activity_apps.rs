// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Opt-in desktop evidence. Never execute applications or search user directories.

use axum::{extract::Query, http::StatusCode, routing::get, Extension, Json, Router};
use ozma_api::AuthenticatedPrincipal;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    apps: String,
}

fn allowed(app: &str) -> bool {
    matches!(app, "blender" | "krita" | "gimp" | "inkscape" | "freecad")
}

#[cfg(target_os = "linux")]
fn installed(app: &str) -> bool {
    ["/usr/bin", "/usr/local/bin"]
        .iter()
        .any(|dir| executable_in(std::path::Path::new(dir), app))
}

#[cfg(target_os = "linux")]
fn executable_in(dir: &std::path::Path, app: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    allowed(app)
        && std::fs::metadata(dir.join(app))
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(target_os = "linux"))]
fn installed(_: &str) -> bool {
    false
}

/// Mount only in the protected router of an explicitly opted-in Linux desktop.
pub fn router(node_id: String) -> Router {
    Router::new().route(
        "/activity/apps",
        get(
            move |principal: Option<Extension<AuthenticatedPrincipal>>,
                  Query(query): Query<Request>| async move {
                let Some(Extension(user)) = principal else {
                    return Err(StatusCode::FORBIDDEN);
                };
                if !user.grants.contains("*") && !user.grants.contains("activity.apps.read") {
                    return Err(StatusCode::FORBIDDEN);
                }
                let names: Vec<_> = query.apps.split(',').map(str::to_owned).collect();
                if names.len() > 5 || !names.iter().all(|app| allowed(app)) {
                    return Err(StatusCode::BAD_REQUEST);
                }
                let found = tokio::task::spawn_blocking(move || {
                    names
                        .into_iter()
                        .filter(|app| installed(app))
                        .collect::<Vec<_>>()
                })
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                Ok((
                    [(axum::http::header::CACHE_CONTROL, "private, no-store")],
                    Json(serde_json::json!({
                        "node_id": node_id, "evidence": "desktop.system_executable", "found": found
                    })),
                ))
            },
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request as HttpRequest};
    use tower::ServiceExt;

    #[cfg(target_os = "linux")]
    #[test]
    fn reports_only_executable_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("blender");
        std::fs::write(&file, b"fixture").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!executable_in(dir.path(), "blender"));
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(executable_in(dir.path(), "blender"));
        std::fs::create_dir(dir.path().join("krita")).unwrap();
        assert!(!executable_in(dir.path(), "krita"));
        assert!(!executable_in(dir.path(), "inkscape"));
    }

    #[tokio::test]
    async fn requires_read_grant_and_fixed_names() {
        for (grant, app, expected) in [
            (None, "blender", 403),
            (Some("other"), "krita", 403),
            (Some("*"), "unknown", 400),
            (Some("activity.apps.read"), "blender,krita", 200),
        ] {
            let mut req = HttpRequest::builder().uri(format!("/activity/apps?apps={app}"));
            if let Some(grant) = grant {
                req = req.extension(AuthenticatedPrincipal {
                    id: "fixture".into(),
                    grants: [grant.to_owned()].into(),
                });
            }
            let res = router("desk".into())
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status().as_u16(), expected);
        }
    }
}
