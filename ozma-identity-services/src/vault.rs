// SPDX-License-Identifier: AGPL-3.0-only
//! `vaultwarden.VaultwardenManager` behind the declared leases.
//!
//! The container runtime is a [`ContainerRuntime`]. Docker socket access is
//! root-equivalent on the host (VAULT-DOCKER), so the Docker CLI
//! ([`DockerCli`]) is **opt in twice**: the operator starts the process with
//! `--docker` (the `docker` device lease admitted by local policy) *and* the
//! setting `identity-services.vaultwarden.runtime` is `"docker"`. Otherwise
//! the runtime is [`NoRuntime`]: an enabled Vaultwarden is reported with
//! `error: "container runtime not admitted (VAULT-DOCKER)"` and nothing is
//! run. A supervised service template (service-dispatch, the VAULT-DOCKER
//! proposal) would be another implementation of the trait.
//!
//! Secrets: the admin token is sealed under the `vault-admin-token` lease
//! (`vaultwarden_admin_token.sealed` in the state directory; a legacy
//! plaintext `vaultwarden_admin_token.txt` there is sealed on first start
//! and removed) and the SSO client secret under `vault-oidc-client-secret`
//! (`vaultwarden_oidc.json`, so `POST /api/v1/vault/oidc` survives a
//! restart, which legacy did not). The container gets them as files
//! (`ADMIN_TOKEN_FILE`, `SSO_CLIENT_SECRET_FILE`, read by Vaultwarden's
//! `*_FILE` convention) from a 0700 directory mounted read-only, instead of
//! `docker run -e ADMIN_TOKEN=...`, which put them in the process list and
//! `docker inspect`. The files are still plaintext on the host for the
//! container's lifetime (VAULT-DOCKER stays open).
//!
//! Status, backup paths and the health loop follow legacy: `GET <port>/alive`
//! every 30 s, `last_healthy` is `time.monotonic()`, the container is left
//! running at stop.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use ozma_capability::CoreClient;
use serde_json::{json, Value};

use crate::config::VaultConfig;
use crate::core;

pub const CONTAINER_NAME: &str = "ozma-vaultwarden";
pub const IMAGE: &str = "vaultwarden/server:latest";
pub const SECRETS_MOUNT: &str = "/run/ozma-secrets";
pub const NOT_ADMITTED: &str = "container runtime not admitted (VAULT-DOCKER)";
const TOKEN_SEALED: &str = "vaultwarden_admin_token.sealed";
const TOKEN_LEGACY: &str = "vaultwarden_admin_token.txt";
const OIDC_FILE: &str = "vaultwarden_oidc.json";
const SECRETS_DIR: &str = "vaultwarden-secrets";

/// `docker run` as the manager builds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerSpec {
    pub name: String,
    pub image: String,
    /// `-v host:container[:ro]`
    pub volumes: Vec<String>,
    /// `-p`
    pub publish: String,
    pub env: Vec<String>,
}

impl ContainerSpec {
    /// The `docker run` argument list (after `docker`).
    pub fn run_args(&self) -> Vec<String> {
        let mut a: Vec<String> = ["run", "-d", "--name", &self.name, "--restart", "unless-stopped"].iter().map(|s| s.to_string()).collect();
        for v in &self.volumes {
            a.push("-v".into());
            a.push(v.clone());
        }
        a.push("-p".into());
        a.push(self.publish.clone());
        for e in &self.env {
            a.push("-e".into());
            a.push(e.clone());
        }
        a.push(self.image.clone());
        a
    }
}

#[async_trait]
pub trait ContainerRuntime: Send + Sync + 'static {
    /// Whether the runtime may be used at all (the lease is admitted).
    fn admitted(&self) -> bool {
        true
    }
    /// `docker info` succeeds.
    async fn available(&self) -> bool;
    /// The running container's short ID, or `None`.
    async fn running(&self, name: &str) -> Option<String>;
    /// `docker rm -f` (errors ignored).
    async fn remove(&self, name: &str);
    /// `docker run -d`: the container ID, or stderr.
    async fn run(&self, spec: &ContainerSpec) -> Result<String, String>;
}

/// No runtime admitted (the default).
pub struct NoRuntime;

