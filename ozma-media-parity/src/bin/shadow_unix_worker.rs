// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Test-only Rust worker binary for the offline shadow read qualification.
//!
//! This is not a production controller capability or `R-media.impl`. The
//! integration test signs a temporary test manifest, writes a synthetic
//! read-only snapshot into a temporary directory, starts this binary, and
//! points it at the test host's private Unix socket. The worker reads only
//! the temporary signed manifest, snapshot and optional synthetic index, connects with
//! `ozma_capability::client::CapabilityRuntime::connect_unix`, and exits when
//! the host closes the connection. It never reads controller/provider
//! credentials or registers with a real controller.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ozma_capability::capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse};
use ozma_capability::context::{HttpContext, PrincipalKind};
use ozma_capability::manifest::Method;
use ozma_capability::{CapabilityRuntime, ManifestDocument};
use ozma_media_parity::fixture::parse_json_file;
use ozma_media_parity::shadow::{
    project_continue_watching, project_playback, project_progress, validate_snapshot,
    ShadowCallAuth, ShadowProjectedResponse, ShadowSnapshot,
};

struct ShadowUnixWorker {
    #[cfg(unix)]
    playback: Option<ozma_media_parity::shadow::sqlite::SyntheticIndex>,
    #[cfg(unix)]
    index: Option<ozma_media_parity::shadow::sqlite::SyntheticIndex>,
    snapshot: ShadowSnapshot,
    delay: Duration,
}

