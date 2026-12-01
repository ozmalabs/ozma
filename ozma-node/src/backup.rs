// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Opt-in Restic backup provider (local and bounded cloud/app targets).
//!
//! * Local repositories (`--backup-repo PATH`) must be absolute local paths.
//! * Cloud repositories (`s3:`, `b2:`, `rclone:`, `rest:`) are strictly
//!   validated against malformed URIs, shell metacharacters, unsafe schemes,
//!   and SSRF/private-network hosts.
//! * `--backup-password-file PATH` must be an absolute regular file owned by the
//!   operator and mode `0600`. The password is handed to restic through
//!   `RESTIC_PASSWORD_FILE`; it is never placed in argv, logs, or status JSON.
//! * Cloud credentials are injected only via structured environment variables
//!   and are redacted from `Debug`, logs, and API responses.
//! * `--backup-source PATH` and configured app profiles / `app_data_root`
//!   presets are the complete allow-list for backup paths; whole-system roots
//!   and path traversals are rejected.
//! * `--backup-restore-dir PATH` is repeatable and is the complete allow-list for
//!   restore targets. Restores cannot escape these roots (including through
//!   symlinks or `..`).
//!
//! The restic process is started directly (no shell), with a cleared
//! environment and only the repository/password-file/cloud-credential variables
//! this module sets. Operations are serialised, output is bounded, and every
//! failure is a typed [`BackupError`].

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tower_http::limit::RequestBodyLimitLayer;

/// Maximum number of configured backup source roots.
pub const MAX_SOURCES: usize = 16;
/// Maximum number of configured restore roots.
pub const MAX_RESTORE_ROOTS: usize = 8;
/// Maximum number of explicit paths accepted by one run request.
pub const MAX_RUN_PATHS: usize = 16;
/// Maximum number of tags accepted by one run request.
pub const MAX_TAGS: usize = 8;
/// Maximum tag length.
pub const MAX_TAG_LEN: usize = 64;
/// Maximum path length accepted from a request or flag.
pub const MAX_PATH_LEN: usize = 4096;
/// Default snapshot list size.
pub const DEFAULT_SNAPSHOT_LIMIT: usize = 20;
/// Maximum snapshot list size.
pub const MAX_SNAPSHOT_LIMIT: usize = 100;
/// Maximum JSON request size accepted by backup control routes.
///
/// The individual fields are bounded below, but Axum must reject oversized
/// JSON before deserializing it so an unauthenticated or misbehaving client
/// cannot make the node buffer arbitrary request bodies.
pub const MAX_REQUEST_BODY_BYTES: usize = 256 * 1024;
/// Maximum stdout retained from a restic invocation.
const MAX_STDOUT_BYTES: usize = 4 * 1024 * 1024;
/// Maximum stderr retained from a restic invocation.
const MAX_STDERR_BYTES: usize = 8 * 1024;
/// Maximum length of an error detail copied into a response.
const MAX_ERROR_DETAIL: usize = 500;
/// Maximum length of a cloud credential value.
const MAX_CREDENTIAL_LEN: usize = 4096;
/// Maximum number of configured app backup profiles.
pub const MAX_APP_PROFILES: usize = 32;
/// Maximum accepted password file size.
const MAX_PASSWORD_FILE_BYTES: u64 = 4096;

/// Whole-directory roots that are never accepted as a backup source or restore
/// root. Subdirectories are allowed; naming `/etc` or `/home` itself is not.
const DENIED_ROOTS: &[&str] = &[
    "/", "/home", "/root", "/etc", "/usr", "/var", "/boot", "/dev", "/proc", "/sys", "/run",
    "/bin", "/sbin", "/lib", "/lib64", "/opt", "/srv", "/tmp",
];

/// Timeouts for each restic operation.
#[derive(Debug, Clone)]
pub struct BackupTimeouts {
    pub init: Duration,
    pub run: Duration,
    pub snapshots: Duration,
    pub restore: Duration,
    pub forget: Duration,
    pub stats: Duration,
    pub check: Duration,
    pub estimate: Duration,
}

impl Default for BackupTimeouts {
    fn default() -> Self {
        Self {
            init: Duration::from_secs(60),
            run: Duration::from_secs(60 * 60),
            snapshots: Duration::from_secs(30),
            restore: Duration::from_secs(60 * 60),
            forget: Duration::from_secs(30 * 60),
            stats: Duration::from_secs(5 * 60),
            check: Duration::from_secs(60 * 60),
            estimate: Duration::from_secs(60 * 60),
        }
    }
}

/// Validated cloud Restic repository target (`s3:`, `b2:`, `rclone:`, `rest:`).
/// Never stores embedded credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudRepoTarget {
    S3 {
        endpoint: String,
        bucket: String,
        prefix: Option<String>,
        uri: String,
    },
    B2 {
        bucket: String,
        prefix: Option<String>,
        uri: String,
    },
    Rclone {
        remote: String,
        path: String,
        uri: String,
    },
    Rest {
        host: String,
        port: Option<u16>,
        path: String,
        /// Sanitized `rest:https://host[:port][/path]` without userinfo.
        uri: String,
    },
}

impl CloudRepoTarget {
    /// Returns the sanitized, secret-free repository URI.
    pub fn uri(&self) -> &str {
        match self {
            Self::S3 { uri, .. }
            | Self::B2 { uri, .. }
            | Self::Rclone { uri, .. }
            | Self::Rest { uri, .. } => uri,
        }
    }

    /// Returns the backend scheme name (`"s3"`, `"b2"`, `"rclone"`, `"rest"`).
    pub fn scheme(&self) -> &'static str {
        match self {
            Self::S3 { .. } => "s3",
            Self::B2 { .. } => "b2",
            Self::Rclone { .. } => "rclone",
            Self::Rest { .. } => "rest",
        }
    }
}

/// Structured cloud credentials injected into restic's cleared environment.
/// Secrets are redacted in [`fmt::Debug`] and never serialized in API responses.
#[derive(Clone, PartialEq, Eq)]
pub enum CloudCredentials {
    S3 {
        access_key_id: String,
        secret_access_key: String,
        session_token: Option<String>,
        region: Option<String>,
    },
    B2 {
        account_id: String,
        account_key: String,
    },
    Rclone {
        remote_name: String,
        remote_type: String,
        options: BTreeMap<String, String>,
    },
    Rest {
        username: String,
        password: String,
    },
}

impl fmt::Debug for CloudCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::S3 { region, .. } => f
                .debug_struct("S3")
                .field("access_key_id", &"[REDACTED]")
                .field("secret_access_key", &"[REDACTED]")
                .field("session_token", &"[REDACTED]")
                .field("region", region)
                .finish(),
            Self::B2 { .. } => f
                .debug_struct("B2")
                .field("account_id", &"[REDACTED]")
                .field("account_key", &"[REDACTED]")
                .finish(),
            Self::Rclone {
                remote_name,
                remote_type,
                options,
            } => f
                .debug_struct("Rclone")
                .field("remote_name", remote_name)
                .field("remote_type", remote_type)
                .field("option_keys", &options.keys().collect::<Vec<_>>())
                .finish(),
            Self::Rest { .. } => f
                .debug_struct("Rest")
                .field("username", &"[REDACTED]")
                .field("password", &"[REDACTED]")
                .finish(),
        }
    }
}

impl CloudCredentials {
    fn secret_values(&self) -> Vec<&str> {
        let mut out = Vec::new();
        match self {
            Self::S3 {
                access_key_id,
                secret_access_key,
                session_token,
                ..
            } => {
                out.push(access_key_id.as_str());
                out.push(secret_access_key.as_str());
                if let Some(token) = session_token {
                    out.push(token.as_str());
                }
            }
            Self::B2 {
                account_id,
                account_key,
            } => {
                out.push(account_id.as_str());
                out.push(account_key.as_str());
            }
            Self::Rclone { options, .. } => {
                for value in options.values() {
                    out.push(value.as_str());
                }
            }
            Self::Rest { username, password } => {
                out.push(username.as_str());
                out.push(password.as_str());
            }
        }
        out
    }

    fn to_env(&self) -> Vec<(String, String)> {
        let mut env = Vec::new();
        match self {
            Self::S3 {
                access_key_id,
                secret_access_key,
                session_token,
                region,
            } => {
                env.push(("AWS_ACCESS_KEY_ID".to_owned(), access_key_id.clone()));
                env.push((
                    "AWS_SECRET_ACCESS_KEY".to_owned(),
                    secret_access_key.clone(),
                ));
                if let Some(token) = session_token {
                    env.push(("AWS_SESSION_TOKEN".to_owned(), token.clone()));
                }
                if let Some(region) = region {
                    env.push(("AWS_DEFAULT_REGION".to_owned(), region.clone()));
                }
            }
            Self::B2 {
                account_id,
                account_key,
            } => {
                env.push(("B2_ACCOUNT_ID".to_owned(), account_id.clone()));
                env.push(("B2_ACCOUNT_KEY".to_owned(), account_key.clone()));
            }
            Self::Rclone {
                remote_name,
                remote_type,
                options,
            } => {
                let prefix = format!(
                    "RCLONE_CONFIG_{}_",
                    remote_name.to_ascii_uppercase().replace('-', "_")
                );
                env.push((format!("{prefix}TYPE"), remote_type.clone()));
                for (key, value) in options {
                    let normalized_key = key.to_ascii_uppercase().replace('-', "_");
                    env.push((format!("{prefix}{normalized_key}"), value.clone()));
                }
            }
            Self::Rest { username, password } => {
                env.push(("RESTIC_REST_USERNAME".to_owned(), username.clone()));
                env.push(("RESTIC_REST_PASSWORD".to_owned(), password.clone()));
            }
        }
        env
    }
}

/// Validated backup configuration (local or cloud repository, plus optional
/// app-specific backup target profiles).
#[derive(Debug, Clone)]
pub struct BackupConfig {
    pub repo: PathBuf,
    pub cloud_repo: Option<String>,
    pub cloud_credentials: Option<CloudCredentials>,
    pub password_file: PathBuf,
    pub sources: Vec<PathBuf>,
    pub restore_roots: Vec<PathBuf>,
    pub app_profiles: BTreeMap<String, PathBuf>,
    pub app_data_root: Option<PathBuf>,
    pub restic_bin: PathBuf,
    pub timeouts: BackupTimeouts,
}

impl BackupConfig {
    /// Build a local repository config with the default `restic` binary and timeouts.
    pub fn local(
        repo: PathBuf,
        password_file: PathBuf,
        sources: Vec<PathBuf>,
        restore_roots: Vec<PathBuf>,
    ) -> Self {
        Self {
            repo,
            cloud_repo: None,
            cloud_credentials: None,
            password_file,
            sources,
            restore_roots,
            app_profiles: BTreeMap::new(),
            app_data_root: None,
            restic_bin: PathBuf::from("restic"),
            timeouts: BackupTimeouts::default(),
        }
    }

    /// Build a cloud repository config (`s3:`, `b2:`, `rclone:`, `rest:`) with
    /// structured credentials and the default `restic` binary and timeouts.
    pub fn cloud(
        cloud_repo: impl Into<String>,
        cloud_credentials: Option<CloudCredentials>,
        password_file: PathBuf,
        sources: Vec<PathBuf>,
        restore_roots: Vec<PathBuf>,
    ) -> Self {
        Self {
            repo: PathBuf::new(),
            cloud_repo: Some(cloud_repo.into()),
            cloud_credentials,
            password_file,
            sources,
            restore_roots,
            app_profiles: BTreeMap::new(),
            app_data_root: None,
            restic_bin: PathBuf::from("restic"),
            timeouts: BackupTimeouts::default(),
        }
    }

    /// Attach explicit app-specific backup profile directories.
    pub fn with_app_profiles(mut self, app_profiles: BTreeMap<String, PathBuf>) -> Self {
        self.app_profiles = app_profiles;
        self
    }

    /// Attach a bounded root directory for built-in app preset resolution.
    pub fn with_app_data_root(mut self, app_data_root: PathBuf) -> Self {
        self.app_data_root = Some(app_data_root);
        self
    }
}

/// Typed backup failure. The HTTP representation never contains the password or
/// the password file contents.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("the restic binary {program:?} is not available")]
    MissingBinary { program: String },
    #[error("backup is not configured on this node")]
    NotConfigured,
    #[error("the backup repository must be an absolute local path or valid cloud target (s3:, b2:, rclone:, rest:)")]
    InvalidRepo,
    #[error("the cloud backup credentials are invalid or do not match the repository scheme")]
    InvalidCredentials,
    #[error("the backup password file is missing, empty, or not a regular file")]
    InvalidPasswordFile,
    #[error("the backup password file must be mode 0600 and not a symlink")]
    PasswordPermissions,
    #[error("the backup repository has not been initialized")]
    Uninitialized,
    #[error("restic rejected the backup password")]
    PasswordRejected,
    #[error("permission denied while accessing a backup path")]
    PermissionDenied,
    #[error("no backup source roots are configured")]
    NoSources,
    #[error("the path is outside the configured backup allow-list")]
    PathNotAllowed,
    #[error("the requested app backup profile is unknown or invalid")]
    UnknownAppProfile,
    #[error("no restore roots are configured")]
    RestoreNotConfigured,
    #[error("the restore target escapes the configured restore roots")]
    RestoreEscape,
    #[error("the restore target is required")]
    RestoreTargetRequired,
    #[error("the snapshot id is invalid")]
    InvalidSnapshot,
    #[error("the snapshot does not exist")]
    SnapshotNotFound,
    #[error("the tag is invalid")]
    InvalidTag,
    #[error("the request mode is not supported by the local provider")]
    UnsupportedMode,
    #[error("the read-data subset must be between 1 and 5 percent")]
    InvalidSubset,
    #[error("this restic version cannot produce a dry-run size estimate")]
    EstimateUnsupported,
    #[error("another backup operation is already running")]
    Busy,
    #[error("restic {operation} failed: {detail}")]
    ResticFailed {
        operation: &'static str,
        detail: String,
    },
    #[error("restic {operation} timed out")]
    Timeout { operation: &'static str },
    #[error("backup I/O failed")]
    Io,
}