#[async_trait]
impl ContainerRuntime for NoRuntime {
    fn admitted(&self) -> bool {
        false
    }
    async fn available(&self) -> bool {
        false
    }
    async fn running(&self, _name: &str) -> Option<String> {
        None
    }
    async fn remove(&self, _name: &str) {}
    async fn run(&self, _spec: &ContainerSpec) -> Result<String, String> {
        Err(NOT_ADMITTED.into())
    }
}

/// The Docker CLI (`docker` on `PATH` or a given binary), as legacy.
pub struct DockerCli {
    pub binary: String,
}

impl DockerCli {
    async fn exec(&self, args: &[String], capture: bool) -> Option<std::process::Output> {
        let mut c = tokio::process::Command::new(&self.binary);
        c.args(args).stdin(std::process::Stdio::null());
        if !capture {
            c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        }
        c.output().await.ok()
    }
}

#[async_trait]
impl ContainerRuntime for DockerCli {
    async fn available(&self) -> bool {
        self.exec(&["info".into()], false).await.is_some_and(|o| o.status.success())
    }

    async fn running(&self, name: &str) -> Option<String> {
        let o = self.exec(&["inspect".into(), "--format".into(), "{{.State.Running}}|{{.Id}}".into(), name.into()], true).await?;
        if !o.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&o.stdout);
        let parts: Vec<&str> = text.trim().split('|').collect();
        (parts.len() == 2 && parts[0] == "true").then(|| parts[1].chars().take(12).collect())
    }

    async fn remove(&self, name: &str) {
        let _ = self.exec(&["rm".into(), "-f".into(), name.into()], false).await;
    }

    async fn run(&self, spec: &ContainerSpec) -> Result<String, String> {
        let o = self.exec(&spec.run_args(), true).await.ok_or_else(|| "docker not found".to_string())?;
        if !o.status.success() {
            return Err(format!("docker run failed: {}", String::from_utf8_lossy(&o.stderr).trim()));
        }
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    }
}

/// A runtime that records the Docker commands and answers like the fixture
/// capture's fake (`info` 0, `inspect` not running, `rm` 0, `run` a fixed
/// ID). Tests and `--fake-docker`.
pub struct RecordingRuntime {
    pub commands: Mutex<Vec<Vec<String>>>,
    pub container_id: String,
    pub is_running: Mutex<Option<String>>,
}

impl RecordingRuntime {
    pub fn new(container_id: &str) -> Self {
        RecordingRuntime { commands: Mutex::new(Vec::new()), container_id: container_id.into(), is_running: Mutex::new(None) }
    }

    fn record(&self, args: Vec<String>) {
        let mut a = vec!["docker".to_string()];
        a.extend(args);
        crate::lock(&self.commands).push(a);
    }
}

#[async_trait]
impl ContainerRuntime for RecordingRuntime {
    async fn available(&self) -> bool {
        self.record(vec!["info".into()]);
        true
    }
    async fn running(&self, name: &str) -> Option<String> {
        self.record(vec!["inspect".into(), "--format".into(), "{{.State.Running}}|{{.Id}}".into(), name.into()]);
        crate::lock(&self.is_running).clone()
    }
    async fn remove(&self, name: &str) {
        self.record(vec!["rm".into(), "-f".into(), name.into()]);
    }
    async fn run(&self, spec: &ContainerSpec) -> Result<String, String> {
        self.record(spec.run_args());
        Ok(self.container_id.clone())
    }
}

/// `VaultwardenStatus`.
#[derive(Debug, Clone, Default)]
pub struct Status {
    pub running: bool,
    pub container_id: String,
    pub port: u16,
    pub version: String,
    pub admin_panel_url: String,
    pub vault_url: String,
    pub oidc_enabled: bool,
    pub last_healthy: f64,
    pub error: String,
}

pub struct VaultManager {
    cfg: Mutex<VaultConfig>,
    status: Mutex<Status>,
    runtime: Arc<dyn ContainerRuntime>,
    state_dir: Option<PathBuf>,
    default_data_dir: PathBuf,
    /// The SSO client secret when it could not be sealed (in memory only,
    /// as legacy).
    oidc_plain: Mutex<Option<zeroize::Zeroizing<String>>>,
    pub start_timeout: Duration,
    pub health_interval: Duration,
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

impl VaultManager {
    pub fn new(cfg: VaultConfig, runtime: Arc<dyn ContainerRuntime>, state_dir: Option<PathBuf>, default_data_dir: PathBuf) -> Self {
        VaultManager {
            cfg: Mutex::new(cfg),
            status: Mutex::new(Status::default()),
            runtime,
            state_dir,
            default_data_dir,
            oidc_plain: Mutex::new(None),
            start_timeout: Duration::from_secs(30),
            health_interval: Duration::from_secs(30),
        }
    }

