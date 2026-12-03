//! Outbound client for signed component catalogs and artifacts.
//!
//! The node initiates every request. This module only verifies and stages
//! packages; it never loads native code. The publisher signature authenticates
//! metadata, not the privileges of the code being installed.

use std::{
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures_util::StreamExt;
use ozma_component::{
    ComponentManifest, SignedComponentCatalog, VerifiedComponentRelease, CORE_ABI_VERSION,
    CORE_VERSION, MAX_ARTIFACT_BYTES,
};
use reqwest::{redirect::Policy, Client, Url};
use serde::Serialize;
use thiserror::Error;

use crate::component_store::{ComponentStore, ComponentStoreError, MAX_COMPONENT_ARTIFACT_BYTES};

const MAX_CATALOG_BYTES: usize = 8 * 1024 * 1024;
const MAX_STATUS_COMPONENTS: usize = 512;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Error)]
pub enum ComponentUpdateError {
    #[error("invalid component update URL: {0}")]
    InvalidUrl(String),
    #[error("component update client setup failed: {0}")]
    Client(#[from] reqwest::Error),
    #[error("controller returned HTTP {0}")]
    HttpStatus(u16),
    #[error("component update response exceeded the {0}-byte limit")]
    ResponseTooLarge(usize),
    #[error("catalog exceeded the {0}-byte limit")]
    CatalogTooLarge(usize),
    #[error("artifact exceeded the {0}-byte local staging limit")]
    ArtifactTooLarge(usize),
    #[error("invalid signed catalog: {0}")]
    Catalog(String),
    #[error("release is incompatible with this node: {0}")]
    Incompatible(String),
    #[error("component store failed: {0}")]
    Store(#[from] ComponentStoreError),
}

/// One outbound poll client for a selected node.
#[derive(Clone)]
pub struct ComponentUpdateClient {
    http: Client,
    base_url: Url,
    node_id: String,
    token: String,
    target_triple: String,
    trusted_keys: HashMap<String, [u8; 32]>,
    store: ComponentStore,
}

#[derive(Serialize)]
struct NodeUpdateStatus {
    catalog_generation: u64,
    last_check_at: u64,
    result: &'static str,
    failure_category: Option<&'static str>,
    components: Vec<NodeComponentStatus>,
}

#[derive(Serialize)]
struct NodeComponentStatus {
    id: String,
    version: String,
    state: String,
    release_id: Option<String>,
    attempt_release_id: Option<String>,
    attempt_version: Option<String>,
    attempt_sha256: Option<String>,
    attempt_result: Option<String>,
}

impl ComponentUpdateClient {
    /// Create a client with an explicitly provisioned, read-only update token.
    /// Remote endpoints must use HTTPS. Loopback HTTP is permitted for local
    /// development. `api_token` for the node's inbound API is not accepted here.
    pub fn new(
        base_url: &str,
        node_id: impl Into<String>,
        token: impl Into<String>,
        target_triple: impl Into<String>,
        trusted_keys: HashMap<String, [u8; 32]>,
        store: ComponentStore,
    ) -> Result<Self, ComponentUpdateError> {
        let mut base_url = Url::parse(base_url.trim_end_matches('/'))
            .map_err(|error| ComponentUpdateError::InvalidUrl(error.to_string()))?;
        if !base_url.username().is_empty() || base_url.password().is_some() {
            return Err(ComponentUpdateError::InvalidUrl(
                "URL user information is forbidden".to_owned(),
            ));
        }
        let loopback_http = base_url.scheme() == "http"
            && matches!(
                base_url.host_str(),
                Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
            );
        if base_url.scheme() != "https" && !loopback_http {
            return Err(ComponentUpdateError::InvalidUrl(
                "remote component updates require HTTPS".to_owned(),
            ));
        }
        if !matches!(base_url.path(), "" | "/") {
            return Err(ComponentUpdateError::InvalidUrl(
                "controller URL must be an origin without a path".to_owned(),
            ));
        }
        base_url.set_path("/");
        let node_id = node_id.into();
        let token = token.into();
        let target_triple = target_triple.into();
        if node_id.trim().is_empty() || token.trim().is_empty() || target_triple.trim().is_empty() {
            return Err(ComponentUpdateError::InvalidUrl(
                "node id, update token, and target triple are required".to_owned(),
            ));
        }
        if trusted_keys.is_empty() {
            return Err(ComponentUpdateError::InvalidUrl(
                "at least one trusted release key is required".to_owned(),
            ));
        }
        let http = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(Policy::none())
            .build()?;
        Ok(Self {
            http,
            base_url,
            node_id,
            token,
            target_triple,
            trusted_keys,
            store,
        })
    }

    /// Fetch a signed catalog, verify it, and stage newly assigned compatible
    /// packages. Returns the number of new packages staged.
    pub async fn check_and_stage(&self) -> Result<usize, ComponentUpdateError> {
        let result = self.check_and_stage_inner().await;
        if let Err(error) = self.report_status(result.as_ref().err()).await {
            tracing::warn!(error = %error, "Could not report component update status");
        }
        result
    }

    async fn check_and_stage_inner(&self) -> Result<usize, ComponentUpdateError> {
        let catalog_url = self.endpoint(&format!(
            "api/v1/node-components/nodes/{}/catalog",
            encode_segment(&self.node_id)
        ))?;
        let response = self
            .http
            .get(catalog_url)
            .bearer_auth(&self.token)
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(ComponentUpdateError::HttpStatus(response.status().as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_CATALOG_BYTES as u64)
        {
            return Err(ComponentUpdateError::CatalogTooLarge(MAX_CATALOG_BYTES));
        }
        let catalog_bytes = read_bounded(response, MAX_CATALOG_BYTES).await?;
        let catalog: SignedComponentCatalog = serde_json::from_slice(&catalog_bytes)
            .map_err(|error| ComponentUpdateError::Catalog(error.to_string()))?;
        let verified = catalog
            .verify(&self.trusted_keys, unix_now())
            .map_err(|error| ComponentUpdateError::Catalog(error.to_string()))?;
        self.store
            .record_catalog_generation(verified.generation, &verified.revoked_release_ids)?;
        let current = self.store.state()?;
        let mut staged = 0;

        let mut latest: HashMap<String, VerifiedComponentRelease> = HashMap::new();
        for release in verified.releases {
            let manifest = &release.payload().manifest;
            if let Err(error) = self.validate_release(&release) {
                tracing::warn!(component = %manifest.id, error = %error, "Skipping incompatible component release");
                continue;
            }
            match latest.get(&manifest.id) {
                Some(previous) if previous.payload().manifest.version >= manifest.version => {}
                _ => {
                    latest.insert(manifest.id.clone(), release);
                }
            }
        }

        for (_, release) in latest {
            let manifest = &release.payload().manifest;
            if let Some(installed) = current.components.get(&manifest.id) {
                if semver::Version::parse(&installed.version)
                    .is_ok_and(|version| version > manifest.version)
                {
                    continue;
                }
                if installed.version == manifest.version.to_string()
                    && installed.release_id.as_deref()
                        == Some(release.payload().release_id.as_str())
                    && installed.state != "revoked"
                {
                    continue;
                }
            }
            let artifact_url = self.endpoint(&format!(
                "api/v1/node-components/nodes/{}/artifacts/{}",
                encode_segment(&self.node_id),
                encode_segment(&release.payload().release_id),
            ))?;
            let response = self
                .http
                .get(artifact_url)
                .bearer_auth(&self.token)
                .send()
                .await?;
            if !response.status().is_success() {
                return Err(ComponentUpdateError::HttpStatus(response.status().as_u16()));
            }
            let signed_size = release.payload().artifact_size;
            let limit = MAX_COMPONENT_ARTIFACT_BYTES.min(MAX_ARTIFACT_BYTES as usize);
            if signed_size > limit as u64
                || response
                    .content_length()
                    .is_some_and(|size| size > limit as u64)
            {
                return Err(ComponentUpdateError::ArtifactTooLarge(limit));
            }
            let bytes = read_bounded(response, limit).await?;
            self.store.stage_verified_release(&release, &bytes)?;
            staged += 1;
        }

        Ok(staged)
    }

    async fn report_status(
        &self,
        failure: Option<&ComponentUpdateError>,
    ) -> Result<(), ComponentUpdateError> {
        let local = self.store.state().ok();
        let components: Vec<NodeComponentStatus> = local
            .as_ref()
            .map(|state| {
                state
                    .components
                    .iter()
                    .take(MAX_STATUS_COMPONENTS)
                    .map(|(id, item)| NodeComponentStatus {
                        id: id.clone(),
                        version: item.version.clone(),
                        state: match item.state.as_str() {
                            "staged"
                            | "active"
                            | "failed"
                            | "rolled_back"
                            | "revoked"
                            | "revoked_pending_restart" => item.state.clone(),
                            _ => "failed".to_owned(),
                        },
                        release_id: item.release_id.clone(),
                        attempt_release_id: item
                            .last_attempt
                            .as_ref()
                            .and_then(|attempt| attempt.release_id.clone()),
                        attempt_version: item
                            .last_attempt
                            .as_ref()
                            .map(|attempt| attempt.version.clone()),
                        attempt_sha256: item
                            .last_attempt
                            .as_ref()
                            .map(|attempt| attempt.sha256.clone()),
                        attempt_result: item
                            .last_attempt
                            .as_ref()
                            .map(|attempt| attempt.result.clone()),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let activation_failed = components.iter().any(|component| {
            matches!(
                component.state.as_str(),
                "failed" | "rolled_back" | "revoked_pending_restart"
            )
        });
        let failed = failure.is_some() || activation_failed;
        let status = NodeUpdateStatus {
            catalog_generation: local.as_ref().map_or(0, |state| state.catalog_generation),
            last_check_at: unix_now(),
            result: if failed { "failed" } else { "success" },
            failure_category: failure
                .map(ComponentUpdateError::failure_category)
                .or_else(|| {
                    components
                        .iter()
                        .any(|component| component.state == "revoked_pending_restart")
                        .then_some("revoked")
                })
                .or_else(|| activation_failed.then_some("activation")),
            components,
        };
        let url = self.endpoint(&format!(
            "api/v1/node-components/nodes/{}/status",
            encode_segment(&self.node_id)
        ))?;
        let response = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&status)
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(ComponentUpdateError::HttpStatus(response.status().as_u16()));
        }
        Ok(())
    }

    fn validate_release(
        &self,
        release: &VerifiedComponentRelease,
    ) -> Result<(), ComponentUpdateError> {
        let payload = release.payload();
        let manifest: &ComponentManifest = &payload.manifest;
        if payload.target_triple != self.target_triple {
            return Err(ComponentUpdateError::Incompatible(format!(
                "target {} does not match node target {}",
                payload.target_triple, self.target_triple
            )));
        }
        if manifest.core_abi != CORE_ABI_VERSION {
            return Err(ComponentUpdateError::Incompatible(format!(
                "component ABI {} does not match node ABI {}",
                manifest.core_abi, CORE_ABI_VERSION
            )));
        }
        let core_version = semver::Version::parse(CORE_VERSION)
            .map_err(|error| ComponentUpdateError::Incompatible(error.to_string()))?;
        if !manifest.core_version_req.matches(&core_version) {
            return Err(ComponentUpdateError::Incompatible(format!(
                "core version {} does not satisfy {}",
                core_version, manifest.core_version_req
            )));
        }
        Ok(())
    }

    fn endpoint(&self, relative: &str) -> Result<Url, ComponentUpdateError> {
        self.base_url
            .join(relative)
            .map_err(|error| ComponentUpdateError::InvalidUrl(error.to_string()))
    }
}

impl ComponentUpdateError {
    fn failure_category(&self) -> &'static str {
        match self {
            Self::Client(_) | Self::InvalidUrl(_) => "network",
            Self::HttpStatus(_) => "http",
            Self::Catalog(_) | Self::CatalogTooLarge(_) => "catalog",
            Self::Incompatible(_) => "incompatible",
            Self::ResponseTooLarge(_) | Self::ArtifactTooLarge(_) => "download",
            Self::Store(_) => "storage",
        }
    }
}

async fn read_bounded(
    response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, ComponentUpdateError> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if body.len().saturating_add(chunk.len()) > limit {
            return Err(ComponentUpdateError::ResponseTooLarge(limit));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn encode_segment(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                output.push(byte as char)
            }
            _ => output.push_str(&format!("%{byte:02X}")),
        }
    }
    output
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}