impl BackupError {
    /// Stable machine-readable error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::MissingBinary { .. } => "backup.restic-missing",
            Self::NotConfigured => "backup.not-configured",
            Self::InvalidRepo => "backup.repo-invalid",
            Self::InvalidCredentials => "backup.credentials-invalid",
            Self::InvalidPasswordFile => "backup.password-file",
            Self::PasswordPermissions => "backup.password-permissions",
            Self::Uninitialized => "backup.repo-uninitialized",
            Self::PasswordRejected => "backup.password-rejected",
            Self::PermissionDenied => "backup.permission",
            Self::NoSources => "backup.no-sources",
            Self::PathNotAllowed => "backup.path-not-allowed",
            Self::UnknownAppProfile => "backup.app-profile-unknown",
            Self::RestoreNotConfigured => "backup.restore-not-configured",
            Self::RestoreEscape => "backup.restore-path-denied",
            Self::RestoreTargetRequired => "backup.restore-target-required",
            Self::InvalidSnapshot => "backup.snapshot-invalid",
            Self::SnapshotNotFound => "backup.snapshot-not-found",
            Self::InvalidTag => "backup.tag-invalid",
            Self::UnsupportedMode => "backup.mode-unsupported",
            Self::InvalidSubset => "backup.subset-invalid",
            Self::EstimateUnsupported => "backup.estimate-unsupported",
            Self::Busy => "backup.busy",
            Self::ResticFailed { .. } => "backup.restic-failed",
            Self::Timeout { .. } => "backup.timeout",
            Self::Io => "backup.io",
        }
    }

    /// HTTP status for this failure.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Busy => StatusCode::CONFLICT,
            Self::Uninitialized => StatusCode::CONFLICT,
            Self::SnapshotNotFound => StatusCode::NOT_FOUND,
            Self::PermissionDenied | Self::PasswordPermissions | Self::RestoreEscape => {
                StatusCode::FORBIDDEN
            }
            Self::UnsupportedMode | Self::EstimateUnsupported => StatusCode::NOT_IMPLEMENTED,
            Self::MissingBinary { .. } | Self::NotConfigured | Self::RestoreNotConfigured => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::Timeout { .. } => StatusCode::GATEWAY_TIMEOUT,
            Self::ResticFailed { .. } => StatusCode::BAD_GATEWAY,
            Self::Io => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::BAD_REQUEST,
        }
    }

    /// Operator-facing remediation text.
    pub fn remediation(&self) -> &'static str {
        match self {
            Self::MissingBinary { .. } => {
                "Install restic on this node or point --backup-restic at an executable."
            }
            Self::NotConfigured => {
                "Start the node with --backup-repo and --backup-password-file to enable local backups."
            }
            Self::InvalidRepo => {
                "Use an absolute local repository path or a valid s3:/b2:/rclone:/rest: URI."
            }
            Self::InvalidCredentials => {
                "Provide valid, non-empty cloud credentials matching the repository scheme."
            }
            Self::InvalidPasswordFile => {
                "Create an absolute regular password file readable by the node user."
            }
            Self::PasswordPermissions => {
                "Run chmod 600 on the password file and replace any symlink with a regular file."
            }
            Self::Uninitialized => "Call POST /backup/init once for this repository.",
            Self::PasswordRejected => {
                "Use the password file that was used to initialize this repository."
            }
            Self::PermissionDenied => {
                "Check ownership and permissions on the repository, password file, and requested paths."
            }
            Self::NoSources => {
                "Restart with at least one --backup-source allow-listed absolute directory."
            }
            Self::PathNotAllowed => {
                "Only paths equal to or below a configured --backup-source root can be backed up."
            }
            Self::UnknownAppProfile => {
                "Use a configured app profile name or a known preset under app_data_root."
            }
            Self::RestoreNotConfigured => {
                "Restart with --backup-restore-dir before requesting a restore."
            }
            Self::RestoreEscape => {
                "Choose a target below a configured --backup-restore-dir; symlinks and '..' are rejected."
            }
            Self::RestoreTargetRequired => {
                "Send an absolute target_path below a configured --backup-restore-dir."
            }
            Self::InvalidSnapshot => {
                "Use a restic snapshot id (8-64 hex characters) or 'latest' for restore."
            }
            Self::SnapshotNotFound => "List snapshots before deleting one.",
            Self::InvalidTag => {
                "Tags are limited to 64 characters from [A-Za-z0-9._-] and at most 8 per run."
            }
            Self::UnsupportedMode => {
                "The local provider supports smart/files/manual selection over --backup-source roots only."
            }
            Self::InvalidSubset => {
                "Send read_data_percent between 1 and 5, or a read_data_subset of '1%'..'5%'."
            }
            Self::EstimateUnsupported => {
                "Upgrade restic to a version that supports backup --dry-run --json."
            }
            Self::Busy => "Wait for the running backup/restore operation to finish.",
            Self::ResticFailed { .. } => {
                "Inspect the node log and the repository state; no snapshot was reported as successful."
            }
            Self::Timeout { .. } => "Retry with a smaller source set or a shorter operation.",
            Self::Io => "Inspect the local filesystem and node log.",
        }
    }

    fn body(&self) -> Value {
        json!({
            "ok": false,
            "supported": true,
            "code": self.code(),
            "error": self.to_string(),
            "remediation": self.remediation(),
        })
    }
}

impl IntoResponse for BackupError {
    fn into_response(self) -> Response {
        let status = self.status();
        let mut response = (status, Json(self.body())).into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
        response
    }
}

/// One direct restic invocation. The fake runner in tests records this exact
/// structure, so argv and environment assertions exercise production code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResticInvocation {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub timeout: Duration,
    pub max_stdout: usize,
}

/// Bounded result of one restic invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResticOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
}

/// Runner abstraction. Production uses [`SystemResticRunner`]; tests inject a
/// fake and can inspect the exact argv/environment or return typed failures.
#[async_trait]
pub trait ResticRunner: Send + Sync {
    /// Resolve the configured binary to an executable path.
    fn resolve(&self, configured: &Path) -> Result<PathBuf, BackupError>;

    /// Run one invocation. Implementations must bound both output streams and
    /// kill the child on timeout.
    async fn invoke(&self, invocation: ResticInvocation) -> Result<ResticOutput, BackupError>;
}

/// Production restic runner: direct exec, cleared environment, bounded output.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemResticRunner;

#[async_trait]
impl ResticRunner for SystemResticRunner {
    fn resolve(&self, configured: &Path) -> Result<PathBuf, BackupError> {
        resolve_program(configured)
    }

    async fn invoke(&self, invocation: ResticInvocation) -> Result<ResticOutput, BackupError> {
        run_system(invocation).await
    }
}

/// A configured, cloneable local backup service.
#[derive(Clone)]
pub struct BackupService {
    inner: Arc<BackupInner>,
}

struct BackupInner {
    config: BackupConfig,
    cloud_target: Option<CloudRepoTarget>,
    runner: Arc<dyn ResticRunner>,
    operation: tokio::sync::Mutex<()>,
    status: std::sync::Mutex<RuntimeStatus>,
}

#[derive(Debug, Clone, Default)]
struct RuntimeStatus {
    last_run_at: Option<u64>,
    last_success_at: Option<u64>,
    last_failure_at: Option<u64>,
    last_error: Option<String>,
    last_snapshot_id: Option<String>,
}

impl BackupService {
    /// Build a service with the production runner.
    pub fn new(config: BackupConfig) -> Result<Self, BackupError> {
        Self::with_runner(config, Arc::new(SystemResticRunner))
    }

    /// Build a service with an injected runner (tests, or a future wrapper).
    pub fn with_runner(
        config: BackupConfig,
        runner: Arc<dyn ResticRunner>,
    ) -> Result<Self, BackupError> {
        let (config, cloud_target) = validate_config(config)?;
        Ok(Self {
            inner: Arc::new(BackupInner {
                config,
                cloud_target,
                runner,
                operation: tokio::sync::Mutex::new(()),
                status: std::sync::Mutex::new(RuntimeStatus::default()),
            }),
        })
    }

    pub fn config(&self) -> &BackupConfig {
        &self.inner.config
    }

    /// Returns the validated cloud repository target, if configured.
    pub fn cloud_target(&self) -> Option<&CloudRepoTarget> {
        self.inner.cloud_target.as_ref()
    }

    fn is_cloud(&self) -> bool {
        self.inner.cloud_target.is_some()
    }

    fn repo_display(&self) -> String {
        match &self.inner.cloud_target {
            Some(target) => target.uri().to_owned(),
            None => self.inner.config.repo.display().to_string(),
        }
    }

    fn ensure_local_repo_ready(&self) -> Result<(), BackupError> {
        if self.inner.cloud_target.is_none() && !repo_initialized(&self.inner.config.repo) {
            return Err(BackupError::Uninitialized);
        }
        Ok(())
    }

    fn resolve_program(&self) -> Result<PathBuf, BackupError> {
        self.inner.runner.resolve(&self.inner.config.restic_bin)
    }

    /// `GET /backup/status`.
    pub async fn status(&self) -> Result<Value, BackupError> {
        validate_password_file(&self.inner.config.password_file)?;
        let program = self.resolve_program()?;
        let runtime = self.runtime_status();

        let mut last_snapshot = Value::Null;
        let mut snapshot_error = Value::Null;
        let repo_ready = if self.is_cloud() {
            match self
                .snapshots_raw(self.inner.config.timeouts.snapshots)
                .await
            {
                Ok(snapshots) => {
                    if let Some(snapshot) = newest_snapshot(&snapshots) {
                        last_snapshot = sanitize_snapshot(snapshot);
                    }
                    true
                }
                Err(BackupError::Uninitialized) => false,
                Err(error) => {
                    snapshot_error = json!(error.code());
                    false
                }
            }
        } else {
            let ready = repo_initialized(&self.inner.config.repo);
            if ready {
                match self
                    .snapshots_raw(self.inner.config.timeouts.snapshots)
                    .await
                {
                    Ok(snapshots) => {
                        if let Some(snapshot) = newest_snapshot(&snapshots) {
                            last_snapshot = sanitize_snapshot(snapshot);
                        }
                    }
                    Err(error) => {
                        snapshot_error = json!(error.code());
                    }
                }
            }
            ready
        };

        let app_profiles: Vec<String> = self.inner.config.app_profiles.keys().cloned().collect();
        Ok(json!({
            "ok": true,
            "supported": true,
            "configured": true,
            "restic": {
                "available": true,
                "program": program.display().to_string(),
            },
            "repo": {
                "path": self.repo_display(),
                "kind": if self.is_cloud() { "cloud" } else { "local" },
                "scheme": self.inner.cloud_target.as_ref().map(CloudRepoTarget::scheme),
                "state": if repo_ready { "ready" } else { "uninitialized" },
            },
            "password": {"configured": true},
            "sources": path_strings(&self.inner.config.sources),
            "restore_roots": path_strings(&self.inner.config.restore_roots),
            "app_profiles": app_profiles,
            "last_snapshot": last_snapshot,
            "snapshot_error": snapshot_error,
            "last_run": runtime_json(&runtime),
        }))
    }

    /// `POST /backup/init` (idempotent).
    pub async fn init(&self) -> Result<Value, BackupError> {
        validate_password_file(&self.inner.config.password_file)?;
        self.resolve_program()?;
        if !self.is_cloud() && repo_initialized(&self.inner.config.repo) {
            return Ok(json!({
                "ok": true,
                "initialized": true,
                "already": true,
                "repo": {"state": "ready"},
            }));
        }

        let _guard = self.try_lock()?;
        if !self.is_cloud() && repo_initialized(&self.inner.config.repo) {
            return Ok(json!({
                "ok": true,
                "initialized": true,
                "already": true,
                "repo": {"state": "ready"},
            }));
        }

        let output = self
            .invoke(
                vec!["--no-cache".to_owned(), "init".to_owned()],
                self.inner.config.timeouts.init,
                MAX_STDOUT_BYTES,
            )
            .await?;
        if output.code != Some(0) {
            let detail = clean_stderr(&output.stderr);
            if detail.to_ascii_lowercase().contains("already initialized")
                || detail
                    .to_ascii_lowercase()
                    .contains("repository already exists")
            {
                return Ok(json!({
                    "ok": true,
                    "initialized": true,
                    "already": true,
                    "repo": {"state": "ready"},
                }));
            }
            return Err(self.classify_error("init", &output));
        }
        if !self.is_cloud() && !repo_initialized(&self.inner.config.repo) {
            return Err(BackupError::ResticFailed {
                operation: "init",
                detail: "restic init exited successfully but the repository config is absent"
                    .to_owned(),
            });
        }
        Ok(json!({
            "ok": true,
            "initialized": true,
            "already": false,
            "repo": {"state": "ready"},
        }))
    }