    pub fn set_config(&self, cfg: VaultConfig) {
        *crate::lock(&self.cfg) = cfg;
    }

    pub fn config(&self) -> VaultConfig {
        crate::lock(&self.cfg).clone()
    }

    pub fn data_dir(&self) -> PathBuf {
        let c = crate::lock(&self.cfg);
        if c.data_dir.is_empty() {
            self.default_data_dir.clone()
        } else {
            PathBuf::from(&c.data_dir)
        }
    }

    /// `get_status()` plus the route's `status` member.
    pub fn status_value(&self) -> Value {
        let s = crate::lock(&self.status).clone();
        json!({
            "running": s.running,
            "container_id": s.container_id,
            "port": s.port,
            "version": s.version,
            "admin_panel_url": s.admin_panel_url,
            "vault_url": s.vault_url,
            "oidc_enabled": s.oidc_enabled,
            "last_healthy": crate::pyextra::float_value(s.last_healthy),
            "error": s.error,
            "status": if s.running { "running" } else { "stopped" },
        })
    }

    /// `backup_paths()`: host paths under the data directory
    /// (VAULT-BACKUP-PATHS stays open).
    pub fn backup_paths(&self) -> Vec<String> {
        let d = self.data_dir();
        ["db.sqlite3", "db.sqlite3-wal", "db.sqlite3-shm", "attachments", "sends", "rsa_key.pem", "rsa_key.pub.pem"]
            .iter()
            .map(|f| d.join(f).to_string_lossy().into_owned())
            .collect()
    }

    /// Load the persisted SSO settings (`vaultwarden_oidc.json`).
    pub fn load_persisted(&self) {
        let Some(dir) = &self.state_dir else { return };
        let Ok(raw) = std::fs::read(dir.join(OIDC_FILE)) else { return };
        let Ok(v) = serde_json::from_slice::<Value>(&raw) else {
            tracing::warn!("{OIDC_FILE} is not JSON; ignored");
            return;
        };
        let mut c = crate::lock(&self.cfg);
        c.oidc_enabled = true;
        c.oidc_client_id = v.get("client_id").and_then(Value::as_str).unwrap_or("").into();
        c.oidc_issuer_url = v.get("issuer_url").and_then(Value::as_str).unwrap_or("").into();
        c.oidc_client_secret_sealed = v.get("client_secret_sealed").and_then(Value::as_str).map(str::to_string);
    }

    /// `configure_oidc`: takes effect when the container is recreated. The
    /// secret is sealed and persisted under `vault-oidc-client-secret`.
    pub async fn configure_oidc(&self, core: &CoreClient, client_id: &str, client_secret: &str, issuer_url: &str) {
        let sealed = match core::seal(core, core::LEASE_VAULT_OIDC_SECRET, client_secret.as_bytes(), &core::aad("vaultwarden/sso_client_secret")).await {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::warn!("SSO client secret not sealed ({}); kept in memory only", ozma_capability::fault::fault_name(e.fault));
                None
            }
        };
        {
            let mut c = crate::lock(&self.cfg);
            c.oidc_enabled = true;
            c.oidc_client_id = client_id.into();
            c.oidc_issuer_url = issuer_url.into();
            c.oidc_client_secret_sealed = sealed.clone();
        }
        *crate::lock(&self.oidc_plain) = sealed.is_none().then(|| zeroize::Zeroizing::new(client_secret.to_string()));
        crate::lock(&self.status).oidc_enabled = true;
        if let (Some(dir), Some(s)) = (&self.state_dir, sealed) {
            let doc = json!({"client_id": client_id, "issuer_url": issuer_url, "client_secret_sealed": s});
            if let Err(e) = std::fs::create_dir_all(dir).and_then(|_| write_private(&dir.join(OIDC_FILE), doc.to_string().as_bytes())) {
                tracing::warn!("{OIDC_FILE} not written: {e}");
            }
        }
    }