fn auth_from_context(context: &HttpContext) -> ShadowCallAuth {
    ShadowCallAuth {
        authenticated: context.principal.is_some(),
        principal_kind: context.principal.as_ref().map(|principal| {
            match principal.kind {
                PrincipalKind::User => "user",
                PrincipalKind::Node => "node",
                PrincipalKind::Service => "service",
            }
            .to_string()
        }),
        principal_id: context
            .principal
            .as_ref()
            .map(|principal| principal.id.as_wire().to_string()),
        auth_method: context
            .auth_method
            .map(|method| method.as_str().to_string()),
        scopes: context
            .scopes
            .as_ref()
            .map(|scopes| {
                scopes
                    .iter()
                    .map(|scope| scope.as_str().to_string())
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn projected_response(response: ShadowProjectedResponse) -> HttpResponse {
    let mut http = HttpResponse::json(response.status, &response.body);
    if let Some(cache_control) = response.cache_control {
        http = http.header("cache-control", &cache_control);
    }
    http
}

#[async_trait]
impl Capability for ShadowUnixWorker {
    async fn http(&self, request: HttpRequest, _cx: Cx) -> Result<HttpResponse, HandlerError> {
        // Fixed markers let the parent count handler entries without recording inputs.
        eprintln!("dispatch");
        if request.context.credential.is_some()
            || request.context.credentials.is_some()
            || request.context.session.is_some()
            || request.headers.iter().any(|(name, _)| {
                matches!(
                    name.to_ascii_lowercase().as_str(),
                    "authorization" | "cookie"
                ) || name.to_ascii_lowercase().starts_with("x-ozma-legacy-")
            })
        {
            eprintln!("unexpected credential");
            return Ok(HttpResponse::json(500, &serde_json::json!({})));
        }
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        if request.method != Method::Get {
            return Ok(HttpResponse::json(
                405,
                &serde_json::json!({"detail": "Shadow qualification worker is read-only"}),
            ));
        }
        let auth = auth_from_context(&request.context);
        let projected = match request.route.as_str() {
            "media.shadow.browse" => {
                #[cfg(unix)]
                if let Some(index) = &self.index {
                    return Ok(projected_response(index.project_browse(
                        &self.snapshot,
                        &auth,
                        &request.query,
                    )));
                }
                ShadowProjectedResponse::detail(503, "Media catalog is unavailable")
            }
            "media.shadow.continue-watching" => {
                #[cfg(unix)]
                if let Some(index) = &self.index {
                    return Ok(projected_response(
                        index.project_continue_watching(&self.snapshot, &auth),
                    ));
                }
                project_continue_watching(&self.snapshot, &auth)
            }
            "media.shadow.playback" => {
                #[cfg(unix)]
                if let (Some(db), Some(index)) = (&self.playback, &self.index) {
                    return Ok(projected_response(db.project_playback(
                        index,
                        &self.snapshot,
                        &auth,
                        &request.query,
                    )));
                }
                project_playback(&self.snapshot, &auth, &request.query)
            }
            "media.shadow.progress" => {
                #[cfg(unix)]
                if let Some(index) = &self.index {
                    return Ok(projected_response(index.project_progress(
                        &self.snapshot,
                        &auth,
                        &request.query,
                    )));
                }
                project_progress(&self.snapshot, &auth, &request.query)
            }
            _ => {
                return Ok(HttpResponse::json(
                    404,
                    &serde_json::json!({"detail": "Unknown shadow route"}),
                ))
            }
        };
        Ok(projected_response(projected))
    }
}

fn required_env(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("{name} is not set"))
}

async fn run() -> Result<(), String> {
    // A test-only worker has no controller/provider environment inputs.
    for name in [
        "OZMA_MEDIA_INDEX_PATH",
        "OZMA_MEDIA_PRINCIPAL_SCOPE",
        "OZMA_MEDIA_PRINCIPAL_USER_ID",
        "OZMA_MEDIA_PLAYBACK_DB",
        "OZMA_MEDIA_SOURCE_ROOTS",
        "OZMA_JELLYFIN_URL",
        "OZMA_JELLYFIN_API_KEY",
        "OZMA_JELLYFIN_USER_ID",
    ] {
        std::env::remove_var(name);
    }

    let socket = PathBuf::from(required_env("OZMA_CAPABILITY_SOCKET")?);
    let launch_handle = required_env("OZMA_CAPABILITY_LAUNCH_HANDLE")?;
    let manifest_path = PathBuf::from(required_env("OZMA_SHADOW_MANIFEST")?);
    let snapshot_path = PathBuf::from(required_env("OZMA_SHADOW_SNAPSHOT")?);

    let manifest_bytes = std::fs::read(&manifest_path).map_err(|error| {
        format!(
            "read temporary manifest {}: {error}",
            manifest_path.display()
        )
    })?;
    let manifest = ManifestDocument::from_slice(&manifest_bytes)
        .map_err(|error| format!("parse temporary signed manifest: {error}"))?;
    let snapshot: ShadowSnapshot = parse_json_file(&snapshot_path).map_err(|error| {
        format!(
            "parse temporary snapshot {}: {error}",
            snapshot_path.display()
        )
    })?;
    validate_snapshot(&snapshot).map_err(|error| format!("invalid shadow snapshot: {error}"))?;
    let delay_ms = std::env::var("OZMA_SHADOW_HTTP_DELAY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);

    #[cfg(unix)]
    let database = |kind: &str| -> Result<_, String> {
        let device = format!("OZMA_SHADOW_{kind}_DEVICE");
        let inode = format!("OZMA_SHADOW_{kind}_INODE");
        if std::env::var_os(&device).is_none() && std::env::var_os(&inode).is_none() {
            return Ok(None);
        }
        Ok(Some(
            ozma_media_parity::shadow::sqlite::SyntheticIndex::new(
                required_env(&device)?
                    .parse()
                    .map_err(|_| "invalid device")?,
                required_env(&inode)?.parse().map_err(|_| "invalid inode")?,
            ),
        ))
    };
    #[cfg(unix)]
    let (index, playback) = (database("INDEX")?, database("PLAYBACK")?);
    #[cfg(unix)]
    if playback.is_some() && index.is_none() {
        return Err("SQLite playback requires a pinned media index".into());
    }
    let capability: Arc<dyn Capability> = Arc::new(ShadowUnixWorker {
        #[cfg(unix)]
        index,
        #[cfg(unix)]
        playback,
        snapshot,
        delay: Duration::from_millis(delay_ms),
    });
    let runtime = CapabilityRuntime::new(Arc::new(manifest.manifest), capability);
    let mut connection = runtime
        .connect_unix(&socket, &launch_handle)
        .await
        .map_err(|error| format!("connect_unix to {} failed: {error}", socket.display()))?;
    connection.closed().await;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("ozma-shadow-unix-worker: {error}");
        std::process::exit(2);
    }
}