    /// `POST /backup/run`.
    pub async fn run(&self, request: RunRequest) -> Result<Value, BackupError> {
        validate_password_file(&self.inner.config.password_file)?;
        self.resolve_program()?;
        self.ensure_local_repo_ready()?;
        let mode = validate_mode(request.mode.as_deref())?;
        let apps = request.combined_apps();
        let (paths, resolved_apps) = self.resolve_run_targets(&request.paths, &apps)?;
        let tags = validate_tags(&request.tags)?;
        let selection = if resolved_apps.is_empty() {
            "configured-sources"
        } else if request.paths.is_empty() {
            "app-profiles"
        } else {
            "mixed"
        };

        let _guard = self.try_lock()?;
        let mut args = vec![
            "--no-cache".to_owned(),
            "backup".to_owned(),
            "--json".to_owned(),
        ];
        for tag in &tags {
            args.push("--tag".to_owned());
            args.push(tag.clone());
        }
        args.extend(paths.iter().map(|path| path.display().to_string()));

        let output = self
            .invoke(args, self.inner.config.timeouts.run, MAX_STDOUT_BYTES)
            .await;
        match output {
            Ok(output) if output.code == Some(0) => {
                let summary = parse_backup_summary(&output.stdout);
                let snapshot_id = summary
                    .as_ref()
                    .and_then(|summary| summary.get("snapshot_id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let mut runtime = self
                    .inner
                    .status
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let now = now_secs();
                runtime.last_run_at = Some(now);
                runtime.last_success_at = Some(now);
                runtime.last_error = None;
                runtime.last_snapshot_id = snapshot_id.clone();
                drop(runtime);

                Ok(json!({
                    "ok": true,
                    "mode": mode,
                    "selection": selection,
                    "paths": path_strings(&paths),
                    "apps": resolved_apps,
                    "tags": tags,
                    "snapshot_id": snapshot_id,
                    "summary": summary.unwrap_or(Value::Null),
                    "repo": {"state": "ready"},
                    "limitations": {
                        "app_inventory": false,
                        "db_hooks": false,
                        "cloud_destination": self.is_cloud(),
                        "disk_image": false,
                    }
                }))
            }
            Ok(output) => {
                let error = self.classify_error("backup", &output);
                self.record_failure(&error);
                Err(error)
            }
            Err(error) => {
                self.record_failure(&error);
                Err(error)
            }
        }
    }

    /// `GET /backup/snapshots`.
    pub async fn snapshots(&self, limit: Option<usize>) -> Result<Value, BackupError> {
        validate_password_file(&self.inner.config.password_file)?;
        self.resolve_program()?;
        self.ensure_local_repo_ready()?;
        let limit = limit
            .unwrap_or(DEFAULT_SNAPSHOT_LIMIT)
            .clamp(1, MAX_SNAPSHOT_LIMIT);
        let snapshots = self
            .snapshots_raw(self.inner.config.timeouts.snapshots)
            .await?;
        let total = snapshots.len();
        let start = total.saturating_sub(limit);
        let selected: Vec<Value> = snapshots[start..]
            .iter()
            .rev()
            .map(sanitize_snapshot)
            .collect();
        Ok(json!({
            "ok": true,
            "snapshots": selected,
            "count": selected.len(),
            "total": total,
            "limit": limit,
            "truncated": total > limit,
        }))
    }

    /// `GET /backup/stats`. Reports repository and snapshot statistics from
    /// `restic stats --json`; only known numeric fields are copied into the
    /// response, so repository metadata cannot leak through unchanged.
    pub async fn stats(&self) -> Result<Value, BackupError> {
        validate_password_file(&self.inner.config.password_file)?;
        self.resolve_program()?;
        self.ensure_local_repo_ready()?;

        let restore = self
            .stats_raw("restore-size", self.inner.config.timeouts.stats)
            .await?;
        let unique = self
            .stats_raw("files-by-contents", self.inner.config.timeouts.stats)
            .await?;
        let repository = self
            .stats_raw("raw-data", self.inner.config.timeouts.stats)
            .await?;

        Ok(json!({
            "ok": true,
            "supported": true,
            "repo": {
                "path": self.repo_display(),
                "kind": if self.is_cloud() { "cloud" } else { "local" },
                "scheme": self.inner.cloud_target.as_ref().map(CloudRepoTarget::scheme),
                "state": "ready",
            },
            "snapshots": {
                "count": restore
                    .get("snapshots_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            },
            "unique": {
                "size_bytes": unique
                    .get("total_size")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                "file_count": unique
                    .get("total_file_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            },
            "restore": {
                "size_bytes": restore
                    .get("total_size")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                "file_count": restore
                    .get("total_file_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            },
            "repository": {
                "size_bytes": repository
                    .get("total_size")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                "uncompressed_size_bytes": repository
                    .get("total_uncompressed_size")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                "blob_count": repository
                    .get("total_blob_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                "compression_ratio": repository
                    .get("compression_ratio")
                    .and_then(Value::as_f64),
                "compression_space_saving_percent": repository
                    .get("compression_space_saving")
                    .and_then(Value::as_f64),
            },
            "measured_with": "restic-stats",
            "generated_at": now_secs(),
        }))
    }

    /// `POST /backup/verify`. Runs `restic check` with a bounded read-data
    /// subset. Integrity is only reported when restic exits 0 and its JSON
    /// summary reports zero errors.
    pub async fn verify(&self, request: VerifyRequest) -> Result<Value, BackupError> {
        validate_password_file(&self.inner.config.password_file)?;
        self.resolve_program()?;
        self.ensure_local_repo_ready()?;
        let percent = resolve_read_data_percent(
            request.read_data_percent,
            request.read_data_subset.as_deref(),
        )?;
        let subset = format!("{percent}%");

        let _guard = self.try_lock()?;
        let output = self
            .invoke(
                vec![
                    "--no-cache".to_owned(),
                    "check".to_owned(),
                    "--read-data-subset".to_owned(),
                    subset.clone(),
                    "--json".to_owned(),
                ],
                self.inner.config.timeouts.check,
                MAX_STDOUT_BYTES,
            )
            .await;
        match output {
            Ok(output) if output.code == Some(0) => {
                let summary = parse_check_summary(&output.stdout).ok_or_else(|| {
                    BackupError::ResticFailed {
                        operation: "check",
                        detail: "restic check returned no JSON summary".to_owned(),
                    }
                })?;
                let errors = summary
                    .get("num_errors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if errors > 0 {
                    let error = check_error_from_summary(&summary);
                    self.record_failure(&error);
                    return Err(error);
                }
                Ok(json!({
                    "ok": true,
                    "supported": true,
                    "verified": true,
                    "integrity": "restic-check",
                    "read_data_subset": subset,
                    "read_data_percent": percent,
                    "errors": 0,
                    "summary": summary,
                    "repo": {"state": "ready"},
                    "checked_at": now_secs(),
                }))
            }
            Ok(output) => {
                let error = classify_check_failure(&output);
                self.record_failure(&error);
                Err(error)
            }
            Err(error) => {
                self.record_failure(&error);
                Err(error)
            }
        }
    }

    /// `POST /backup/estimate`. Uses `restic backup --dry-run --json` so the
    /// source allow-list and exact argv rules are the same as a real run. It
    /// never reports a snapshot as created.
    pub async fn estimate(&self, request: EstimateRequest) -> Result<Value, BackupError> {
        validate_password_file(&self.inner.config.password_file)?;
        self.resolve_program()?;
        self.ensure_local_repo_ready()?;
        let apps = request.combined_apps();
        let (paths, resolved_apps) = self.resolve_run_targets(&request.paths, &apps)?;

        let _guard = self.try_lock()?;
        let mut args = vec![
            "--no-cache".to_owned(),
            "backup".to_owned(),
            "--dry-run".to_owned(),
            "--json".to_owned(),
        ];
        args.extend(paths.iter().map(|path| path.display().to_string()));

        let output = self
            .invoke(args, self.inner.config.timeouts.estimate, MAX_STDOUT_BYTES)
            .await;
        match output {
            Ok(output) if output.code == Some(0) => {
                let mut summary = parse_backup_summary(&output.stdout).ok_or_else(|| {
                    BackupError::ResticFailed {
                        operation: "estimate",
                        detail: "restic dry-run returned no JSON summary".to_owned(),
                    }
                })?;
                let estimated_bytes = summary
                    .get("total_bytes_processed")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| BackupError::ResticFailed {
                        operation: "estimate",
                        detail: "restic dry-run summary had no total_bytes_processed".to_owned(),
                    })?;
                let file_count = summary.get("total_files_processed").and_then(Value::as_u64);
                if let Value::Object(map) = &mut summary {
                    // A dry-run summary id is not a stored snapshot.
                    map.remove("snapshot_id");
                }
                Ok(json!({
                    "ok": true,
                    "supported": true,
                    "estimated": true,
                    "method": "restic-backup-dry-run",
                    "paths": path_strings(&paths),
                    "apps": resolved_apps,
                    "estimated_bytes": estimated_bytes,
                    "file_count": file_count,
                    "summary": summary,
                    "repo": {"state": "ready"},
                    "generated_at": now_secs(),
                }))
            }
            Ok(output) => {
                let lower = output.stderr.to_ascii_lowercase();
                let error = if lower.contains("unknown flag")
                    || lower.contains("unknown shorthand flag")
                    || lower.contains("flag provided but not defined")
                {
                    BackupError::EstimateUnsupported
                } else {
                    self.classify_error("estimate", &output)
                };
                self.record_failure(&error);
                Err(error)
            }
            Err(error) => {
                self.record_failure(&error);
                Err(error)
            }
        }
    }

    /// `POST /backup/restore`.
    pub async fn restore(&self, request: RestoreRequest) -> Result<Value, BackupError> {
        validate_password_file(&self.inner.config.password_file)?;
        self.resolve_program()?;
        self.ensure_local_repo_ready()?;
        let snapshot = request
            .snapshot_id
            .clone()
            .or_else(|| request.snapshot.clone())
            .ok_or(BackupError::InvalidSnapshot)?;
        validate_snapshot_id(&snapshot, true)?;
        let snapshot = if snapshot == "latest" {
            snapshot
        } else {
            snapshot.to_ascii_lowercase()
        };
        let source_path = request.source_path.unwrap_or_else(|| "/".to_owned());
        validate_snapshot_path(&source_path)?;
        let source_path = normalize_lexical(Path::new(&source_path))
            .map_err(|_| BackupError::PathNotAllowed)?
            .display()
            .to_string();
        let target = request
            .target_path
            .ok_or(BackupError::RestoreTargetRequired)?;
        let target = self.resolve_restore_target(&target)?;

        let _guard = self.try_lock()?;
        let mut args = vec![
            "--no-cache".to_owned(),
            "restore".to_owned(),
            snapshot.clone(),
            "--target".to_owned(),
            target.display().to_string(),
        ];
        if source_path != "/" {
            args.push("--include".to_owned());
            args.push(source_path.clone());
        }
        let output = self
            .invoke(args, self.inner.config.timeouts.restore, MAX_STDOUT_BYTES)
            .await;
        match output {
            Ok(output) if output.code == Some(0) => Ok(json!({
                "ok": true,
                "snapshot_id": snapshot,
                "source_path": source_path,
                "target_path": target.display().to_string(),
                "restored": true,
            })),
            Ok(output) => {
                let error = self.classify_error("restore", &output);
                self.record_failure(&error);
                Err(error)
            }
            Err(error) => {
                self.record_failure(&error);
                Err(error)
            }
        }
    }

    /// `DELETE /backup/snapshots/{id}`. Only the exact snapshot named by the
    /// caller is forgotten; `--prune` removes unreferenced data only. No
    /// retention policy is applied to other snapshots.
    pub async fn delete_snapshot(&self, id: &str) -> Result<Value, BackupError> {
        validate_password_file(&self.inner.config.password_file)?;
        self.resolve_program()?;
        self.ensure_local_repo_ready()?;
        validate_snapshot_id(id, false)?;
        let id = id.to_ascii_lowercase();

        let snapshots = self
            .snapshots_raw(self.inner.config.timeouts.snapshots)
            .await?;
        let matches: Vec<&Value> = snapshots
            .iter()
            .filter(|snapshot| {
                snapshot
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|full| full.eq_ignore_ascii_case(&id) || full.starts_with(&id))
            })
            .collect();
        let full_id = match matches.as_slice() {
            [snapshot] => snapshot
                .get("id")
                .and_then(Value::as_str)
                .ok_or(BackupError::SnapshotNotFound)?
                .to_owned(),
            [] => return Err(BackupError::SnapshotNotFound),
            _ => {
                return Err(BackupError::InvalidSnapshot);
            }
        };

        let _guard = self.try_lock()?;
        let output = self
            .invoke(
                vec![
                    "--no-cache".to_owned(),
                    "forget".to_owned(),
                    full_id.clone(),
                    "--prune".to_owned(),
                ],
                self.inner.config.timeouts.forget,
                MAX_STDOUT_BYTES,
            )
            .await;
        match output {
            Ok(output) if output.code == Some(0) => {
                let mut runtime = self
                    .inner
                    .status
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if runtime.last_snapshot_id.as_deref() == Some(full_id.as_str()) {
                    runtime.last_snapshot_id = None;
                }
                drop(runtime);
                Ok(json!({
                    "ok": true,
                    "deleted": full_id,
                    "pruned": true,
                    "policy": "exact-snapshot-only",
                }))
            }
            Ok(output) => {
                let error = self.classify_error("forget", &output);
                self.record_failure(&error);
                Err(error)
            }
            Err(error) => {
                self.record_failure(&error);
                Err(error)
            }
        }
    }

    fn try_lock(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, BackupError> {
        self.inner
            .operation
            .try_lock()
            .map_err(|_| BackupError::Busy)
    }

    fn classify_error(&self, operation: &'static str, output: &ResticOutput) -> BackupError {
        let error = classify_failure(operation, output);
        match error {
            BackupError::ResticFailed { operation, detail } => BackupError::ResticFailed {
                operation,
                detail: self.redact_secrets(&detail),
            },
            other => other,
        }
    }

    fn redact_secrets(&self, text: &str) -> String {
        let Some(creds) = &self.inner.config.cloud_credentials else {
            return text.to_owned();
        };
        let mut out = text.to_owned();
        for secret in creds.secret_values() {
            if !secret.is_empty() {
                out = out.replace(secret, "[REDACTED]");
            }
        }
        out
    }

    async fn invoke(
        &self,
        args: Vec<String>,
        timeout: Duration,
        max_stdout: usize,
    ) -> Result<ResticOutput, BackupError> {
        let program = self.resolve_program()?;
        let mut env = vec![
            ("RESTIC_REPOSITORY".to_owned(), self.repo_display()),
            (
                "RESTIC_PASSWORD_FILE".to_owned(),
                self.inner.config.password_file.display().to_string(),
            ),
            ("RESTIC_PROGRESS_FPS".to_owned(), "0".to_owned()),
        ];
        if let Some(creds) = &self.inner.config.cloud_credentials {
            env.extend(creds.to_env());
        }
        let invocation = ResticInvocation {
            program,
            args,
            env,
            timeout,
            max_stdout,
        };
        self.inner.runner.invoke(invocation).await
    }

    async fn snapshots_raw(&self, timeout: Duration) -> Result<Vec<Value>, BackupError> {
        let output = self
            .invoke(
                vec![
                    "--no-cache".to_owned(),
                    "snapshots".to_owned(),
                    "--json".to_owned(),
                ],
                timeout,
                MAX_STDOUT_BYTES,
            )
            .await?;
        if output.code != Some(0) {
            return Err(self.classify_error("snapshots", &output));
        }
        let value: Value =
            serde_json::from_str(&output.stdout).map_err(|_| BackupError::ResticFailed {
                operation: "snapshots",
                detail: "restic snapshots did not return valid JSON".to_owned(),
            })?;
        match value {
            Value::Array(snapshots) => Ok(snapshots),
            _ => Err(BackupError::ResticFailed {
                operation: "snapshots",
                detail: "restic snapshots JSON was not an array".to_owned(),
            }),
        }
    }

    async fn stats_raw(&self, mode: &str, timeout: Duration) -> Result<Value, BackupError> {
        let output = self
            .invoke(
                vec![
                    "--no-cache".to_owned(),
                    "stats".to_owned(),
                    "--mode".to_owned(),
                    mode.to_owned(),
                    "--json".to_owned(),
                ],
                timeout,
                MAX_STDOUT_BYTES,
            )
            .await?;
        if output.code != Some(0) {
            return Err(self.classify_error("stats", &output));
        }
        let value: Value =
            serde_json::from_str(&output.stdout).map_err(|_| BackupError::ResticFailed {
                operation: "stats",
                detail: "restic stats did not return valid JSON".to_owned(),
            })?;
        if !value.is_object() {
            return Err(BackupError::ResticFailed {
                operation: "stats",
                detail: "restic stats JSON was not an object".to_owned(),
            });
        }
        Ok(value)
    }

    fn resolve_run_targets(
        &self,
        requested_paths: &[String],
        requested_apps: &[String],
    ) -> Result<(Vec<PathBuf>, Vec<String>), BackupError> {
        if requested_paths.len().saturating_add(requested_apps.len()) > MAX_RUN_PATHS {
            return Err(BackupError::PathNotAllowed);
        }

        let mut paths = Vec::new();
        let mut seen = BTreeSet::new();

        if requested_paths.is_empty() && requested_apps.is_empty() {
            for source in &self.inner.config.sources {
                if seen.insert(source.clone()) {
                    paths.push(source.clone());
                }
            }
            if paths.is_empty() {
                return Err(BackupError::NoSources);
            }
            return Ok((paths, Vec::new()));
        }

        if !requested_paths.is_empty() && self.inner.config.sources.is_empty() {
            return Err(BackupError::NoSources);
        }

        for raw in requested_paths {
            validate_path_text(raw)?;
            let path = PathBuf::from(raw);
            if !path.is_absolute() {
                return Err(BackupError::PathNotAllowed);
            }
            let canonical = std::fs::canonicalize(&path).map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => BackupError::PathNotAllowed,
                std::io::ErrorKind::PermissionDenied => BackupError::PermissionDenied,
                _ => BackupError::Io,
            })?;
            if !self
                .inner
                .config
                .sources
                .iter()
                .any(|source| canonical.starts_with(source))
            {
                return Err(BackupError::PathNotAllowed);
            }
            if seen.insert(canonical.clone()) {
                paths.push(canonical);
            }
        }

        let mut resolved_apps = Vec::new();
        for app_name in requested_apps {
            let canonical = self.resolve_app_target(app_name)?;
            if !resolved_apps.contains(app_name) {
                resolved_apps.push(app_name.clone());
            }
            if seen.insert(canonical.clone()) {
                paths.push(canonical);
            }
        }

        if paths.is_empty() {
            return Err(BackupError::NoSources);
        }
        Ok((paths, resolved_apps))
    }

    fn resolve_app_target(&self, name: &str) -> Result<PathBuf, BackupError> {
        validate_app_name(name)?;
        if let Some(configured) = self.inner.config.app_profiles.get(name) {
            return Ok(configured.clone());
        }
        let Some(root) = &self.inner.config.app_data_root else {
            return Err(BackupError::UnknownAppProfile);
        };
        let subpath = app_preset_subpath(name).ok_or(BackupError::UnknownAppProfile)?;
        let candidate = root.join(subpath);
        let canonical = std::fs::canonicalize(&candidate).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => BackupError::PathNotAllowed,
            std::io::ErrorKind::PermissionDenied => BackupError::PermissionDenied,
            _ => BackupError::Io,
        })?;
        if !canonical.starts_with(root) || !canonical.is_dir() || denied_root(&canonical) {
            return Err(BackupError::PathNotAllowed);
        }
        if !self.is_cloud()
            && (canonical.starts_with(&self.inner.config.repo)
                || self.inner.config.repo.starts_with(&canonical))
        {
            return Err(BackupError::PathNotAllowed);
        }
        Ok(canonical)
    }

    fn resolve_restore_target(&self, raw: &str) -> Result<PathBuf, BackupError> {
        if self.inner.config.restore_roots.is_empty() {
            return Err(BackupError::RestoreNotConfigured);
        }
        validate_path_text(raw).map_err(|_| BackupError::RestoreEscape)?;
        let path = PathBuf::from(raw);
        if !path.is_absolute() {
            return Err(BackupError::RestoreEscape);
        }
        let normalized = normalize_lexical(&path)?;
        let root = self
            .inner
            .config
            .restore_roots
            .iter()
            .find(|root| normalized.starts_with(root) && &normalized != *root)
            .ok_or(BackupError::RestoreEscape)?
            .clone();
        // Walk/create only inside the validated root. Any symlink component is
        // rejected rather than followed, so a target cannot hop outside.
        let relative = normalized
            .strip_prefix(&root)
            .map_err(|_| BackupError::RestoreEscape)?;
        let mut cursor = root.clone();
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(BackupError::RestoreEscape);
            };
            cursor.push(name);
            match std::fs::symlink_metadata(&cursor) {
                Ok(metadata) => {
                    if metadata.file_type().is_symlink() || !metadata.is_dir() {
                        return Err(BackupError::RestoreEscape);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::create_dir(&cursor).map_err(|error| match error.kind() {
                        std::io::ErrorKind::PermissionDenied => BackupError::PermissionDenied,
                        _ => BackupError::Io,
                    })?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    return Err(BackupError::PermissionDenied);
                }
                Err(_) => return Err(BackupError::Io),
            }
        }
        let canonical =
            std::fs::canonicalize(&normalized).map_err(|_| BackupError::RestoreEscape)?;
        if !canonical.starts_with(&root) || canonical == root {
            return Err(BackupError::RestoreEscape);
        }
        if !self.is_cloud() && canonical.starts_with(&self.inner.config.repo) {
            return Err(BackupError::RestoreEscape);
        }
        Ok(canonical)
    }

    fn runtime_status(&self) -> RuntimeStatus {
        self.inner
            .status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn record_failure(&self, error: &BackupError) {
        let mut runtime = self
            .inner
            .status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        runtime.last_run_at = Some(now_secs());
        runtime.last_failure_at = Some(now_secs());
        runtime.last_error = Some(error.code().to_owned());
    }
}

/// Body for `POST /backup/run`. Unknown fields are ignored for controller
/// compatibility; only the bounded `paths`/`apps`/`presets`/`tags` fields affect
/// the allow-list.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RunRequest {
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub apps: Vec<String>,
    #[serde(default)]
    pub presets: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

impl RunRequest {
    fn combined_apps(&self) -> Vec<String> {
        let mut combined = self.apps.clone();
        for preset in &self.presets {
            if !combined.contains(preset) {
                combined.push(preset.clone());
            }
        }
        combined
    }
}

/// Body for `POST /backup/restore`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RestoreRequest {
    #[serde(default)]
    pub snapshot_id: Option<String>,
    #[serde(default)]
    pub snapshot: Option<String>,
    #[serde(default)]
    pub source_path: Option<String>,
    #[serde(default)]
    pub target_path: Option<String>,
}

/// Body for `POST /backup/verify`. The percent is clamped to the safe 1–5%
/// read-data subset already enforced by [`resolve_read_data_percent`].
#[derive(Debug, Clone, Default, Deserialize)]
pub struct VerifyRequest {
    #[serde(default)]
    pub read_data_percent: Option<u8>,
    /// Restic-style subset such as `"2%"`; validated and never passed raw.
    #[serde(default)]
    pub read_data_subset: Option<String>,
}

/// Body for `POST /backup/estimate`. Unknown fields are ignored; `paths` and
/// `apps`/`presets` use the same allow-list and bounds as `POST /backup/run`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct EstimateRequest {
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub apps: Vec<String>,
    #[serde(default)]
    pub presets: Vec<String>,
}

impl EstimateRequest {
    fn combined_apps(&self) -> Vec<String> {
        let mut combined = self.apps.clone();
        for preset in &self.presets {
            if !combined.contains(preset) {
                combined.push(preset.clone());
            }
        }
        combined
    }
}

#[derive(Debug, Deserialize)]
struct SnapshotQuery {
    limit: Option<usize>,
}

/// Router for the local backup provider. Mount this before the legacy wildcard
/// so the implemented core routes win and unsupported sub-surfaces fall through
/// to the typed 501 handler.
pub fn router(service: Option<BackupService>) -> Router {
    Router::new()
        .route("/backup/status", get(status_handler))
        .route("/backup/init", post(init_handler))
        .route("/backup/run", post(run_handler))
        .route("/backup/snapshots", get(snapshots_handler))
        .route("/backup/snapshots/:id", delete(delete_handler))
        .route("/backup/restore", post(restore_handler))
        .route("/backup/stats", get(stats_handler))
        .route("/backup/verify", post(verify_handler))
        .route("/backup/estimate", post(estimate_handler))
        .route("/backup/apps", get(apps_handler))
        .route("/backup/apps/restore", post(restore_apps_handler))
        .layer(RequestBodyLimitLayer::new(MAX_REQUEST_BODY_BYTES))
        .with_state(BackupRouteState { service })
}

#[derive(Clone)]
struct BackupRouteState {
    service: Option<BackupService>,
}

fn not_configured() -> Response {
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "ok": false,
            "supported": true,
            "configured": false,
            "code": "backup.not-configured",
            "error": "backup is not configured on this node",
            "remediation": "Start the node with --backup-repo and --backup-password-file.",
        })),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