    async fn admin_token(&self, core: &CoreClient) -> Result<zeroize::Zeroizing<String>, String> {
        let aad = core::aad("vaultwarden/admin_token");
        let open = |sealed: String| {
            let aad = aad.clone();
            async move {
                core::unseal(core, core::LEASE_VAULT_ADMIN_TOKEN, &sealed, &aad)
                    .await
                    .map(|p| zeroize::Zeroizing::new(String::from_utf8_lossy(&p).trim().to_string()))
                    .map_err(|e| format!("admin token not opened: {}", ozma_capability::fault::fault_name(e.fault)))
            }
        };
        let configured = crate::lock(&self.cfg).admin_token_sealed.clone();
        if let Some(s) = configured {
            return open(s).await;
        }
        let dir = self.state_dir.as_ref().ok_or("Vaultwarden needs a state directory for its admin token")?;
        if let Ok(raw) = std::fs::read(dir.join(TOKEN_SEALED)) {
            if let Some(s) = serde_json::from_slice::<Value>(&raw).ok().and_then(|v| v.get("sealed").and_then(Value::as_str).map(str::to_string)) {
                return open(s).await;
            }
        }
        let legacy = dir.join(TOKEN_LEGACY);
        let token = match std::fs::read_to_string(&legacy).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
            Some(t) => zeroize::Zeroizing::new(t),
            None => zeroize::Zeroizing::new(crate::util::token_urlsafe(32)),
        };
        let sealed = core::seal(core, core::LEASE_VAULT_ADMIN_TOKEN, token.as_bytes(), &aad)
            .await
            .map_err(|e| format!("admin token not sealed: {}", ozma_capability::fault::fault_name(e.fault)))?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        write_private(&dir.join(TOKEN_SEALED), json!({"sealed": sealed}).to_string().as_bytes()).map_err(|e| e.to_string())?;
        if legacy.exists() {
            let _ = std::fs::remove_file(&legacy);
            tracing::info!("Sealed the legacy Vaultwarden admin token and removed {TOKEN_LEGACY}");
        } else {
            tracing::info!("Generated Vaultwarden admin token (sealed)");
        }
        Ok(token)
    }

    async fn oidc_secret(&self, core: &CoreClient) -> Option<zeroize::Zeroizing<String>> {
        let plain = crate::lock(&self.oidc_plain).clone();
        if plain.is_some() {
            return plain;
        }
        let sealed = crate::lock(&self.cfg).oidc_client_secret_sealed.clone()?;
        match core::unseal(core, core::LEASE_VAULT_OIDC_SECRET, &sealed, &core::aad("vaultwarden/sso_client_secret")).await {
            Ok(p) => Some(zeroize::Zeroizing::new(String::from_utf8_lossy(&p).into_owned())),
            Err(e) => {
                tracing::warn!("SSO client secret not opened: {}", ozma_capability::fault::fault_name(e.fault));
                None
            }
        }
    }

    fn secrets_dir(&self) -> Result<PathBuf, String> {
        use std::os::unix::fs::PermissionsExt;
        let dir = self.state_dir.as_ref().ok_or("Vaultwarden needs a state directory for its secrets")?.join(SECRETS_DIR);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
        Ok(dir)
    }

    /// `start()`: everything up to the first healthy answer. The caller
    /// runs [`VaultManager::health_loop`] afterwards.
    pub async fn start(&self, core: &CoreClient) -> bool {
        let cfg = self.config();
        if !cfg.enabled {
            tracing::debug!("Vaultwarden disabled — skipping");
            return false;
        }
        if !cfg.docker || !self.runtime.admitted() {
            tracing::warn!("Vaultwarden enabled but no container runtime is admitted (VAULT-DOCKER); not started");
            crate::lock(&self.status).error = NOT_ADMITTED.into();
            return false;
        }
        if !self.runtime.available().await {
            tracing::warn!("Docker not found — Vaultwarden requires Docker; skipping");
            return false;
        }
        let data_dir = self.data_dir();
        if let Err(e) = std::fs::create_dir_all(&data_dir) {
            crate::lock(&self.status).error = e.to_string();
            return false;
        }
        let token = match self.admin_token(core).await {
            Ok(t) => t,
            Err(e) => {
                tracing::error!("Failed to start Vaultwarden container: {e}");
                crate::lock(&self.status).error = e;
                return false;
            }
        };
        if let Err(e) = self.ensure_container(core, &cfg, &data_dir, &token).await {
            tracing::error!("Failed to start Vaultwarden container: {e}");
            crate::lock(&self.status).error = e;
            return false;
        }
        if !self.wait_healthy(cfg.port).await {
            tracing::error!("Vaultwarden container did not become healthy within {:?}", self.start_timeout);
            crate::lock(&self.status).error = "container did not become healthy".into();
            return false;
        }
        let mut s = crate::lock(&self.status);
        s.port = cfg.port;
        s.admin_panel_url = format!("http://localhost:{}/admin", cfg.port);
        s.vault_url = format!("http://localhost:{}", cfg.port);
        s.oidc_enabled = cfg.oidc_enabled;
        tracing::info!("Vaultwarden running on port {}", cfg.port);
        true
    }

    async fn ensure_container(&self, core: &CoreClient, cfg: &VaultConfig, data_dir: &Path, token: &str) -> Result<(), String> {
        if let Some(id) = self.runtime.running(CONTAINER_NAME).await {
            let mut s = crate::lock(&self.status);
            s.running = true;
            s.container_id = id;
            return Ok(());
        }
        self.runtime.remove(CONTAINER_NAME).await;
        let secrets = self.secrets_dir()?;
        write_private(&secrets.join("admin_token"), token.as_bytes()).map_err(|e| e.to_string())?;
        let mut env = vec![
            format!("ROCKET_PORT={}", cfg.port),
            format!("ADMIN_TOKEN_FILE={SECRETS_MOUNT}/admin_token"),
            "WEBSOCKET_ENABLED=true".into(),
            format!("SIGNUPS_ALLOWED={}", if cfg.signup_disabled { "false" } else { "true" }),
            format!("ORG_CREATION_USERS={}", if cfg.org_creation_disabled { "none" } else { "" }),
        ];
        let _ = std::fs::remove_file(secrets.join("sso_client_secret"));
        if cfg.oidc_enabled && !cfg.oidc_client_id.is_empty() {
            let secret = self.oidc_secret(core).await.unwrap_or_default();
            write_private(&secrets.join("sso_client_secret"), secret.as_bytes()).map_err(|e| e.to_string())?;
            env.extend([
                "SSO_ENABLED=true".to_string(),
                format!("SSO_CLIENT_ID={}", cfg.oidc_client_id),
                format!("SSO_CLIENT_SECRET_FILE={SECRETS_MOUNT}/sso_client_secret"),
                format!("SSO_AUTHORITY={}", cfg.oidc_issuer_url),
                "SSO_ONLY=false".into(),
            ]);
        }
        let spec = ContainerSpec {
            name: CONTAINER_NAME.into(),
            image: IMAGE.into(),
            volumes: vec![format!("{}:/data", data_dir.display()), format!("{}:{SECRETS_MOUNT}:ro", secrets.display())],
            publish: format!("127.0.0.1:{}:{}", cfg.port, cfg.port),
            env,
        };
        let id = self.runtime.run(&spec).await?;
        tracing::info!("Started Vaultwarden container: {}", id.chars().take(12).collect::<String>());
        crate::lock(&self.status).container_id = id;
        Ok(())
    }

    async fn healthy(port: u16, timeout: Duration) -> bool {
        let url = format!("http://localhost:{port}/alive");
        matches!(crate::net::request("GET", &url, &[], Bytes::new(), timeout, 64 * 1024).await, Ok(a) if (200..400).contains(&a.status))
    }

    async fn wait_healthy(&self, port: u16) -> bool {
        let deadline = tokio::time::Instant::now() + self.start_timeout;
        while tokio::time::Instant::now() < deadline {
            if Self::healthy(port, Duration::from_secs(2)).await {
                let mut s = crate::lock(&self.status);
                s.running = true;
                s.last_healthy = crate::util::monotonic();
                return true;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        false
    }

    /// One `_health_loop` round.
    pub async fn check_health(&self) {
        let port = crate::lock(&self.cfg).port;
        let ok = Self::healthy(port, Duration::from_secs(5)).await;
        let mut s = crate::lock(&self.status);
        if ok {
            s.running = true;
            s.last_healthy = crate::util::monotonic();
            s.error.clear();
        } else {
            s.running = false;
            s.error = "health check failed".into();
            tracing::warn!("Vaultwarden health check failed — container may have crashed");
        }
    }

    /// `_health_loop`: every `health_interval`.
    pub async fn health_loop(self: Arc<Self>) {
        loop {
            tokio::time::sleep(self.health_interval).await;
            self.check_health().await;
        }
    }
}