async fn status_handler(State(state): State<BackupRouteState>) -> Response {
    let Some(service) = state.service else {
        let body = json!({
            "ok": true,
            "supported": true,
            "configured": false,
            "restic": {"available": false},
            "repo": {"path": null, "state": "unconfigured"},
            "password": {"configured": false},
            "sources": [],
            "restore_roots": [],
            "last_snapshot": null,
            "snapshot_error": null,
            "last_run": null,
        });
        let mut response = Json(body).into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
        return response;
    };
    match service.status().await {
        Ok(body) => json_no_store(StatusCode::OK, body),
        Err(error) => error.into_response(),
    }
}

async fn init_handler(State(state): State<BackupRouteState>) -> Response {
    let Some(service) = state.service else {
        return not_configured();
    };
    match service.init().await {
        Ok(body) => json_no_store(StatusCode::OK, body),
        Err(error) => error.into_response(),
    }
}

async fn run_handler(
    State(state): State<BackupRouteState>,
    Json(request): Json<RunRequest>,
) -> Response {
    let Some(service) = state.service else {
        return not_configured();
    };
    match service.run(request).await {
        Ok(body) => json_no_store(StatusCode::OK, body),
        Err(error) => error.into_response(),
    }
}

async fn snapshots_handler(
    State(state): State<BackupRouteState>,
    Query(query): Query<SnapshotQuery>,
) -> Response {
    let Some(service) = state.service else {
        return not_configured();
    };
    match service.snapshots(query.limit).await {
        Ok(body) => json_no_store(StatusCode::OK, body),
        Err(error) => error.into_response(),
    }
}

async fn restore_handler(
    State(state): State<BackupRouteState>,
    Json(request): Json<RestoreRequest>,
) -> Response {
    let Some(service) = state.service else {
        return not_configured();
    };
    match service.restore(request).await {
        Ok(body) => json_no_store(StatusCode::OK, body),
        Err(error) => error.into_response(),
    }
}

async fn delete_handler(
    State(state): State<BackupRouteState>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let Some(service) = state.service else {
        return not_configured();
    };
    match service.delete_snapshot(&id).await {
        Ok(body) => json_no_store(StatusCode::OK, body),
        Err(error) => error.into_response(),
    }
}

async fn stats_handler(State(state): State<BackupRouteState>) -> Response {
    let Some(service) = state.service else {
        return not_configured();
    };
    match service.stats().await {
        Ok(body) => json_no_store(StatusCode::OK, body),
        Err(error) => error.into_response(),
    }
}

async fn verify_handler(
    State(state): State<BackupRouteState>,
    Json(request): Json<VerifyRequest>,
) -> Response {
    let Some(service) = state.service else {
        return not_configured();
    };
    match service.verify(request).await {
        Ok(body) => json_no_store(StatusCode::OK, body),
        Err(error) => error.into_response(),
    }
}

async fn estimate_handler(
    State(state): State<BackupRouteState>,
    Json(request): Json<EstimateRequest>,
) -> Response {
    let Some(service) = state.service else {
        return not_configured();
    };
    match service.estimate(request).await {
        Ok(body) => json_no_store(StatusCode::OK, body),
        Err(error) => error.into_response(),
    }
}

async fn apps_handler(State(_state): State<BackupRouteState>) -> Response {
    app_inventory_unsupported("/backup/apps")
}

async fn restore_apps_handler(State(_state): State<BackupRouteState>) -> Response {
    app_inventory_unsupported("/backup/apps/restore")
}

/// App inventory is not derivable from a restic repository: snapshots contain
/// file trees, not installed OS packages or app definitions. Keep the surface
/// as an honest typed 501 instead of inventing an app list.
fn app_inventory_unsupported(surface: &'static str) -> Response {
    let reason = "This local restic provider does not record an OS application or \
                  package inventory; repository snapshots only contain file trees.";
    let body = json!({
        "ok": false,
        "supported": false,
        "code": "backup.unsupported",
        "surface": surface,
        "capability": "backup",
        "reason": reason,
        "error": reason,
        "python_reference": "agent/backup.py::BackupManager.get_app_inventory",
        "remediation": "Use the Python desktop agent for app inventory/restore-apps, or \
                        inspect snapshot file paths; this node does not fabricate an app list.",
    });
    let mut response = (StatusCode::NOT_IMPLEMENTED, Json(body)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

fn json_no_store(status: StatusCode, body: Value) -> Response {
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

// ---------------------------------------------------------------------------
// Validation helpers
// ---------------------------------------------------------------------------

fn validate_config(
    mut config: BackupConfig,
) -> Result<(BackupConfig, Option<CloudRepoTarget>), BackupError> {
    let cloud_target = if let Some(raw_cloud) = config.cloud_repo.clone() {
        let (target, extracted_rest_auth) = parse_cloud_repo_uri(&raw_cloud)?;
        if let Some((username, password)) = extracted_rest_auth {
            if config.cloud_credentials.is_some() {
                return Err(BackupError::InvalidRepo);
            }
            config.cloud_credentials = Some(CloudCredentials::Rest { username, password });
        }
        config.cloud_repo = Some(target.uri().to_owned());
        if let Some(creds) = &config.cloud_credentials {
            validate_cloud_credentials(&target, creds)?;
        }
        Some(target)
    } else {
        if config.cloud_credentials.is_some() {
            return Err(BackupError::InvalidCredentials);
        }
        if !config.repo.is_absolute() {
            return Err(BackupError::InvalidRepo);
        }
        validate_path_text(&config.repo.display().to_string())
            .map_err(|_| BackupError::InvalidRepo)?;
        let repo_text = config.repo.display().to_string();
        let lower = repo_text.to_ascii_lowercase();
        if [
            "s3:", "sftp:", "rest:", "http:", "https:", "azure:", "gs:", "b2:", "rclone:", "swift:",
        ]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        {
            return Err(BackupError::InvalidRepo);
        }
        let repo = normalize_lexical(&config.repo)?;
        if denied_root(&repo) {
            return Err(BackupError::InvalidRepo);
        }
        config.repo = repo;
        None
    };

    let local_repo = if cloud_target.is_none() {
        Some(config.repo.as_path())
    } else {
        None
    };

    validate_password_file(&config.password_file)?;
    validate_path_text(&config.password_file.display().to_string())
        .map_err(|_| BackupError::InvalidPasswordFile)?;
    let password =
        normalize_lexical(&config.password_file).map_err(|_| BackupError::InvalidPasswordFile)?;
    if let Some(repo) = local_repo {
        if password.starts_with(repo) {
            return Err(BackupError::InvalidPasswordFile);
        }
    }
    config.password_file = password;

    if config.sources.len() > MAX_SOURCES {
        return Err(BackupError::PathNotAllowed);
    }
    let mut sources = Vec::with_capacity(config.sources.len());
    for source in config.sources {
        let canonical = validate_source_dir(&source, local_repo)?;
        if !sources.contains(&canonical) {
            sources.push(canonical);
        }
    }
    config.sources = sources;

    if config.app_profiles.len() > MAX_APP_PROFILES {
        return Err(BackupError::PathNotAllowed);
    }
    let mut validated_profiles = BTreeMap::new();
    for (name, path) in config.app_profiles {
        validate_app_name(&name)?;
        let canonical = validate_source_dir(&path, local_repo)?;
        validated_profiles.insert(name, canonical);
    }
    config.app_profiles = validated_profiles;

    if let Some(root) = config.app_data_root {
        config.app_data_root = Some(validate_source_dir(&root, local_repo)?);
    }

    if config.restore_roots.len() > MAX_RESTORE_ROOTS {
        return Err(BackupError::RestoreEscape);
    }
    let mut roots = Vec::with_capacity(config.restore_roots.len());
    for root in config.restore_roots {
        if !root.is_absolute() || validate_path_text(&root.display().to_string()).is_err() {
            return Err(BackupError::RestoreEscape);
        }
        let canonical = std::fs::canonicalize(&root).map_err(|error| match error.kind() {
            std::io::ErrorKind::PermissionDenied => BackupError::PermissionDenied,
            _ => BackupError::RestoreEscape,
        })?;
        if !canonical.is_dir() || denied_root(&canonical) {
            return Err(BackupError::RestoreEscape);
        }
        if let Some(repo) = local_repo {
            if canonical.starts_with(repo) || repo.starts_with(&canonical) {
                return Err(BackupError::RestoreEscape);
            }
        }
        if !roots.contains(&canonical) {
            roots.push(canonical);
        }
    }
    config.restore_roots = roots;
    Ok((config, cloud_target))
}

fn validate_source_dir(path: &Path, local_repo: Option<&Path>) -> Result<PathBuf, BackupError> {
    validate_path_text(&path.display().to_string())?;
    if !path.is_absolute() {
        return Err(BackupError::PathNotAllowed);
    }
    let canonical = std::fs::canonicalize(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::PermissionDenied => BackupError::PermissionDenied,
        _ => BackupError::PathNotAllowed,
    })?;
    if !canonical.is_dir() || denied_root(&canonical) {
        return Err(BackupError::PathNotAllowed);
    }
    if let Some(repo) = local_repo {
        if repo.starts_with(&canonical) || canonical.starts_with(repo) {
            return Err(BackupError::PathNotAllowed);
        }
    }
    Ok(canonical)
}

fn validate_app_name(name: &str) -> Result<(), BackupError> {
    if name.is_empty()
        || name.len() > MAX_TAG_LEN
        || name == "."
        || name == ".."
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(BackupError::UnknownAppProfile);
    }
    Ok(())
}

fn app_preset_subpath(name: &str) -> Option<&'static str> {
    match name {
        "postgres" => Some("postgres"),
        "redis" => Some("redis"),
        "sqlite" => Some("sqlite"),
        "firefox" => Some("firefox"),
        "vscode" => Some("vscode"),
        "obsidian" => Some("obsidian"),
        "documents" => Some("documents"),
        "config" => Some("config"),
        _ => None,
    }
}

fn has_shell_or_control_chars(raw: &str) -> bool {
    raw.chars().any(|ch| {
        ch.is_control()
            || ch.is_whitespace()
            || matches!(
                ch,
                '`' | '$'
                    | ';'
                    | '&'
                    | '|'
                    | '>'
                    | '<'
                    | '('
                    | ')'
                    | '{'
                    | '}'
                    | '['
                    | ']'
                    | '*'
                    | '?'
                    | '~'
                    | '!'
                    | '\''
                    | '"'
                    | '\\'
                    | '#'
            )
    })
}

fn has_traversal_segment(path: &str) -> bool {
    path.split('/').any(|seg| seg == ".." || seg == ".")
}

/// Parse and strictly validate a cloud Restic repository URI (`s3:`, `b2:`,
/// `rclone:`, `rest:`). Rejects control chars, shell metacharacters, empty
/// buckets/remotes, unsafe schemes, and SSRF/private-network hosts.
fn parse_cloud_repo_uri(
    raw: &str,
) -> Result<(CloudRepoTarget, Option<(String, String)>), BackupError> {
    if raw.is_empty() || raw.len() > MAX_PATH_LEN || has_shell_or_control_chars(raw) {
        return Err(BackupError::InvalidRepo);
    }
    if let Some(rest) = raw.strip_prefix("s3:") {
        return Ok((parse_s3_uri(raw, rest)?, None));
    }
    if let Some(rest) = raw.strip_prefix("b2:") {
        return Ok((parse_b2_uri(raw, rest)?, None));
    }
    if let Some(rest) = raw.strip_prefix("rclone:") {
        return Ok((parse_rclone_uri(raw, rest)?, None));
    }
    if let Some(rest) = raw.strip_prefix("rest:") {
        return parse_rest_uri(rest);
    }
    Err(BackupError::InvalidRepo)
}

fn parse_s3_uri(raw: &str, rest: &str) -> Result<CloudRepoTarget, BackupError> {
    if rest.is_empty() || rest.starts_with("//") || rest.starts_with("http://") {
        return Err(BackupError::InvalidRepo);
    }
    let after_scheme = rest.strip_prefix("https://").unwrap_or(rest);
    let (authority, path_part) = after_scheme
        .split_once('/')
        .ok_or(BackupError::InvalidRepo)?;
    if authority.contains('@') {
        return Err(BackupError::InvalidRepo);
    }
    let (host, _port) = parse_and_validate_authority(authority)?;
    if path_part.is_empty() {
        return Err(BackupError::InvalidRepo);
    }
    let (bucket, prefix) = match path_part.split_once('/') {
        Some((b, p)) => (b, Some(p)),
        None => (path_part, None),
    };
    validate_bucket_name(bucket)?;
    let prefix = match prefix {
        Some("") => None,
        Some(p) => {
            if has_traversal_segment(p) {
                return Err(BackupError::InvalidRepo);
            }
            Some(p.to_owned())
        }
        None => None,
    };
    Ok(CloudRepoTarget::S3 {
        endpoint: host,
        bucket: bucket.to_owned(),
        prefix,
        uri: raw.to_owned(),
    })
}

fn parse_b2_uri(raw: &str, rest: &str) -> Result<CloudRepoTarget, BackupError> {
    if rest.is_empty() || rest.contains('@') {
        return Err(BackupError::InvalidRepo);
    }
    let (bucket, prefix) = match rest.split_once(':') {
        Some((b, p)) => {
            if p.contains(':') {
                return Err(BackupError::InvalidRepo);
            }
            (b, Some(p))
        }
        None => (rest, None),
    };
    validate_bucket_name(bucket)?;
    let prefix = match prefix {
        Some("") => None,
        Some(p) => {
            if has_traversal_segment(p) {
                return Err(BackupError::InvalidRepo);
            }
            Some(p.to_owned())
        }
        None => None,
    };
    Ok(CloudRepoTarget::B2 {
        bucket: bucket.to_owned(),
        prefix,
        uri: raw.to_owned(),
    })
}

fn parse_rclone_uri(raw: &str, rest: &str) -> Result<CloudRepoTarget, BackupError> {
    if rest.is_empty() {
        return Err(BackupError::InvalidRepo);
    }
    let (remote, path) = rest.split_once(':').ok_or(BackupError::InvalidRepo)?;
    if remote.is_empty()
        || remote.len() > MAX_TAG_LEN
        || remote.starts_with('-')
        || remote == "."
        || remote == ".."
        || !remote
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(BackupError::InvalidRepo);
    }
    if path.contains(':') || (!path.is_empty() && has_traversal_segment(path)) {
        return Err(BackupError::InvalidRepo);
    }
    Ok(CloudRepoTarget::Rclone {
        remote: remote.to_owned(),
        path: path.to_owned(),
        uri: raw.to_owned(),
    })
}

fn parse_rest_uri(rest: &str) -> Result<(CloudRepoTarget, Option<(String, String)>), BackupError> {
    let after_scheme = rest
        .strip_prefix("https://")
        .ok_or(BackupError::InvalidRepo)?;
    let (authority, path_part) = match after_scheme.split_once('/') {
        Some((auth, p)) => (auth, p),
        None => (after_scheme, ""),
    };
    let (extracted_auth, host_port) = match authority.split_once('@') {
        Some((userinfo, hp)) => {
            if hp.contains('@') || userinfo.is_empty() {
                return Err(BackupError::InvalidRepo);
            }
            let (user, pass) = userinfo.split_once(':').ok_or(BackupError::InvalidRepo)?;
            if user.is_empty() || pass.is_empty() {
                return Err(BackupError::InvalidRepo);
            }
            (Some((user.to_owned(), pass.to_owned())), hp)
        }
        None => (None, authority),
    };
    let (host, port) = parse_and_validate_authority(host_port)?;
    if !path_part.is_empty() && has_traversal_segment(path_part) {
        return Err(BackupError::InvalidRepo);
    }
    let path = if path_part.is_empty() {
        "/".to_owned()
    } else {
        format!("/{path_part}")
    };
    let sanitized_uri = match port {
        Some(p) => format!("rest:https://{host}:{p}{path}"),
        None => format!("rest:https://{host}{path}"),
    };
    Ok((
        CloudRepoTarget::Rest {
            host,
            port,
            path,
            uri: sanitized_uri,
        },
        extracted_auth,
    ))
}

fn validate_bucket_name(bucket: &str) -> Result<(), BackupError> {
    if bucket.is_empty()
        || bucket.len() > 63
        || bucket == "."
        || bucket == ".."
        || bucket.starts_with('-')
        || !bucket
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(BackupError::InvalidRepo);
    }
    Ok(())
}

fn parse_and_validate_authority(authority: &str) -> Result<(String, Option<u16>), BackupError> {
    if authority.is_empty() {
        return Err(BackupError::InvalidRepo);
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let (ipv6, rest) = after_open.split_once(']').ok_or(BackupError::InvalidRepo)?;
        let port = if rest.is_empty() {
            None
        } else if let Some(p) = rest.strip_prefix(':') {
            let port: u16 = p.parse().map_err(|_| BackupError::InvalidRepo)?;
            if port == 0 {
                return Err(BackupError::InvalidRepo);
            }
            Some(port)
        } else {
            return Err(BackupError::InvalidRepo);
        };
        (ipv6, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port: u16 = p.parse().map_err(|_| BackupError::InvalidRepo)?;
        if port == 0 {
            return Err(BackupError::InvalidRepo);
        }
        (h, Some(port))
    } else {
        (authority, None)
    };
    validate_cloud_host(host)?;
    let formatted_host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    Ok((formatted_host, port))
}

fn validate_cloud_host(host: &str) -> Result<(), BackupError> {
    if host.is_empty() || host.len() > 253 {
        return Err(BackupError::InvalidRepo);
    }
    let lower = host.to_ascii_lowercase();
    if lower == "localhost"
        || lower == "localhost.localdomain"
        || lower == "ip6-localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower.ends_with(".arpa")
    {
        return Err(BackupError::InvalidRepo);
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_disallowed_ip(ip) {
            return Err(BackupError::InvalidRepo);
        }
        return Ok(());
    }
    // Require a multi-label FQDN so bare internal names (e.g. `metadata`,
    // `redis`) cannot be used for SSRF.
    if !host.contains('.') {
        return Err(BackupError::InvalidRepo);
    }
    for label in host.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(BackupError::InvalidRepo);
        }
    }
    Ok(())
}

fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || is_cgnat
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_ip(IpAddr::V4(mapped));
            }
            let segs = v6.segments();
            let is_unique_local = (segs[0] & 0xfe00) == 0xfc00;
            let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_unique_local
                || is_link_local
        }
    }
}

fn validate_credential_value(value: &str) -> Result<(), BackupError> {
    if value.is_empty() || value.len() > MAX_CREDENTIAL_LEN || value.chars().any(char::is_control) {
        return Err(BackupError::InvalidCredentials);
    }
    Ok(())
}

fn validate_cloud_credentials(
    target: &CloudRepoTarget,
    creds: &CloudCredentials,
) -> Result<(), BackupError> {
    match (target, creds) {
        (
            CloudRepoTarget::S3 { .. },
            CloudCredentials::S3 {
                access_key_id,
                secret_access_key,
                session_token,
                region,
            },
        ) => {
            validate_credential_value(access_key_id)?;
            validate_credential_value(secret_access_key)?;
            if let Some(token) = session_token {
                validate_credential_value(token)?;
            }
            if let Some(region) = region {
                validate_credential_value(region)?;
            }
            Ok(())
        }
        (
            CloudRepoTarget::B2 { .. },
            CloudCredentials::B2 {
                account_id,
                account_key,
            },
        ) => {
            validate_credential_value(account_id)?;
            validate_credential_value(account_key)?;
            Ok(())
        }
        (
            CloudRepoTarget::Rclone { remote, .. },
            CloudCredentials::Rclone {
                remote_name,
                remote_type,
                options,
            },
        ) => {
            if remote_name != remote {
                return Err(BackupError::InvalidCredentials);
            }
            if remote_type.is_empty()
                || !remote_type
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(BackupError::InvalidCredentials);
            }
            for (k, v) in options {
                if k.is_empty()
                    || !k
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                {
                    return Err(BackupError::InvalidCredentials);
                }
                validate_credential_value(v)?;
            }
            Ok(())
        }
        (CloudRepoTarget::Rest { .. }, CloudCredentials::Rest { username, password }) => {
            validate_credential_value(username)?;
            validate_credential_value(password)?;
            Ok(())
        }
        _ => Err(BackupError::InvalidCredentials),
    }
}

fn validate_password_file(path: &Path) -> Result<(), BackupError> {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return Err(BackupError::InvalidPasswordFile);
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::PermissionDenied => BackupError::PermissionDenied,
        _ => BackupError::InvalidPasswordFile,
    })?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err(BackupError::InvalidPasswordFile);
    }
    if metadata.len() == 0 || metadata.len() > MAX_PASSWORD_FILE_BYTES {
        return Err(BackupError::InvalidPasswordFile);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o7777 != 0o600 {
            return Err(BackupError::PasswordPermissions);
        }
    }
    Ok(())
}

fn validate_mode(raw: Option<&str>) -> Result<String, BackupError> {
    let mode = raw.unwrap_or("smart").trim().to_ascii_lowercase();
    match mode.as_str() {
        "smart" | "files" | "manual" => Ok(mode),
        "disk_image" | "advanced" => Err(BackupError::UnsupportedMode),
        _ => Err(BackupError::UnsupportedMode),
    }
}

fn resolve_read_data_percent(percent: Option<u8>, subset: Option<&str>) -> Result<u8, BackupError> {
    if let Some(raw) = subset {
        let trimmed = raw.trim();
        let trimmed = trimmed.strip_suffix('%').unwrap_or(trimmed);
        // Only bare integer percentages are accepted; restic's other subset
        // syntaxes (n/t, byte sizes) are deliberately outside this bound.
        let value: u8 = trimmed.parse().map_err(|_| BackupError::InvalidSubset)?;
        return validate_subset_percent(value);
    }
    validate_subset_percent(percent.unwrap_or(1))
}

fn validate_subset_percent(value: u8) -> Result<u8, BackupError> {
    if (1..=5).contains(&value) {
        Ok(value)
    } else {
        Err(BackupError::InvalidSubset)
    }
}

fn validate_tags(tags: &[String]) -> Result<Vec<String>, BackupError> {
    if tags.len() > MAX_TAGS {
        return Err(BackupError::InvalidTag);
    }
    let mut out = Vec::with_capacity(tags.len());
    for tag in tags {
        if tag.is_empty()
            || tag.len() > MAX_TAG_LEN
            || !tag
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        {
            return Err(BackupError::InvalidTag);
        }
        if !out.contains(tag) {
            out.push(tag.clone());
        }
    }
    Ok(out)
}

fn validate_snapshot_id(id: &str, allow_latest: bool) -> Result<(), BackupError> {
    if allow_latest && id == "latest" {
        return Ok(());
    }
    if !(8..=64).contains(&id.len()) || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(BackupError::InvalidSnapshot);
    }
    Ok(())
}

fn validate_snapshot_path(path: &str) -> Result<(), BackupError> {
    validate_path_text(path)?;
    let path = Path::new(path);
    if !path.is_absolute() {
        return Err(BackupError::PathNotAllowed);
    }
    normalize_lexical(path).map(|_| ())
}

fn validate_path_text(raw: &str) -> Result<(), BackupError> {
    if raw.is_empty()
        || raw.len() > MAX_PATH_LEN
        || raw
            .bytes()
            .any(|byte| byte == 0 || byte == b'\n' || byte == b'\r')
    {
        return Err(BackupError::PathNotAllowed);
    }
    // Traversal components are rejected before any lexical/canonical cleanup.
    // This keeps `..` out of restic argv even when the normalized result would
    // happen to remain inside an allow-list root.
    if Path::new(raw)
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(BackupError::PathNotAllowed);
    }
    Ok(())
}

fn normalize_lexical(path: &Path) -> Result<PathBuf, BackupError> {
    if !path.is_absolute() {
        return Err(BackupError::PathNotAllowed);
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) => return Err(BackupError::PathNotAllowed),
            Component::RootDir => out.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return Err(BackupError::PathNotAllowed);
                }
            }
            Component::Normal(name) => out.push(name),
        }
    }
    Ok(out)
}

fn denied_root(path: &Path) -> bool {
    DENIED_ROOTS.iter().any(|root| path == Path::new(root))
}

fn repo_initialized(repo: &Path) -> bool {
    repo.join("config").is_file()
}

fn path_strings(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn runtime_json(runtime: &RuntimeStatus) -> Value {
    json!({
        "last_run_at": runtime.last_run_at,
        "last_success_at": runtime.last_success_at,
        "last_failure_at": runtime.last_failure_at,
        "last_error": runtime.last_error,
        "last_snapshot_id": runtime.last_snapshot_id,
    })
}

fn newest_snapshot(snapshots: &[Value]) -> Option<&Value> {
    snapshots.iter().max_by(|left, right| {
        let left = left.get("time").and_then(Value::as_str).unwrap_or("");
        let right = right.get("time").and_then(Value::as_str).unwrap_or("");
        left.cmp(right)
    })
}

fn sanitize_snapshot(snapshot: &Value) -> Value {
    let paths = snapshot
        .get("paths")
        .and_then(Value::as_array)
        .map(|paths| {
            paths
                .iter()
                .filter_map(Value::as_str)
                .take(MAX_RUN_PATHS)
                .map(|path| {
                    if path.len() > MAX_PATH_LEN {
                        path[..MAX_PATH_LEN].to_owned()
                    } else {
                        path.to_owned()
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let tags = snapshot
        .get("tags")
        .and_then(Value::as_array)
        .map(|tags| {
            tags.iter()
                .filter_map(Value::as_str)
                .take(MAX_TAGS)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({
        "id": snapshot.get("id").and_then(Value::as_str),
        "short_id": snapshot.get("short_id").and_then(Value::as_str),
        "time": snapshot.get("time").and_then(Value::as_str),
        "hostname": snapshot.get("hostname").and_then(Value::as_str),
        "tags": tags,
        "paths": paths,
        "program_version": snapshot.get("program_version").and_then(Value::as_str),
    })
}

fn parse_backup_summary(stdout: &str) -> Option<Value> {
    for line in stdout.lines().rev() {
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if value.get("message_type").and_then(Value::as_str) != Some("summary") {
            continue;
        }
        let keep = [
            "message_type",
            "files_new",
            "files_changed",
            "files_unmodified",
            "dirs_new",
            "dirs_changed",
            "dirs_unmodified",
            "total_files_processed",
            "total_bytes_processed",
            "total_duration",
            "data_added",
            "snapshot_id",
        ];
        let mut sanitized = serde_json::Map::new();
        for key in keep {
            if let Some(value) = value.get(key) {
                if value.is_string() || value.is_number() || value.is_boolean() || value.is_null() {
                    sanitized.insert(key.to_owned(), value.clone());
                }
            }
        }
        return Some(Value::Object(sanitized));
    }
    None
}

/// Extract a bounded, secret-free summary from `restic check --json`. Error
/// lines are ignored; only the final summary object is reported.
fn parse_check_summary(stdout: &str) -> Option<Value> {
    for line in stdout.lines().rev() {
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if value.get("message_type").and_then(Value::as_str) != Some("summary") {
            continue;
        }
        let num_errors = value.get("num_errors").and_then(Value::as_u64)?;
        let broken_packs = value
            .get("broken_packs")
            .and_then(Value::as_array)
            .map(|packs| {
                packs
                    .iter()
                    .filter_map(Value::as_str)
                    .take(16)
                    .map(|pack| pack.chars().take(64).collect::<String>())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        return Some(json!({
            "num_errors": num_errors,
            "broken_packs": broken_packs,
            "suggest_repair_index": value
                .get("suggest_repair_index")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            "suggest_prune": value
                .get("suggest_prune")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }));
    }
    None
}

fn check_error_from_summary(summary: &Value) -> BackupError {
    let errors = summary
        .get("num_errors")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let broken = summary
        .get("broken_packs")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let detail = if broken > 0 {
        format!("restic check found {errors} error(s) and {broken} damaged pack file(s)")
    } else {
        format!("restic check found {errors} error(s)")
    };
    BackupError::ResticFailed {
        operation: "check",
        detail,
    }
}

fn clean_stderr(stderr: &str) -> String {
    let cleaned: String = stderr
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(MAX_ERROR_DETAIL).collect()
}

fn classify_check_failure(output: &ResticOutput) -> BackupError {
    // `restic check --json` reports repository damage on stdout, not stderr.
    if let Some(summary) = parse_check_summary(&output.stdout) {
        if summary
            .get("num_errors")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 0
        {
            return check_error_from_summary(&summary);
        }
    }
    classify_failure("check", output)
}

fn classify_failure(operation: &'static str, output: &ResticOutput) -> BackupError {
    // Restic's documented exit codes are shared by check/stats/snapshots.
    match output.code {
        Some(10) => return BackupError::Uninitialized,
        Some(12) => return BackupError::PasswordRejected,
        _ => {}
    }
    let lower = output.stderr.to_ascii_lowercase();
    if lower.contains("is there a repository at the following location")
        || lower.contains("repository does not exist")
        || lower.contains("unable to open config file")
        || lower.contains("repository not found")
    {
        return BackupError::Uninitialized;
    }
    if lower.contains("wrong password") || lower.contains("invalid password") {
        return BackupError::PasswordRejected;
    }
    if lower.contains("permission denied") || lower.contains("access is denied") {
        return BackupError::PermissionDenied;
    }
    BackupError::ResticFailed {
        operation,
        detail: clean_stderr(&output.stderr),
    }
}

// ---------------------------------------------------------------------------
// System process runner
// ---------------------------------------------------------------------------

fn resolve_program(configured: &Path) -> Result<PathBuf, BackupError> {
    if configured.is_absolute() || configured.components().count() > 1 {
        return executable(configured).ok_or_else(|| BackupError::MissingBinary {
            program: configured.display().to_string(),
        });
    }
    let path = std::env::var_os("PATH").unwrap_or_else(|| OsString::from("/usr/bin:/bin"));
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(configured);
        if let Some(candidate) = executable(&candidate) {
            return Ok(candidate);
        }
    }
    Err(BackupError::MissingBinary {
        program: configured.display().to_string(),
    })
}

fn executable(path: &Path) -> Option<PathBuf> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    Some(path.to_path_buf())
}

async fn run_system(invocation: ResticInvocation) -> Result<ResticOutput, BackupError> {
    let mut command = Command::new(&invocation.program);
    command
        .args(&invocation.args)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // A local repository needs no inherited credentials or restic overrides.
    // Set only the repository/password-file variables plus a minimal PATH for
    // any future local helper restic may exec.
    command
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C")
        .env("LC_ALL", "C");
    for (key, value) in &invocation.env {
        command.env(key, value);
    }

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return match error.kind() {
                std::io::ErrorKind::NotFound => Err(BackupError::MissingBinary {
                    program: invocation.program.display().to_string(),
                }),
                std::io::ErrorKind::PermissionDenied => Err(BackupError::PermissionDenied),
                _ => Err(BackupError::Io),
            };
        }
    };
    let stdout = child
        .stdout
        .take()
        .ok_or(BackupError::Io)
        .map_err(|_| BackupError::Io)?;
    let stderr = child
        .stderr
        .take()
        .ok_or(BackupError::Io)
        .map_err(|_| BackupError::Io)?;

    let stdout_limit = invocation.max_stdout.min(MAX_STDOUT_BYTES);
    let wait = async { child.wait().await };
    let read = async {
        // Drain both pipes at once. Reading stdout to EOF before touching
        // stderr lets a noisy child fill stderr's OS pipe and deadlock before
        // it can exit, defeating the output bounds and timeout.
        let stdout_read = read_limited(stdout, stdout_limit);
        let stderr_read = read_limited(stderr, MAX_STDERR_BYTES);
        let (stdout, stderr, status) = tokio::join!(stdout_read, stderr_read, wait);
        let (stdout, stdout_truncated) = stdout?;
        let (stderr, _) = stderr?;
        let status = status?;
        Ok::<_, std::io::Error>((stdout, stdout_truncated, stderr, status))
    };

    match tokio::time::timeout(invocation.timeout, read).await {
        Ok(Ok((stdout, stdout_truncated, stderr, status))) => Ok(ResticOutput {
            code: status.code(),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            stdout_truncated,
        }),
        Ok(Err(error)) => Err(match error.kind() {
            std::io::ErrorKind::PermissionDenied => BackupError::PermissionDenied,
            _ => BackupError::Io,
        }),
        Err(_) => Err(BackupError::Timeout {
            operation: "restic",
        }),
    }
}

async fn read_limited<R>(mut reader: R, limit: usize) -> std::io::Result<(Vec<u8>, bool)>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buffer = [0u8; 8192];
    let mut output = Vec::new();
    let mut truncated = false;
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        if output.len() < limit {
            let take = read.min(limit - output.len());
            output.extend_from_slice(&buffer[..take]);
            if take < read {
                truncated = true;
            }
        } else {
            truncated = true;
        }
    }
    Ok((output, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use tower::ServiceExt;

    #[cfg(unix)]
    #[tokio::test]
    async fn system_runner_drains_stdout_and_stderr_concurrently() {
        let output = run_system(ResticInvocation {
            program: PathBuf::from("/bin/sh"),
            args: vec![
                "-c".to_owned(),
                // This exceeds a typical pipe buffer. A sequential reader
                // would block waiting for stdout EOF while this fills stderr.
                "head -c 131072 /dev/zero >&2; printf ok".to_owned(),
            ],
            env: Vec::new(),
            timeout: Duration::from_secs(3),
            max_stdout: 16,
        })
        .await
        .expect("noisy helper should complete");

        assert_eq!(output.code, Some(0));
        assert_eq!(output.stdout, "ok");
        assert_eq!(output.stderr.len(), MAX_STDERR_BYTES);
    }

    #[derive(Debug, Clone)]
    struct FakeResponse {
        code: Option<i32>,
        stdout: String,
        stderr: String,
        create_repo: bool,
    }

    impl FakeResponse {
        fn ok(stdout: &str) -> Self {
            Self {
                code: Some(0),
                stdout: stdout.to_owned(),
                stderr: String::new(),
                create_repo: false,
            }
        }

        fn fail(stderr: &str) -> Self {
            Self {
                code: Some(1),
                stdout: String::new(),
                stderr: stderr.to_owned(),
                create_repo: false,
            }
        }
    }

    struct FakeRunner {
        calls: Mutex<Vec<ResticInvocation>>,
        responses: Mutex<VecDeque<FakeResponse>>,
        repo: PathBuf,
        available: bool,
    }

    impl FakeRunner {
        fn new(repo: PathBuf) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                responses: Mutex::new(VecDeque::new()),
                repo,
                available: true,
            }
        }

        fn push(&self, response: FakeResponse) {
            self.responses.lock().unwrap().push_back(response);
        }

        fn calls(&self) -> Vec<ResticInvocation> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl ResticRunner for FakeRunner {
        fn resolve(&self, _configured: &Path) -> Result<PathBuf, BackupError> {
            if self.available {
                Ok(PathBuf::from("/usr/bin/restic"))
            } else {
                Err(BackupError::MissingBinary {
                    program: "restic".to_owned(),
                })
            }
        }

        async fn invoke(&self, invocation: ResticInvocation) -> Result<ResticOutput, BackupError> {
            self.calls.lock().unwrap().push(invocation.clone());
            let response = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| FakeResponse::ok("[]"));
            if response.create_repo {
                std::fs::create_dir_all(&self.repo).unwrap();
                std::fs::write(self.repo.join("config"), b"fake").unwrap();
            }
            Ok(ResticOutput {
                code: response.code,
                stdout: response.stdout,
                stderr: response.stderr,
                stdout_truncated: false,
            })
        }
    }

    struct Fixture {
        _temp: tempfile::TempDir,
        repo: PathBuf,
        source: PathBuf,
        restore: PathBuf,
        password: PathBuf,
        secret: String,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let repo = temp.path().join("repo");
            let source = temp.path().join("source");
            let restore = temp.path().join("restore");
            let password = temp.path().join("password");
            std::fs::create_dir_all(&source).unwrap();
            std::fs::create_dir_all(&restore).unwrap();
            let secret = "correct-horse-battery-staple".to_owned();
            std::fs::write(&password, &secret).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&password, std::fs::Permissions::from_mode(0o600))
                    .unwrap();
            }
            Self {
                _temp: temp,
                repo,
                source,
                restore,
                password,
                secret,
            }
        }

        fn config(&self) -> BackupConfig {
            BackupConfig::local(
                self.repo.clone(),
                self.password.clone(),
                vec![self.source.clone()],
                vec![self.restore.clone()],
            )
        }

        fn service(&self, runner: Arc<FakeRunner>) -> BackupService {
            BackupService::with_runner(self.config(), runner).unwrap()
        }

        fn initialize_repo(&self) {
            std::fs::create_dir_all(&self.repo).unwrap();
            std::fs::write(self.repo.join("config"), b"fake").unwrap();
        }
    }

    fn snapshot_json(id: &str, time: &str) -> String {
        json!([{
            "id": id,
            "short_id": &id[..8],
            "time": time,
            "hostname": "node",
            "tags": ["t1"],
            "paths": ["/tmp/source"],
            "program_version": "restic 0.20.0",
        }])
        .to_string()
    }

    #[tokio::test]
    async fn run_uses_exact_argv_and_never_puts_the_password_in_argv_or_env() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        runner.push(FakeResponse::ok(
            &json!({
                "message_type": "summary",
                "snapshot_id": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "total_files_processed": 2,
                "total_bytes_processed": 42,
            })
            .to_string(),
        ));
        let service = fixture.service(runner.clone());

        let body = service
            .run(RunRequest {
                mode: Some("smart".to_owned()),
                paths: vec![fixture.source.display().to_string()],
                tags: vec!["manual".to_owned()],
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(
            body["snapshot_id"],
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        );
        let calls = runner.calls();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(
            call.args,
            vec![
                "--no-cache".to_owned(),
                "backup".to_owned(),
                "--json".to_owned(),
                "--tag".to_owned(),
                "manual".to_owned(),
                fixture.source.display().to_string(),
            ]
        );
        assert!(call
            .env
            .iter()
            .any(|(key, value)| key == "RESTIC_PASSWORD_FILE"
                && value == &fixture.password.display().to_string()));
        assert!(!call.env.iter().any(|(key, _)| key == "RESTIC_PASSWORD"));
        assert!(!call
            .args
            .iter()
            .chain(call.env.iter().map(|(_, value)| value))
            .any(|value| value.contains(&fixture.secret)));
    }

    #[tokio::test]
    async fn init_is_idempotent_and_runs_once() {
        let fixture = Fixture::new();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        runner.push(FakeResponse {
            code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            create_repo: true,
        });
        let service = fixture.service(runner.clone());

        let first = service.init().await.unwrap();
        let second = service.init().await.unwrap();
        assert_eq!(first["already"], false);
        assert_eq!(second["already"], true);
        let calls = runner.calls();
        assert_eq!(calls.len(), 1, "second init must not invoke restic");
        assert_eq!(
            calls[0].args,
            vec!["--no-cache".to_owned(), "init".to_owned()]
        );
    }

    #[tokio::test]
    async fn run_rejects_paths_outside_the_allowlist_and_invalid_tags() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        let service = fixture.service(runner.clone());

        let outside = fixture._temp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let error = service
            .run(RunRequest {
                mode: None,
                paths: vec![outside.display().to_string()],
                tags: vec![],
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error.code(), "backup.path-not-allowed");

        let error = service
            .run(RunRequest {
                mode: None,
                paths: vec![],
                tags: vec!["bad tag".to_owned()],
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error.code(), "backup.tag-invalid");

        std::fs::create_dir_all(fixture.source.join("sub")).unwrap();
        let traversal = fixture.source.join("sub").join("..").join("hello.txt");
        let error = service
            .run(RunRequest {
                mode: None,
                paths: vec![traversal.display().to_string()],
                tags: vec![],
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error.code(), "backup.path-not-allowed");
        assert!(runner.calls().is_empty());
    }

    #[tokio::test]
    async fn snapshots_are_bounded_and_do_not_include_secrets() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        let mut entries = Vec::new();
        for index in 0..5 {
            entries.push(json!({
                "id": format!("{:064x}", index),
                "short_id": format!("{:08x}", index),
                "time": format!("2026-11-2{}T00:00:00Z", index),
                "hostname": "node",
                "tags": [],
                "paths": [fixture.source.display().to_string()],
            }));
        }
        runner.push(FakeResponse::ok(&Value::Array(entries).to_string()));
        let service = fixture.service(runner.clone());

        let body = service.snapshots(Some(2)).await.unwrap();
        assert_eq!(body["count"], 2);
        assert_eq!(body["truncated"], true);
        assert_eq!(body["snapshots"][0]["id"], format!("{:064x}", 4));
        assert!(!body.to_string().contains(&fixture.secret));
        assert_eq!(
            runner.calls()[0].args,
            vec![
                "--no-cache".to_owned(),
                "snapshots".to_owned(),
                "--json".to_owned()
            ]
        );
    }

    #[tokio::test]
    async fn stats_extracts_known_numbers_and_never_passes_extra_fields_through() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        runner.push(FakeResponse::ok(
            &json!({
                "total_size": 1000,
                "total_file_count": 3,
                "snapshots_count": 2,
            })
            .to_string(),
        ));
        runner.push(FakeResponse::ok(
            &json!({
                "total_size": 800,
                "total_file_count": 2,
                "snapshots_count": 2,
            })
            .to_string(),
        ));
        runner.push(FakeResponse::ok(
            &json!({
                "total_size": 600,
                "total_uncompressed_size": 900,
                "total_blob_count": 4,
                "compression_ratio": 1.5,
                "compression_space_saving": 33.3,
                "snapshots_count": 2,
                "unexpected": fixture.secret,
            })
            .to_string(),
        ));
        let service = fixture.service(runner.clone());

        let body = service.stats().await.unwrap();
        assert_eq!(body["snapshots"]["count"], 2);
        assert_eq!(body["restore"]["size_bytes"], 1000);
        assert_eq!(body["restore"]["file_count"], 3);
        assert_eq!(body["unique"]["size_bytes"], 800);
        assert_eq!(body["unique"]["file_count"], 2);
        assert_eq!(body["repository"]["size_bytes"], 600);
        assert_eq!(body["repository"]["uncompressed_size_bytes"], 900);
        assert_eq!(body["repository"]["blob_count"], 4);
        assert_eq!(body["repository"]["compression_ratio"], 1.5);
        assert!(!body.to_string().contains(&fixture.secret));
        assert!(body.get("unexpected").is_none());

        let calls = runner.calls();
        assert_eq!(calls.len(), 3);
        for (call, mode) in calls
            .iter()
            .zip(["restore-size", "files-by-contents", "raw-data"])
        {
            assert_eq!(
                call.args,
                vec![
                    "--no-cache".to_owned(),
                    "stats".to_owned(),
                    "--mode".to_owned(),
                    mode.to_owned(),
                    "--json".to_owned(),
                ]
            );
        }
    }

    #[tokio::test]
    async fn verify_uses_a_bounded_read_data_subset_and_reports_success_only_from_restic() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        runner.push(FakeResponse::ok(
            &json!({
                "message_type": "summary",
                "num_errors": 0,
                "broken_packs": null,
                "suggest_repair_index": false,
                "suggest_prune": false,
            })
            .to_string(),
        ));
        let service = fixture.service(runner.clone());

        let body = service
            .verify(VerifyRequest {
                read_data_percent: Some(2),
                read_data_subset: None,
            })
            .await
            .unwrap();
        assert_eq!(body["verified"], true);
        assert_eq!(body["integrity"], "restic-check");
        assert_eq!(body["read_data_subset"], "2%");
        assert_eq!(body["read_data_percent"], 2);
        assert_eq!(body["errors"], 0);
        assert_eq!(
            runner.calls()[0].args,
            vec![
                "--no-cache".to_owned(),
                "check".to_owned(),
                "--read-data-subset".to_owned(),
                "2%".to_owned(),
                "--json".to_owned(),
            ]
        );

        runner.push(FakeResponse::ok(
            &json!({
                "message_type": "summary",
                "num_errors": 0,
            })
            .to_string(),
        ));
        let body = service
            .verify(VerifyRequest {
                read_data_percent: None,
                read_data_subset: Some("5%".to_owned()),
            })
            .await
            .unwrap();
        assert_eq!(body["read_data_subset"], "5%");
    }

    #[tokio::test]
    async fn verify_failures_never_claim_integrity() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        let service = fixture.service(runner.clone());

        for (percent, subset) in [
            (Some(0), None),
            (Some(6), None),
            (None, Some("7%".to_owned())),
            (None, Some("2/t".to_owned())),
        ] {
            let error = service
                .verify(VerifyRequest {
                    read_data_percent: percent,
                    read_data_subset: subset,
                })
                .await
                .unwrap_err();
            assert_eq!(error.code(), "backup.subset-invalid");
            assert_eq!(error.status(), StatusCode::BAD_REQUEST);
        }
        assert!(runner.calls().is_empty());

        runner.push(FakeResponse {
            code: Some(1),
            stdout: json!({
                "message_type": "summary",
                "num_errors": 3,
                "broken_packs": ["a".repeat(64)],
            })
            .to_string(),
            stderr: String::new(),
            create_repo: false,
        });
        let error = service.verify(VerifyRequest::default()).await.unwrap_err();
        assert_eq!(error.code(), "backup.restic-failed");
        assert_eq!(error.status(), StatusCode::BAD_GATEWAY);
        let message = error.to_string();
        assert!(message.contains("3 error"), "{message}");
        assert!(!message.to_ascii_lowercase().contains("verified"));

        runner.push(FakeResponse {
            code: Some(0),
            stdout: json!({
                "message_type": "summary",
                "num_errors": 2,
            })
            .to_string(),
            stderr: String::new(),
            create_repo: false,
        });
        let error = service.verify(VerifyRequest::default()).await.unwrap_err();
        assert_eq!(error.code(), "backup.restic-failed");

        runner.push(FakeResponse {
            code: Some(0),
            stdout: json!({"message_type": "summary"}).to_string(),
            stderr: String::new(),
            create_repo: false,
        });
        let error = service.verify(VerifyRequest::default()).await.unwrap_err();
        assert_eq!(error.code(), "backup.restic-failed");
    }

    #[tokio::test]
    async fn estimate_uses_the_run_allow_list_and_dry_run_argv() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        runner.push(FakeResponse::ok(
            &json!({
                "message_type": "summary",
                "total_files_processed": 5,
                "total_bytes_processed": 12345,
                "snapshot_id": "not-a-real-snapshot",
            })
            .to_string(),
        ));
        let service = fixture.service(runner.clone());

        let body = service
            .estimate(EstimateRequest {
                paths: vec![fixture.source.display().to_string()],
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(body["estimated"], true);
        assert_eq!(body["estimated_bytes"], 12345);
        assert_eq!(body["file_count"], 5);
        assert_eq!(body["method"], "restic-backup-dry-run");
        assert_eq!(body["paths"][0], fixture.source.display().to_string());
        assert!(body["summary"].get("snapshot_id").is_none());
        assert_eq!(
            runner.calls()[0].args,
            vec![
                "--no-cache".to_owned(),
                "backup".to_owned(),
                "--dry-run".to_owned(),
                "--json".to_owned(),
                fixture.source.display().to_string(),
            ]
        );

        let outside = fixture._temp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let error = service
            .estimate(EstimateRequest {
                paths: vec![outside.display().to_string()],
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error.code(), "backup.path-not-allowed");
        assert_eq!(runner.calls().len(), 1);
    }

    #[tokio::test]
    async fn estimate_reports_unsupported_restic_versions_and_missing_summaries_typed() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        let service = fixture.service(runner.clone());

        runner.push(FakeResponse::fail("unknown flag: --dry-run\n"));
        let error = service
            .estimate(EstimateRequest::default())
            .await
            .unwrap_err();
        assert_eq!(error.code(), "backup.estimate-unsupported");
        assert_eq!(error.status(), StatusCode::NOT_IMPLEMENTED);

        runner.push(FakeResponse::ok(""));
        let error = service
            .estimate(EstimateRequest::default())
            .await
            .unwrap_err();
        assert_eq!(error.code(), "backup.restic-failed");
        assert!(!error.to_string().to_ascii_lowercase().contains("estimated"));
    }

    #[tokio::test]
    async fn app_inventory_surfaces_stay_typed_501_and_do_not_invent_apps() {
        let app = router(None);
        let (status, body) = get(app.clone(), "/backup/apps").await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["ok"], false);
        assert_eq!(body["supported"], false);
        assert_eq!(body["capability"], "backup");
        assert_eq!(body["code"], "backup.unsupported");
        assert!(body["reason"]
            .as_str()
            .unwrap()
            .contains("does not record an OS application"));
        assert!(body.get("apps").is_none());

        let (status, body) = post(app, "/backup/apps/restore", json!({"names": ["firefox"]})).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body["code"], "backup.unsupported");
        assert_eq!(body["surface"], "/backup/apps/restore");
        assert!(body.get("restored").is_none());
    }

    #[tokio::test]
    async fn oversized_json_requests_are_rejected_before_deserialization() {
        let payload = format!("{{\"paths\":[\"{}\"]}}", "x".repeat(MAX_REQUEST_BODY_BYTES));
        let response = router(None)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/backup/run")
                    .header("content-type", "application/json")
                    .body(Body::from(payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn stats_verify_estimate_routes_are_typed_not_configured_without_a_repo() {
        let app = router(None);
        let (status, body) = get(app.clone(), "/backup/stats").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["code"], "backup.not-configured");

        for (uri, body) in [
            ("/backup/verify", json!({})),
            ("/backup/estimate", json!({})),
        ] {
            let (status, response) = post(app.clone(), uri, body).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
            assert_eq!(response["code"], "backup.not-configured", "{uri}");
        }
    }

    #[tokio::test]
    async fn restore_rejects_traversal_symlink_and_unknown_roots() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        let service = fixture.service(runner.clone());

        for target in [
            "/etc/passwd".to_owned(),
            fixture
                .restore
                .join("..")
                .join("escape")
                .display()
                .to_string(),
            fixture
                .restore
                .join("inside")
                .join("..")
                .join("other")
                .display()
                .to_string(),
            fixture.restore.display().to_string(),
        ] {
            let error = service
                .restore(RestoreRequest {
                    snapshot_id: Some("0123456789abcdef".to_owned()),
                    source_path: Some("/".to_owned()),
                    target_path: Some(target),
                    snapshot: None,
                })
                .await
                .unwrap_err();
            assert!(
                matches!(
                    error.code(),
                    "backup.restore-path-denied" | "backup.restore-target-required"
                ),
                "unexpected {error:?}"
            );
        }

        #[cfg(unix)]
        {
            let link = fixture.restore.join("link");
            std::os::unix::fs::symlink("/etc", &link).unwrap();
            let error = service
                .restore(RestoreRequest {
                    snapshot_id: Some("0123456789abcdef".to_owned()),
                    source_path: Some("/".to_owned()),
                    target_path: Some(link.join("sub").display().to_string()),
                    snapshot: None,
                })
                .await
                .unwrap_err();
            assert_eq!(error.code(), "backup.restore-path-denied");
        }
        assert!(runner.calls().is_empty());
    }

    #[tokio::test]
    async fn restore_uses_exact_argv_and_a_validated_target() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        runner.push(FakeResponse::ok(""));
        let service = fixture.service(runner.clone());
        let target = fixture.restore.join("bundle").join("files");

        let body = service
            .restore(RestoreRequest {
                snapshot_id: Some("0123456789abcdef".to_owned()),
                source_path: Some("/srv/data".to_owned()),
                target_path: Some(target.display().to_string()),
                snapshot: None,
            })
            .await
            .unwrap();
        assert_eq!(body["restored"], true);
        let canonical = std::fs::canonicalize(&target).unwrap();
        assert_eq!(
            runner.calls()[0].args,
            vec![
                "--no-cache".to_owned(),
                "restore".to_owned(),
                "0123456789abcdef".to_owned(),
                "--target".to_owned(),
                canonical.display().to_string(),
                "--include".to_owned(),
                "/srv/data".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn delete_is_exact_and_rejects_latest_or_ambiguous_prefixes() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        let id = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        runner.push(FakeResponse::ok(&snapshot_json(id, "2026-11-25T00:00:00Z")));
        runner.push(FakeResponse::ok(""));
        let service = fixture.service(runner.clone());

        let error = service.delete_snapshot("latest").await.unwrap_err();
        assert_eq!(error.code(), "backup.snapshot-invalid");

        let body = service.delete_snapshot(&id[..8]).await.unwrap();
        assert_eq!(body["deleted"], id);
        assert_eq!(body["policy"], "exact-snapshot-only");
        let calls = runner.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[1].args,
            vec![
                "--no-cache".to_owned(),
                "forget".to_owned(),
                id.to_owned(),
                "--prune".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn missing_binary_and_password_permissions_are_typed() {
        let fixture = Fixture::new();
        let runner = Arc::new(FakeRunner {
            calls: Mutex::new(Vec::new()),
            responses: Mutex::new(VecDeque::new()),
            repo: fixture.repo.clone(),
            available: false,
        });
        let service = fixture.service(runner);
        let error = service.status().await.unwrap_err();
        assert_eq!(error.code(), "backup.restic-missing");
        assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
            let service = fixture.service(runner);
            std::fs::set_permissions(&fixture.password, std::fs::Permissions::from_mode(0o644))
                .unwrap();
            let error = service.status().await.unwrap_err();
            assert_eq!(error.code(), "backup.password-permissions");
            assert_eq!(error.status(), StatusCode::FORBIDDEN);
        }
    }

    #[tokio::test]
    async fn typed_failures_are_classified() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        runner.push(FakeResponse::fail(
            "Fatal: wrong password or no key found\n",
        ));
        let service = fixture.service(runner.clone());
        let error = service
            .run(RunRequest {
                mode: None,
                paths: vec![],
                tags: vec![],
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error.code(), "backup.password-rejected");
        assert!(!error.to_string().contains(&fixture.secret));
    }

    async fn get(app: Router, uri: &str) -> (StatusCode, Value) {
        let response = app
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn post(app: Router, uri: &str, body: Value) -> (StatusCode, Value) {
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn routes_show_unconfigured_status_and_typed_errors() {
        let app = router(None);
        let (status, body) = get(app.clone(), "/backup/status").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["configured"], false);
        assert_eq!(body["repo"]["state"], "unconfigured");

        let (status, body) = post(app, "/backup/run", json!({})).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["code"], "backup.not-configured");
    }

    #[tokio::test]
    async fn routes_return_ready_status_and_real_run_summary() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        runner.push(FakeResponse::ok(&snapshot_json(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "2026-11-25T00:00:00Z",
        )));
        runner.push(FakeResponse::ok(
            &json!({"message_type": "summary", "snapshot_id": "abc"}).to_string(),
        ));
        let app = router(Some(fixture.service(runner)));

        let (status, body) = get(app.clone(), "/backup/status").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["repo"]["state"], "ready");
        assert_eq!(body["last_snapshot"]["short_id"], "01234567");

        let (status, body) = post(
            app,
            "/backup/run",
            json!({"mode": "smart", "tags": ["manual"]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["snapshot_id"], "abc");
        assert_eq!(body["paths"][0], fixture.source.display().to_string());
    }

    #[tokio::test]
    async fn routes_expose_stats_verify_and_estimate_documents() {
        let fixture = Fixture::new();
        fixture.initialize_repo();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        runner.push(FakeResponse::ok(
            &json!({
                "total_size": 1000,
                "total_file_count": 3,
                "snapshots_count": 1,
            })
            .to_string(),
        ));
        runner.push(FakeResponse::ok(
            &json!({
                "total_size": 800,
                "total_file_count": 2,
                "snapshots_count": 1,
            })
            .to_string(),
        ));
        runner.push(FakeResponse::ok(
            &json!({
                "total_size": 600,
                "total_uncompressed_size": 900,
                "total_blob_count": 4,
                "snapshots_count": 1,
            })
            .to_string(),
        ));
        runner.push(FakeResponse::ok(
            &json!({"message_type": "summary", "num_errors": 0}).to_string(),
        ));
        runner.push(FakeResponse::ok(
            &json!({
                "message_type": "summary",
                "total_files_processed": 3,
                "total_bytes_processed": 1000,
                "snapshot_id": "dry-run",
            })
            .to_string(),
        ));
        let app = router(Some(fixture.service(runner)));

        let (status, body) = get(app.clone(), "/backup/stats").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["snapshots"]["count"], 1);
        assert_eq!(body["repository"]["size_bytes"], 600);
        assert_eq!(body["unique"]["size_bytes"], 800);

        let (status, body) = post(
            app.clone(),
            "/backup/verify",
            json!({"read_data_percent": 1}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["verified"], true);
        assert_eq!(body["read_data_subset"], "1%");

        let (status, body) = post(
            app,
            "/backup/estimate",
            json!({"paths": [fixture.source.display().to_string()]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["estimated_bytes"], 1000);
        assert_eq!(body["file_count"], 3);
        assert_eq!(body["method"], "restic-backup-dry-run");
    }

    /// Live end-to-end against the real restic binary. Skips cleanly when the
    /// host has no restic, so the normal unit suite stays portable.
    #[tokio::test]
    async fn live_restic_init_run_restore_delete_round_trip() {
        if std::process::Command::new("restic")
            .arg("version")
            .output()
            .is_err()
        {
            eprintln!("skipping live restic test: restic is not installed");
            return;
        }

        let fixture = Fixture::new();
        let nested = fixture.source.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let text_path = fixture.source.join("hello.txt");
        let nested_path = nested.join("bytes.bin");
        let empty_path = nested.join("empty");
        let text = b"hello from the ozma live backup test\n";
        let bytes: Vec<u8> = (0u8..=255).cycle().take(8192).collect();
        std::fs::write(&text_path, text).unwrap();
        std::fs::write(&nested_path, &bytes).unwrap();
        std::fs::write(&empty_path, b"").unwrap();

        let service = BackupService::new(fixture.config()).unwrap();
        let first = service.init().await.unwrap();
        assert_eq!(first["initialized"], true);
        assert_eq!(first["already"], false);
        let second = service.init().await.unwrap();
        assert_eq!(second["already"], true);

        let run = service
            .run(RunRequest {
                mode: Some("smart".to_owned()),
                paths: vec![fixture.source.display().to_string()],
                tags: vec!["live-test".to_owned()],
                ..Default::default()
            })
            .await
            .unwrap();
        let snapshot_id = run["snapshot_id"]
            .as_str()
            .expect("live restic run returns a snapshot id")
            .to_owned();
        assert_eq!(snapshot_id.len(), 64, "{snapshot_id}");

        let snapshots = service.snapshots(Some(10)).await.unwrap();
        assert_eq!(snapshots["count"], 1);
        assert_eq!(snapshots["snapshots"][0]["id"], snapshot_id);

        let target = fixture.restore.join("live-restore");
        let restored = service
            .restore(RestoreRequest {
                snapshot_id: Some(snapshot_id.clone()),
                source_path: Some("/".to_owned()),
                target_path: Some(target.display().to_string()),
                snapshot: None,
            })
            .await
            .unwrap();
        assert_eq!(restored["restored"], true);

        // Restic restores absolute snapshot paths below --target.
        let restored_root = target.join(fixture.source.strip_prefix("/").unwrap());
        assert_eq!(
            std::fs::read(restored_root.join("hello.txt")).unwrap(),
            text
        );
        assert_eq!(
            std::fs::read(restored_root.join("nested/bytes.bin")).unwrap(),
            bytes
        );
        assert_eq!(
            std::fs::read(restored_root.join("nested/empty")).unwrap(),
            b""
        );

        let status = service.status().await.unwrap();
        assert_eq!(status["repo"]["state"], "ready");
        assert_eq!(status["sources"][0], fixture.source.display().to_string());

        let deleted = service.delete_snapshot(&snapshot_id).await.unwrap();
        assert_eq!(deleted["deleted"], snapshot_id);
        assert_eq!(deleted["policy"], "exact-snapshot-only");
        let after = service.snapshots(Some(10)).await.unwrap();
        assert_eq!(after["count"], 0);
    }

    /// Live stats/estimate/verify evidence against a real restic repository,
    /// including a real damaged-pack failure that must never report success.
    #[tokio::test]
    async fn live_restic_stats_estimate_verify_and_damaged_pack_failure() {
        if std::process::Command::new("restic")
            .arg("version")
            .output()
            .is_err()
        {
            eprintln!("skipping live restic test: restic is not installed");
            return;
        }

        let fixture = Fixture::new();
        std::fs::write(fixture.source.join("hello.txt"), b"live stats and verify\n").unwrap();
        std::fs::write(fixture.source.join("payload.bin"), vec![7u8; 8192]).unwrap();

        let service = BackupService::new(fixture.config()).unwrap();
        service.init().await.unwrap();
        let run = service
            .run(RunRequest {
                mode: Some("smart".to_owned()),
                paths: vec![],
                tags: vec!["live-stats".to_owned()],
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(run["ok"], true);

        let estimate = service.estimate(EstimateRequest::default()).await.unwrap();
        assert_eq!(estimate["estimated"], true);
        assert_eq!(estimate["method"], "restic-backup-dry-run");
        assert!(
            estimate["estimated_bytes"].as_u64().unwrap() >= 8192,
            "{estimate}"
        );
        assert_eq!(estimate["file_count"], 2);

        let stats = service.stats().await.unwrap();
        assert_eq!(stats["snapshots"]["count"], 1);
        assert!(stats["repository"]["size_bytes"].as_u64().unwrap() > 0);
        assert!(stats["unique"]["size_bytes"].as_u64().unwrap() >= 8192);
        assert!(stats["restore"]["file_count"].as_u64().unwrap() >= 2);

        let verify = service
            .verify(VerifyRequest {
                read_data_percent: Some(1),
                read_data_subset: None,
            })
            .await
            .unwrap();
        assert_eq!(verify["verified"], true);
        assert_eq!(verify["read_data_subset"], "1%");
        assert_eq!(verify["errors"], 0);

        // Remove one pack file so restic check must report repository damage.
        let mut pack = None;
        for shard in std::fs::read_dir(fixture.repo.join("data")).unwrap() {
            let shard = shard.unwrap();
            if !shard.file_type().unwrap().is_dir() {
                continue;
            }
            for entry in std::fs::read_dir(shard.path()).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_file() {
                    pack = Some(entry.path());
                    break;
                }
            }
            if pack.is_some() {
                break;
            }
        }
        std::fs::remove_file(pack.expect("repository contains a pack file")).unwrap();

        let error = service
            .verify(VerifyRequest {
                read_data_percent: Some(1),
                read_data_subset: None,
            })
            .await
            .unwrap_err();
        assert_eq!(error.code(), "backup.restic-failed");
        assert!(error.to_string().contains("error"), "{error}");
        assert!(!error.to_string().to_ascii_lowercase().contains("verified"));
    }

    #[test]
    fn cloud_repo_uri_validation_accepts_valid_targets_and_rejects_unsafe_inputs() {
        // Valid targets
        let (s3, auth) = parse_cloud_repo_uri("s3:s3.amazonaws.com/ozma-backups/node-1").unwrap();
        assert!(auth.is_none());
        assert_eq!(s3.scheme(), "s3");
        assert_eq!(s3.uri(), "s3:s3.amazonaws.com/ozma-backups/node-1");

        let (s3_https, _) =
            parse_cloud_repo_uri("s3:https://s3.us-east-1.example.com:9000/my-bucket").unwrap();
        assert_eq!(
            s3_https.uri(),
            "s3:https://s3.us-east-1.example.com:9000/my-bucket"
        );

        let (b2, _) = parse_cloud_repo_uri("b2:ozma-b2-bucket:prod/host1").unwrap();
        assert_eq!(b2.scheme(), "b2");
        assert_eq!(b2.uri(), "b2:ozma-b2-bucket:prod/host1");

        let (rclone, _) = parse_cloud_repo_uri("rclone:my-gdrive:ozma/backups").unwrap();
        assert_eq!(rclone.scheme(), "rclone");
        assert_eq!(rclone.uri(), "rclone:my-gdrive:ozma/backups");

        let (rest, rest_auth) =
            parse_cloud_repo_uri("rest:https://backup.example.com:8443/repos/node1").unwrap();
        assert!(rest_auth.is_none());
        assert_eq!(rest.scheme(), "rest");
        assert_eq!(
            rest.uri(),
            "rest:https://backup.example.com:8443/repos/node1"
        );

        // Reject malformed URIs, control chars, shell metacharacters, empty buckets/remotes,
        // unsafe schemes, and SSRF targets.
        let invalid = [
            "",
            "sftp:user@backup.example.com:/repo",
            "azure:container:/path",
            "gs:bucket:/path",
            "s3://my-bucket/prefix",
            "s3:http://s3.example.com/my-bucket",
            "s3:s3.example.com/",
            "s3:s3.example.com/../etc",
            "s3:s3.example.com/bucket/../../etc",
            "s3:s3.example.com/bucket;rm -rf /",
            "s3:s3.example.com/bucket\n",
            "s3:s3.example.com/bucket\0",
            "s3:s3.example.com/bucket`id`",
            "s3:s3.example.com/bucket$(id)",
            "b2:",
            "b2:bucket:a:b",
            "b2:-bad-bucket",
            "b2:bucket:../escape",
            "rclone:",
            "rclone:only-remote-no-colon",
            "rclone::path",
            "rclone:-bad:path",
            "rclone:remote:../escape",
            "rest:http://backup.example.com/repo",
            "rest:backup.example.com/repo",
            "rest:https://localhost/repo",
            "rest:https://localhost.localdomain/repo",
            "rest:https://metadata.google.internal/repo",
            "rest:https://nas.local/repo",
            "rest:https://redis/repo",
            "rest:https://127.0.0.1:8000/repo",
            "rest:https://10.0.0.5:8000/repo",
            "rest:https://172.16.0.10:8000/repo",
            "rest:https://192.168.1.10:8000/repo",
            "rest:https://169.254.169.254/latest/meta-data",
            "rest:https://100.64.0.1/repo",
            "rest:https://0.0.0.0/repo",
            "rest:https://[::1]:8000/repo",
            "rest:https://[fe80::1]:8000/repo",
            "rest:https://[fc00::1]:8000/repo",
            "rest:https://[::ffff:127.0.0.1]:8000/repo",
            "s3:127.0.0.1:9000/bucket",
            "s3:169.254.169.254/bucket",
            "rest:https://backup.example.com/repo?foo=bar",
            "rest:https://backup.example.com/repo#frag",
            "rest:https://backup.example.com/repo/../secret",
        ];
        for uri in invalid {
            let err = parse_cloud_repo_uri(uri).unwrap_err();
            assert_eq!(err.code(), "backup.repo-invalid", "uri={uri:?}");
        }
    }

    #[tokio::test]
    async fn cloud_credentials_inject_structured_env_and_redact_secrets() {
        let fixture = Fixture::new();

        // 1. S3 credentials: env mapping + Debug redaction + error detail redaction
        let s3_creds = CloudCredentials::S3 {
            access_key_id: "AKIA_TEST_KEY".to_owned(),
            secret_access_key: "super-secret-s3-key".to_owned(),
            session_token: Some("session-tok-123".to_owned()),
            region: Some("us-west-2".to_owned()),
        };
        let debug_str = format!("{s3_creds:?}");
        assert!(!debug_str.contains("AKIA_TEST_KEY"));
        assert!(!debug_str.contains("super-secret-s3-key"));
        assert!(!debug_str.contains("session-tok-123"));
        assert!(debug_str.contains("[REDACTED]"));

        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        runner.push(FakeResponse::ok("[]")); // status -> snapshots_raw
        runner.push(FakeResponse::fail(
            "Fatal: failed with key super-secret-s3-key and AKIA_TEST_KEY",
        )); // init failure

        let config = BackupConfig::cloud(
            "s3:s3.amazonaws.com/ozma-bucket/prefix",
            Some(s3_creds),
            fixture.password.clone(),
            vec![fixture.source.clone()],
            vec![fixture.restore.clone()],
        );
        let service = BackupService::with_runner(config, runner.clone()).unwrap();
        let status = service.status().await.unwrap();
        assert_eq!(status["repo"]["kind"], "cloud");
        assert_eq!(status["repo"]["scheme"], "s3");
        assert_eq!(
            status["repo"]["path"],
            "s3:s3.amazonaws.com/ozma-bucket/prefix"
        );
        let status_text = status.to_string();
        assert!(!status_text.contains("AKIA_TEST_KEY"));
        assert!(!status_text.contains("super-secret-s3-key"));

        let init_err = service.init().await.unwrap_err();
        assert_eq!(init_err.code(), "backup.restic-failed");
        let err_text = init_err.to_string();
        assert!(!err_text.contains("super-secret-s3-key"), "{err_text}");
        assert!(!err_text.contains("AKIA_TEST_KEY"), "{err_text}");
        assert!(err_text.contains("[REDACTED]"), "{err_text}");

        let calls = runner.calls();
        assert_eq!(calls.len(), 2);
        assert!(calls[0]
            .env
            .contains(&("AWS_ACCESS_KEY_ID".to_owned(), "AKIA_TEST_KEY".to_owned())));
        assert!(calls[0].env.contains(&(
            "AWS_SECRET_ACCESS_KEY".to_owned(),
            "super-secret-s3-key".to_owned()
        )));
        assert!(calls[0]
            .env
            .contains(&("AWS_SESSION_TOKEN".to_owned(), "session-tok-123".to_owned())));
        assert!(calls[0]
            .env
            .contains(&("AWS_DEFAULT_REGION".to_owned(), "us-west-2".to_owned())));

        // 2. B2 credentials
        let b2_runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        b2_runner.push(FakeResponse::ok("[]"));
        let b2_service = BackupService::with_runner(
            BackupConfig::cloud(
                "b2:ozma-b2:sub",
                Some(CloudCredentials::B2 {
                    account_id: "b2-acct".to_owned(),
                    account_key: "b2-secret-key".to_owned(),
                }),
                fixture.password.clone(),
                vec![fixture.source.clone()],
                vec![],
            ),
            b2_runner.clone(),
        )
        .unwrap();
        b2_service.snapshots(None).await.unwrap();
        let b2_env = &b2_runner.calls()[0].env;
        assert!(b2_env.contains(&("B2_ACCOUNT_ID".to_owned(), "b2-acct".to_owned())));
        assert!(b2_env.contains(&("B2_ACCOUNT_KEY".to_owned(), "b2-secret-key".to_owned())));

        // 3. Rclone credentials
        let rclone_runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        rclone_runner.push(FakeResponse::ok("[]"));
        let mut opts = BTreeMap::new();
        opts.insert("client-secret".to_owned(), "rclone-sec".to_owned());
        let rclone_service = BackupService::with_runner(
            BackupConfig::cloud(
                "rclone:my-drive:backups",
                Some(CloudCredentials::Rclone {
                    remote_name: "my-drive".to_owned(),
                    remote_type: "drive".to_owned(),
                    options: opts,
                }),
                fixture.password.clone(),
                vec![fixture.source.clone()],
                vec![],
            ),
            rclone_runner.clone(),
        )
        .unwrap();
        rclone_service.snapshots(None).await.unwrap();
        let rclone_env = &rclone_runner.calls()[0].env;
        assert!(
            rclone_env.contains(&("RCLONE_CONFIG_MY_DRIVE_TYPE".to_owned(), "drive".to_owned()))
        );
        assert!(rclone_env.contains(&(
            "RCLONE_CONFIG_MY_DRIVE_CLIENT_SECRET".to_owned(),
            "rclone-sec".to_owned()
        )));

        // 4. REST URL embedded userinfo is stripped from RESTIC_REPOSITORY and status,
        //    and injected as RESTIC_REST_USERNAME / RESTIC_REST_PASSWORD.
        let rest_runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        rest_runner.push(FakeResponse::ok("[]"));
        let rest_service = BackupService::with_runner(
            BackupConfig::cloud(
                "rest:https://alice:s3cr3t-pass@backup.example.com:8443/repo1",
                None,
                fixture.password.clone(),
                vec![fixture.source.clone()],
                vec![],
            ),
            rest_runner.clone(),
        )
        .unwrap();
        let rest_status = rest_service.status().await.unwrap();
        assert_eq!(
            rest_status["repo"]["path"],
            "rest:https://backup.example.com:8443/repo1"
        );
        assert!(!rest_status.to_string().contains("alice"));
        assert!(!rest_status.to_string().contains("s3cr3t-pass"));
        let rest_env = &rest_runner.calls()[0].env;
        assert!(rest_env.contains(&(
            "RESTIC_REPOSITORY".to_owned(),
            "rest:https://backup.example.com:8443/repo1".to_owned()
        )));
        assert!(rest_env.contains(&("RESTIC_REST_USERNAME".to_owned(), "alice".to_owned())));
        assert!(rest_env.contains(&("RESTIC_REST_PASSWORD".to_owned(), "s3cr3t-pass".to_owned())));

        // 5. Mismatched credentials & control chars are rejected
        let mismatch = BackupService::with_runner(
            BackupConfig::cloud(
                "s3:s3.amazonaws.com/ozma-bucket",
                Some(CloudCredentials::B2 {
                    account_id: "id".to_owned(),
                    account_key: "key".to_owned(),
                }),
                fixture.password.clone(),
                vec![fixture.source.clone()],
                vec![],
            ),
            Arc::new(FakeRunner::new(fixture.repo.clone())),
        );
        assert_eq!(mismatch.err().unwrap().code(), "backup.credentials-invalid");

        let control_cred = BackupService::with_runner(
            BackupConfig::cloud(
                "b2:ozma-bucket",
                Some(CloudCredentials::B2 {
                    account_id: "id\nnewline".to_owned(),
                    account_key: "key".to_owned(),
                }),
                fixture.password.clone(),
                vec![fixture.source.clone()],
                vec![],
            ),
            Arc::new(FakeRunner::new(fixture.repo.clone())),
        );
        assert_eq!(
            control_cred.err().unwrap().code(),
            "backup.credentials-invalid"
        );
    }

    #[tokio::test]
    async fn cloud_backup_lifecycle_works_with_fake_runner() {
        let fixture = Fixture::new();
        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        runner.push(FakeResponse::ok("")); // init
        runner.push(FakeResponse::ok(
            &json!({
                "message_type": "summary",
                "snapshot_id": "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
                "total_files_processed": 3,
                "total_bytes_processed": 1024,
            })
            .to_string(),
        )); // run
        runner.push(FakeResponse::ok(&snapshot_json(
            "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
            "2026-12-01T10:00:00Z",
        ))); // snapshots
        runner.push(FakeResponse::ok(
            &json!({"total_size": 1024, "total_file_count": 3, "snapshots_count": 1}).to_string(),
        )); // stats restore-size
        runner.push(FakeResponse::ok(
            &json!({"total_size": 1024, "total_file_count": 3}).to_string(),
        )); // stats files-by-contents
        runner.push(FakeResponse::ok(
            &json!({"total_size": 512, "total_uncompressed_size": 1024, "total_blob_count": 4})
                .to_string(),
        )); // stats raw-data

        let service = BackupService::with_runner(
            BackupConfig::cloud(
                "s3:s3.amazonaws.com/ozma-cloud-test",
                Some(CloudCredentials::S3 {
                    access_key_id: "AKIA_CLOUD".to_owned(),
                    secret_access_key: "SECRET_CLOUD".to_owned(),
                    session_token: None,
                    region: None,
                }),
                fixture.password.clone(),
                vec![fixture.source.clone()],
                vec![fixture.restore.clone()],
            ),
            runner.clone(),
        )
        .unwrap();

        let init = service.init().await.unwrap();
        assert_eq!(init["initialized"], true);
        assert_eq!(init["already"], false);

        let run = service
            .run(RunRequest {
                mode: Some("smart".to_owned()),
                paths: vec![],
                tags: vec!["cloud".to_owned()],
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(run["ok"], true);
        assert_eq!(run["limitations"]["cloud_destination"], true);

        let snapshots = service.snapshots(None).await.unwrap();
        assert_eq!(snapshots["count"], 1);

        let stats = service.stats().await.unwrap();
        assert_eq!(stats["repo"]["kind"], "cloud");
        assert_eq!(stats["repo"]["scheme"], "s3");
        assert_eq!(stats["repo"]["path"], "s3:s3.amazonaws.com/ozma-cloud-test");
        assert_eq!(stats["repository"]["size_bytes"], 512);
    }

    #[tokio::test]
    async fn app_specific_backup_profiles_and_presets_resolve_bounded_paths() {
        let fixture = Fixture::new();
        fixture.initialize_repo();

        let app_root = fixture._temp.path().join("apps");
        let pg_dir = app_root.join("postgres");
        let firefox_dir = app_root.join("firefox");
        let custom_dir = fixture._temp.path().join("custom-app");
        let outside_dir = fixture._temp.path().join("outside-secret");
        std::fs::create_dir_all(&pg_dir).unwrap();
        std::fs::create_dir_all(&firefox_dir).unwrap();
        std::fs::create_dir_all(&custom_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        // Create a symlink preset ("redis" -> outside_dir) that tries to escape app_data_root.
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside_dir, app_root.join("redis")).unwrap();

        let mut profiles = BTreeMap::new();
        profiles.insert("myapp".to_owned(), custom_dir.clone());

        let runner = Arc::new(FakeRunner::new(fixture.repo.clone()));
        runner.push(FakeResponse::ok(
            &json!({
                "message_type": "summary",
                "snapshot_id": "1111111111111111111111111111111111111111111111111111111111111111",
                "total_files_processed": 4,
                "total_bytes_processed": 2048,
            })
            .to_string(),
        )); // run
        runner.push(FakeResponse::ok(
            &json!({
                "message_type": "summary",
                "total_files_processed": 2,
                "total_bytes_processed": 512,
            })
            .to_string(),
        )); // estimate

        let config = fixture
            .config()
            .with_app_profiles(profiles)
            .with_app_data_root(app_root.clone());
        let service = BackupService::with_runner(config, runner.clone()).unwrap();

        // Run with explicit profile ("myapp") + built-in preset ("postgres")
        let run = service
            .run(RunRequest {
                mode: Some("smart".to_owned()),
                paths: vec![],
                apps: vec!["myapp".to_owned()],
                presets: vec!["postgres".to_owned()],
                tags: vec!["app".to_owned()],
            })
            .await
            .unwrap();
        assert_eq!(run["selection"], "app-profiles");
        assert_eq!(run["apps"], json!(["myapp", "postgres"]));
        let calls = runner.calls();
        assert_eq!(
            calls[0].args,
            vec![
                "--no-cache".to_owned(),
                "backup".to_owned(),
                "--json".to_owned(),
                "--tag".to_owned(),
                "app".to_owned(),
                std::fs::canonicalize(&custom_dir)
                    .unwrap()
                    .display()
                    .to_string(),
                std::fs::canonicalize(&pg_dir)
                    .unwrap()
                    .display()
                    .to_string(),
            ]
        );

        // Estimate with preset ("firefox")
        let estimate = service
            .estimate(EstimateRequest {
                paths: vec![],
                apps: vec!["firefox".to_owned()],
                presets: vec![],
            })
            .await
            .unwrap();
        assert_eq!(estimate["apps"], json!(["firefox"]));
        assert_eq!(estimate["estimated_bytes"], 512);

        // Reject unknown app profile, path traversal in app name, and symlink escape
        for bad_name in ["unknown-app", "../etc", "foo/bar", "..", ""] {
            let err = service
                .run(RunRequest {
                    apps: vec![bad_name.to_owned()],
                    ..Default::default()
                })
                .await
                .unwrap_err();
            assert_eq!(err.code(), "backup.app-profile-unknown", "{bad_name}");
        }

        #[cfg(unix)]
        {
            let err = service
                .run(RunRequest {
                    presets: vec!["redis".to_owned()],
                    ..Default::default()
                })
                .await
                .unwrap_err();
            assert_eq!(err.code(), "backup.path-not-allowed");
        }

        // Reject sensitive system root in app_profiles at config validation time
        let mut bad_profiles = BTreeMap::new();
        bad_profiles.insert("sys".to_owned(), PathBuf::from("/etc"));
        let bad_config = fixture.config().with_app_profiles(bad_profiles);
        let err = BackupService::with_runner(bad_config, runner)
            .err()
            .unwrap();
        assert_eq!(err.code(), "backup.path-not-allowed");
    }
}
