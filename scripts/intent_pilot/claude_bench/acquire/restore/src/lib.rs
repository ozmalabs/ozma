//! Semantically safe session checkpoint/restore.
//!
//! The crate keeps a small, strict session state model (transcript, epoch
//! scoped permissions, pending config/credentials and tool operations) and
//! moves it between an in-memory session and checksummed on-disk snapshots.
//! Every state transition is deterministic so tests and an independent model
//! can compare exact JSON responses.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const SNAPSHOT_FORMAT: &str = "ozma.session.snapshot";
pub const SNAPSHOT_VERSION: u32 = 1;
pub const REDACTED: &str = "[REDACTED]";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Lifecycle of one tool operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpState {
    Prepared,
    Sent,
    Committed,
    Aborted,
}

impl OpState {
    pub fn as_str(self) -> &'static str {
        match self {
            OpState::Prepared => "prepared",
            OpState::Sent => "sent",
            OpState::Committed => "committed",
            OpState::Aborted => "aborted",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptRecord {
    pub id: String,
    pub role: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionDecision {
    pub decision: String,
    pub epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolOperation {
    pub request_id: String,
    pub idempotency_id: String,
    pub tool: String,
    pub request_sha256: String,
    pub state: OpState,
    pub authorized: bool,
    pub reconciliation_required: bool,
    pub result: Option<Value>,
    pub result_sha256: Option<String>,
    pub attempts: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionState {
    pub generation: u64,
    pub permission_epoch: u64,
    pub transcript: Vec<TranscriptRecord>,
    pub permissions: BTreeMap<String, PermissionDecision>,
    pub operations: Vec<ToolOperation>,
    pub pending_config: BTreeMap<String, String>,
    pub pending_credentials: BTreeMap<String, String>,
}

/// Verified snapshot contents.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub generation: u64,
    pub sha256: String,
    pub state: SessionState,
}

/// Outcome of a successful restore transformation.
#[derive(Clone, Debug)]
pub struct RestoreOutcome {
    pub state: SessionState,
    pub report: Value,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Canonical JSON bytes: object keys sorted recursively, no whitespace.
pub fn canonical_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("JSON values are always serializable")
}

pub fn canonical_value_sha256(value: &Value) -> String {
    sha256_hex(&canonical_bytes(value))
}

pub fn state_to_value(state: &SessionState) -> Value {
    serde_json::to_value(state).expect("session state is always serializable")
}

pub fn state_canonical_bytes(state: &SessionState) -> Vec<u8> {
    canonical_bytes(&state_to_value(state))
}

pub fn state_sha256(state: &SessionState) -> String {
    sha256_hex(&state_canonical_bytes(state))
}

pub fn is_lower_hex_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn required_keys(map: &Map<String, Value>, keys: &[&str]) -> bool {
    map.len() == keys.len() && keys.iter().all(|key| map.contains_key(*key))
}

fn check_snapshot_shape(envelope: &Map<String, Value>) -> Result<(), &'static str> {
    if !required_keys(
        envelope,
        &["format", "version", "generation", "sha256", "state"],
    ) {
        return Err("corrupt_envelope");
    }
    Ok(())
}

/// Validate semantic invariants of a session state.
pub fn validate_state(state: &SessionState) -> Result<(), &'static str> {
    let value = state_to_value(state);
    validate_state_value(&value)
}

fn validate_state_value(value: &Value) -> Result<(), &'static str> {
    let obj = value.as_object().ok_or("corrupt_state")?;
    if !required_keys(
        obj,
        &[
            "generation",
            "permission_epoch",
            "transcript",
            "permissions",
            "operations",
            "pending_config",
            "pending_credentials",
        ],
    ) {
        return Err("corrupt_state");
    }
    let permission_epoch = obj
        .get("permission_epoch")
        .and_then(Value::as_u64)
        .ok_or("corrupt_state")?;

    let transcript = obj
        .get("transcript")
        .and_then(Value::as_array)
        .ok_or("corrupt_state")?;
    let mut transcript_ids = BTreeSet::new();
    for record in transcript {
        let record = record.as_object().ok_or("corrupt_state")?;
        if !required_keys(record, &["id", "role", "content"]) {
            return Err("corrupt_state");
        }
        let id = record
            .get("id")
            .and_then(Value::as_str)
            .ok_or("corrupt_state")?;
        let role = record
            .get("role")
            .and_then(Value::as_str)
            .ok_or("corrupt_state")?;
        let content = record
            .get("content")
            .and_then(Value::as_str)
            .ok_or("corrupt_state")?;
        let _ = content;
        if id.is_empty() || role.is_empty() || !transcript_ids.insert(id.to_string()) {
            return Err("corrupt_state");
        }
    }

    let permissions = obj
        .get("permissions")
        .and_then(Value::as_object)
        .ok_or("corrupt_state")?;
    for (key, decision) in permissions {
        let decision = decision.as_object().ok_or("corrupt_state")?;
        if !required_keys(decision, &["decision", "epoch"]) || key.is_empty() {
            return Err("corrupt_state");
        }
        let kind = decision
            .get("decision")
            .and_then(Value::as_str)
            .ok_or("corrupt_state")?;
        let epoch = decision
            .get("epoch")
            .and_then(Value::as_u64)
            .ok_or("corrupt_state")?;
        if !matches!(kind, "allow" | "deny") || epoch > permission_epoch {
            return Err("corrupt_state");
        }
    }

    let pending_config = obj
        .get("pending_config")
        .and_then(Value::as_object)
        .ok_or("corrupt_state")?;
    let pending_credentials = obj
        .get("pending_credentials")
        .and_then(Value::as_object)
        .ok_or("corrupt_state")?;
    for map in [pending_config, pending_credentials] {
        for (key, val) in map {
            if key.is_empty() || !val.is_string() {
                return Err("corrupt_state");
            }
        }
    }

    let operations = obj
        .get("operations")
        .and_then(Value::as_array)
        .ok_or("corrupt_state")?;
    let mut request_ids = BTreeSet::new();
    let mut idempotency_ids = BTreeSet::new();
    for op in operations {
        let op = op.as_object().ok_or("corrupt_state")?;
        if !required_keys(
            op,
            &[
                "request_id",
                "idempotency_id",
                "tool",
                "request_sha256",
                "state",
                "authorized",
                "reconciliation_required",
                "result",
                "result_sha256",
                "attempts",
            ],
        ) {
            return Err("corrupt_state");
        }
        let request_id = op
            .get("request_id")
            .and_then(Value::as_str)
            .ok_or("corrupt_state")?;
        let idempotency_id = op
            .get("idempotency_id")
            .and_then(Value::as_str)
            .ok_or("corrupt_state")?;
        let tool = op
            .get("tool")
            .and_then(Value::as_str)
            .ok_or("corrupt_state")?;
        let request_sha = op
            .get("request_sha256")
            .and_then(Value::as_str)
            .ok_or("corrupt_state")?;
        let state = op
            .get("state")
            .and_then(Value::as_str)
            .ok_or("corrupt_state")?;
        let authorized = op
            .get("authorized")
            .and_then(Value::as_bool)
            .ok_or("corrupt_state")?;
        let reconciliation_required = op
            .get("reconciliation_required")
            .and_then(Value::as_bool)
            .ok_or("corrupt_state")?;
        let attempts = op
            .get("attempts")
            .and_then(Value::as_u64)
            .ok_or("corrupt_state")?;
        let result = op.get("result").expect("key checked");
        let result_sha = op.get("result_sha256").expect("key checked");

        if request_id.is_empty()
            || idempotency_id.is_empty()
            || tool.is_empty()
            || !is_lower_hex_sha(request_sha)
            || !request_ids.insert(request_id.to_string())
            || !idempotency_ids.insert(idempotency_id.to_string())
        {
            return Err("corrupt_state");
        }

        match state {
            "prepared" => {
                if reconciliation_required || !result.is_null() || !result_sha.is_null() {
                    return Err("corrupt_state");
                }
            }
            "sent" => {
                if attempts < 1 || authorized || !result.is_null() || !result_sha.is_null() {
                    return Err("corrupt_state");
                }
            }
            "committed" => {
                let result_sha_str = result_sha.as_str().ok_or("corrupt_state")?;
                if attempts < 1
                    || authorized
                    || reconciliation_required
                    || result.is_null()
                    || !is_lower_hex_sha(result_sha_str)
                    || result_sha_str != canonical_value_sha256(result)
                {
                    return Err("corrupt_state");
                }
            }
            "aborted" => {
                if authorized
                    || reconciliation_required
                    || !result.is_null()
                    || !result_sha.is_null()
                {
                    return Err("corrupt_state");
                }
            }
            _ => return Err("corrupt_state"),
        }
    }
    Ok(())
}

/// Write bytes atomically via a same-directory temp file, fsync, rename, and
/// parent directory fsync.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing file name"))?;
    let nonce = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".{}.tmp.{}.{}",
        file_name.to_string_lossy(),
        std::process::id(),
        nonce
    ));
    let result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        let dir = File::open(parent)?;
        dir.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Encode state into a checksummed snapshot envelope.
pub fn encode_snapshot(state: &SessionState) -> (Vec<u8>, String) {
    let sha256 = state_sha256(state);
    let envelope = json!({
        "format": SNAPSHOT_FORMAT,
        "version": SNAPSHOT_VERSION,
        "generation": state.generation,
        "sha256": sha256,
        "state": state_to_value(state),
    });
    (canonical_bytes(&envelope), sha256)
}

/// Decode and verify snapshot bytes. Any error is a stable rejection code and
/// never mutates caller state.
pub fn decode_snapshot(bytes: &[u8]) -> Result<Snapshot, &'static str> {
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Err("truncated_or_partial");
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|err| {
        if err.is_eof() {
            "truncated_or_partial"
        } else {
            "corrupt_json"
        }
    })?;
    let envelope = value.as_object().ok_or("corrupt_envelope")?;

    match envelope.get("format") {
        Some(Value::String(format)) if format == SNAPSHOT_FORMAT => {}
        Some(Value::String(_)) => return Err("unknown_schema"),
        _ => return Err("corrupt_envelope"),
    }
    match envelope.get("version") {
        Some(version) if version.as_u64() == Some(u64::from(SNAPSHOT_VERSION)) => {}
        Some(version) if version.as_u64().is_some() => return Err("unknown_schema"),
        _ => return Err("corrupt_envelope"),
    }
    check_snapshot_shape(envelope)?;

    let generation = envelope
        .get("generation")
        .and_then(Value::as_u64)
        .ok_or("corrupt_envelope")?;
    let declared_sha = envelope
        .get("sha256")
        .and_then(Value::as_str)
        .ok_or("corrupt_envelope")?;
    let state_value = envelope.get("state").expect("shape checked");
    let actual_sha = canonical_value_sha256(state_value);
    if declared_sha != actual_sha {
        return Err("checksum_mismatch");
    }

    validate_state_value(state_value).map_err(|_| "corrupt_state")?;
    let state: SessionState =
        serde_json::from_value(state_value.clone()).map_err(|_| "corrupt_state")?;
    if state.generation != generation {
        return Err("corrupt_envelope");
    }
    Ok(Snapshot {
        generation,
        sha256: declared_sha.to_string(),
        state,
    })
}

/// Read and verify a snapshot file.
pub fn read_snapshot(path: &Path) -> Result<Snapshot, &'static str> {
    let bytes = fs::read(path).map_err(|_| "snapshot_unreadable")?;
    decode_snapshot(&bytes)
}

/// Transform a verified snapshot into a restored state and recovery report.
/// Never replays operations; sent operations must reconcile and prepared
/// operations lose authorization. Epoch changes invalidate old permissions.
pub fn restore_transform(
    snapshot: Snapshot,
    epoch: Option<u64>,
) -> Result<RestoreOutcome, &'static str> {
    let snapshot_sha = snapshot.sha256.clone();
    let mut state = snapshot.state;
    let old_epoch = state.permission_epoch;
    let mut epoch_changed = false;
    if let Some(requested) = epoch {
        if requested < old_epoch {
            return Err("epoch_regression");
        }
        if requested > old_epoch {
            state.permission_epoch = requested;
            epoch_changed = true;
        }
    }

    let mut prepared = Vec::new();
    let mut sent = Vec::new();
    let mut committed = Vec::new();
    for op in &mut state.operations {
        match op.state {
            OpState::Prepared => {
                op.authorized = false;
                prepared.push(op.request_id.clone());
            }
            OpState::Sent => {
                op.reconciliation_required = true;
                sent.push(op.request_id.clone());
            }
            OpState::Committed => committed.push(op.request_id.clone()),
            OpState::Aborted => {}
        }
    }
    prepared.sort();
    sent.sort();
    committed.sort();

    let report = json!({
        "ok": true,
        "op": "restore",
        "accepted": true,
        "generation": state.generation,
        "permission_epoch": state.permission_epoch,
        "epoch_changed": epoch_changed,
        "version": SNAPSHOT_VERSION,
        "snapshot_sha256": snapshot_sha,
        "replayed": 0u64,
        "sent_requiring_reconciliation": sent,
        "prepared_requiring_authorization": prepared,
        "committed_operations": committed,
    });
    Ok(RestoreOutcome { state, report })
}

/// In-memory JSONL protocol session.
#[derive(Clone, Debug, Default)]
pub struct Session {
    pub state: SessionState,
}

fn err_response(op: Option<&str>, code: &str) -> Value {
    json!({"ok": false, "op": op, "error": code})
}

fn req_str<'a>(req: &'a Value, key: &str) -> Result<&'a str, &'static str> {
    req.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("invalid_request")
}

fn req_u64(req: &Value, key: &str) -> Result<u64, &'static str> {
    req.get(key)
        .and_then(Value::as_u64)
        .ok_or("invalid_request")
}

fn redact_with_secrets(secrets: &[String], input: &str) -> (String, bool) {
    let mut out = input.to_string();
    let mut changed = false;
    for secret in secrets {
        if out.contains(secret) {
            out = out.replace(secret, REDACTED);
            changed = true;
        }
    }
    (out, changed)
}

impl Session {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_state(state: SessionState) -> Self {
        Self { state }
    }

    /// Process one protocol request. Returns a response object.
    pub fn handle(&mut self, req: &Value) -> Value {
        let Some(obj) = req.as_object() else {
            return err_response(None, "invalid_request");
        };
        let Some(op) = obj.get("op").and_then(Value::as_str) else {
            return err_response(None, "invalid_request");
        };
        match op {
            "status" => self.op_status(),
            "transcript_append" => self.op_transcript_append(req),
            "transcript_list" => self.op_transcript_list(),
            "set_pending_config" => self.op_set_pending(req, false),
            "set_pending_credential" => self.op_set_pending(req, true),
            "clear_pending" => self.op_clear_pending(req),
            "grant_permission" => self.op_grant_permission(req),
            "advance_epoch" => self.op_advance_epoch(req),
            "check_permission" => self.op_check_permission(req),
            "prepare" => self.op_prepare(req),
            "authorize" => self.op_authorize(req),
            "send" => self.op_send(req),
            "complete" => self.op_complete(req),
            "abort" => self.op_abort(req),
            "cancel" => self.op_cancel(req),
            "reconcile" => self.op_reconcile(req),
            "retry" => self.op_retry(req),
            "checkpoint" => self.op_checkpoint(req),
            "restore" => self.op_restore(req),
            _ => err_response(Some(op), "unknown_op"),
        }
    }

    /// Process one JSONL line. Blank lines are ignored.
    pub fn handle_line(&mut self, line: &str) -> Option<Value> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(req) => Some(self.handle(&req)),
            Err(_) => Some(json!({"ok": false, "op": null, "error": "invalid_json"})),
        }
    }

    fn find_op(&self, request_id: &str) -> Option<usize> {
        self.state
            .operations
            .iter()
            .position(|op| op.request_id == request_id)
    }

    fn secrets(&self) -> Vec<String> {
        let mut values: BTreeSet<String> = BTreeSet::new();
        for value in self
            .state
            .pending_config
            .values()
            .chain(self.state.pending_credentials.values())
        {
            if !value.is_empty() {
                values.insert(value.clone());
            }
        }
        let mut ordered: Vec<String> = values.into_iter().collect();
        ordered.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        ordered
    }

    fn redact(&self, input: &str) -> (String, bool) {
        redact_with_secrets(&self.secrets(), input)
    }

    fn op_status(&self) -> Value {
        let mut operations: Vec<&ToolOperation> = self.state.operations.iter().collect();
        operations.sort_by(|a, b| a.request_id.cmp(&b.request_id));
        let ops: Vec<Value> = operations
            .into_iter()
            .map(|op| {
                json!({
                    "request_id": op.request_id,
                    "idempotency_id": op.idempotency_id,
                    "tool": op.tool,
                    "state": op.state.as_str(),
                    "request_sha256": op.request_sha256,
                    "result_sha256": op.result_sha256,
                    "attempts": op.attempts,
                    "authorized": op.authorized,
                    "reconciliation_required": op.reconciliation_required,
                })
            })
            .collect();
        let permissions: Vec<Value> = self
            .state
            .permissions
            .iter()
            .map(|(key, decision)| {
                json!({
                    "key": key,
                    "decision": decision.decision,
                    "epoch": decision.epoch,
                })
            })
            .collect();
        json!({
            "ok": true,
            "op": "status",
            "generation": self.state.generation,
            "permission_epoch": self.state.permission_epoch,
            "transcript_count": self.state.transcript.len(),
            "operations": ops,
            "permissions": permissions,
            "pending_config_keys": self.state.pending_config.keys().collect::<Vec<_>>(),
            "pending_credential_names": self.state.pending_credentials.keys().collect::<Vec<_>>(),
        })
    }

    fn op_transcript_append(&mut self, req: &Value) -> Value {
        let (Ok(id), Ok(role), Ok(content)) = (
            req_str(req, "id"),
            req_str(req, "role"),
            req.get("content")
                .and_then(Value::as_str)
                .ok_or("invalid_request"),
        ) else {
            return err_response(Some("transcript_append"), "invalid_request");
        };
        if self.state.transcript.iter().any(|record| record.id == id) {
            return err_response(Some("transcript_append"), "duplicate_transcript_id");
        }
        let (redacted, changed) = self.redact(content);
        self.state.transcript.push(TranscriptRecord {
            id: id.to_string(),
            role: role.to_string(),
            content: redacted.clone(),
        });
        json!({
            "ok": true,
            "op": "transcript_append",
            "id": id,
            "content": redacted,
            "redacted": changed,
        })
    }

    fn op_transcript_list(&self) -> Value {
        let records: Vec<Value> = self
            .state
            .transcript
            .iter()
            .map(|record| {
                let (content, _) = self.redact(&record.content);
                json!({"id": record.id, "role": record.role, "content": content})
            })
            .collect();
        json!({"ok": true, "op": "transcript_list", "records": records})
    }

    fn scrub_transcript(&mut self) {
        let secrets = self.secrets();
        for record in &mut self.state.transcript {
            let (content, _) = redact_with_secrets(&secrets, &record.content);
            record.content = content;
        }
    }

    fn op_set_pending(&mut self, req: &Value, credential: bool) -> Value {
        let op = if credential {
            "set_pending_credential"
        } else {
            "set_pending_config"
        };
        let key_field = if credential { "name" } else { "key" };
        let (Ok(key), Ok(value)) = (
            req_str(req, key_field),
            req.get("value")
                .and_then(Value::as_str)
                .ok_or("invalid_request"),
        ) else {
            return err_response(Some(op), "invalid_request");
        };
        if credential {
            self.state
                .pending_credentials
                .insert(key.to_string(), value.to_string());
        } else {
            self.state
                .pending_config
                .insert(key.to_string(), value.to_string());
        }
        self.scrub_transcript();
        if credential {
            json!({"ok": true, "op": op, "name": key, "redacted": true})
        } else {
            json!({"ok": true, "op": op, "key": key, "redacted": true})
        }
    }

    fn op_clear_pending(&mut self, req: &Value) -> Value {
        let (Ok(kind), Ok(key)) = (req_str(req, "kind"), req_str(req, "key")) else {
            return err_response(Some("clear_pending"), "invalid_request");
        };
        let removed = match kind {
            "config" => self.state.pending_config.remove(key).is_some(),
            "credential" => self.state.pending_credentials.remove(key).is_some(),
            _ => return err_response(Some("clear_pending"), "invalid_request"),
        };
        if !removed {
            return err_response(Some("clear_pending"), "not_found");
        }
        json!({"ok": true, "op": "clear_pending", "kind": kind, "key": key})
    }

    fn op_grant_permission(&mut self, req: &Value) -> Value {
        let (Ok(key), Ok(decision), Ok(epoch)) = (
            req_str(req, "key"),
            req_str(req, "decision"),
            req_u64(req, "epoch"),
        ) else {
            return err_response(Some("grant_permission"), "invalid_request");
        };
        if !matches!(decision, "allow" | "deny") {
            return err_response(Some("grant_permission"), "invalid_request");
        }
        if epoch != self.state.permission_epoch {
            return err_response(Some("grant_permission"), "stale_epoch");
        }
        self.state.permissions.insert(
            key.to_string(),
            PermissionDecision {
                decision: decision.to_string(),
                epoch,
            },
        );
        json!({
            "ok": true,
            "op": "grant_permission",
            "key": key,
            "decision": decision,
            "epoch": epoch,
        })
    }

    fn op_advance_epoch(&mut self, req: &Value) -> Value {
        let Ok(epoch) = req_u64(req, "epoch") else {
            return err_response(Some("advance_epoch"), "invalid_request");
        };
        if epoch <= self.state.permission_epoch {
            return err_response(Some("advance_epoch"), "invalid_epoch");
        }
        self.state.permission_epoch = epoch;
        let stale = self
            .state
            .permissions
            .values()
            .filter(|decision| decision.epoch != epoch)
            .count();
        json!({
            "ok": true,
            "op": "advance_epoch",
            "permission_epoch": epoch,
            "stale_permissions": stale,
        })
    }

    fn op_check_permission(&self, req: &Value) -> Value {
        let Ok(key) = req_str(req, "key") else {
            return err_response(Some("check_permission"), "invalid_request");
        };
        let current = self.state.permission_epoch;
        let (allowed, requires_reapproval, decision, decision_epoch) =
            match self.state.permissions.get(key) {
                Some(entry) if entry.epoch == current => (
                    entry.decision == "allow",
                    false,
                    Value::String(entry.decision.clone()),
                    Value::from(entry.epoch),
                ),
                Some(entry) => (false, true, Value::Null, Value::from(entry.epoch)),
                None => (false, true, Value::Null, Value::Null),
            };
        json!({
            "ok": true,
            "op": "check_permission",
            "key": key,
            "allowed": allowed,
            "requires_reapproval": requires_reapproval,
            "decision": decision,
            "decision_epoch": decision_epoch,
        })
    }

    fn op_prepare(&mut self, req: &Value) -> Value {
        let (Ok(request_id), Ok(idempotency_id), Ok(tool)) = (
            req_str(req, "request_id"),
            req_str(req, "idempotency_id"),
            req_str(req, "tool"),
        ) else {
            return err_response(Some("prepare"), "invalid_request");
        };
        let Some(request) = req.get("request").filter(|v| !v.is_null()) else {
            return err_response(Some("prepare"), "invalid_request");
        };
        let request_sha = canonical_value_sha256(request);

        if let Some(index) = self
            .state
            .operations
            .iter()
            .position(|op| op.idempotency_id == idempotency_id)
        {
            let existing = &self.state.operations[index];
            if existing.request_id == request_id
                && existing.request_sha256 == request_sha
                && existing.tool == tool
            {
                if existing.state == OpState::Committed {
                    return json!({
                        "ok": true,
                        "op": "prepare",
                        "deduplicated": true,
                        "request_id": existing.request_id,
                        "idempotency_id": existing.idempotency_id,
                        "state": "committed",
                        "result": existing.result,
                        "result_sha256": existing.result_sha256,
                        "attempts": existing.attempts,
                    });
                }
                return err_response(Some("prepare"), "duplicate_idempotency");
            }
            return err_response(Some("prepare"), "idempotency_conflict");
        }
        if self
            .state
            .operations
            .iter()
            .any(|op| op.request_id == request_id)
        {
            return err_response(Some("prepare"), "duplicate_request");
        }

        self.state.operations.push(ToolOperation {
            request_id: request_id.to_string(),
            idempotency_id: idempotency_id.to_string(),
            tool: tool.to_string(),
            request_sha256: request_sha.clone(),
            state: OpState::Prepared,
            authorized: false,
            reconciliation_required: false,
            result: None,
            result_sha256: None,
            attempts: 0,
        });
        json!({
            "ok": true,
            "op": "prepare",
            "deduplicated": false,
            "request_id": request_id,
            "idempotency_id": idempotency_id,
            "state": "prepared",
            "request_sha256": request_sha,
            "attempts": 0,
        })
    }

    fn op_authorize(&mut self, req: &Value) -> Value {
        let Ok(request_id) = req_str(req, "request_id") else {
            return err_response(Some("authorize"), "invalid_request");
        };
        let Some(index) = self.find_op(request_id) else {
            return err_response(Some("authorize"), "not_found");
        };
        if req.get("explicit") != Some(&Value::Bool(true)) {
            return err_response(Some("authorize"), "explicit_authorization_required");
        }
        let op = &mut self.state.operations[index];
        if op.state != OpState::Prepared {
            return err_response(Some("authorize"), "invalid_state");
        }
        op.authorized = true;
        json!({
            "ok": true,
            "op": "authorize",
            "request_id": request_id,
            "state": "prepared",
            "authorized": true,
        })
    }

    fn op_send(&mut self, req: &Value) -> Value {
        let Ok(request_id) = req_str(req, "request_id") else {
            return err_response(Some("send"), "invalid_request");
        };
        let Some(index) = self.find_op(request_id) else {
            return err_response(Some("send"), "not_found");
        };
        let op = &mut self.state.operations[index];
        if op.state != OpState::Prepared {
            return err_response(Some("send"), "invalid_state");
        }
        if !op.authorized {
            return err_response(Some("send"), "authorization_required");
        }
        op.state = OpState::Sent;
        op.authorized = false;
        op.reconciliation_required = false;
        op.attempts += 1;
        json!({
            "ok": true,
            "op": "send",
            "request_id": request_id,
            "state": "sent",
            "attempts": op.attempts,
        })
    }

    fn op_complete(&mut self, req: &Value) -> Value {
        let Ok(request_id) = req_str(req, "request_id") else {
            return err_response(Some("complete"), "invalid_request");
        };
        let Some(result) = req.get("result").filter(|value| !value.is_null()) else {
            return err_response(Some("complete"), "invalid_request");
        };
        let Some(index) = self.find_op(request_id) else {
            return err_response(Some("complete"), "not_found");
        };
        let op = &mut self.state.operations[index];
        if op.state != OpState::Sent {
            return err_response(Some("complete"), "invalid_state");
        }
        if op.reconciliation_required {
            return err_response(Some("complete"), "reconciliation_required");
        }
        let result_sha = canonical_value_sha256(result);
        op.state = OpState::Committed;
        op.result = Some(result.clone());
        op.result_sha256 = Some(result_sha.clone());
        op.reconciliation_required = false;
        op.authorized = false;
        json!({
            "ok": true,
            "op": "complete",
            "request_id": request_id,
            "state": "committed",
            "result_sha256": result_sha,
            "attempts": op.attempts,
        })
    }

    fn op_abort(&mut self, req: &Value) -> Value {
        let Ok(request_id) = req_str(req, "request_id") else {
            return err_response(Some("abort"), "invalid_request");
        };
        let Some(index) = self.find_op(request_id) else {
            return err_response(Some("abort"), "not_found");
        };
        let op = &mut self.state.operations[index];
        if op.state != OpState::Sent {
            return err_response(Some("abort"), "invalid_state");
        }
        if op.reconciliation_required {
            return err_response(Some("abort"), "reconciliation_required");
        }
        op.state = OpState::Aborted;
        op.reconciliation_required = false;
        op.authorized = false;
        json!({
            "ok": true,
            "op": "abort",
            "request_id": request_id,
            "state": "aborted",
            "attempts": op.attempts,
        })
    }

    fn op_cancel(&mut self, req: &Value) -> Value {
        let Ok(request_id) = req_str(req, "request_id") else {
            return err_response(Some("cancel"), "invalid_request");
        };
        let Some(index) = self.find_op(request_id) else {
            return err_response(Some("cancel"), "not_found");
        };
        let op = &mut self.state.operations[index];
        if op.state != OpState::Prepared {
            return err_response(Some("cancel"), "invalid_state");
        }
        op.state = OpState::Aborted;
        op.authorized = false;
        op.reconciliation_required = false;
        json!({
            "ok": true,
            "op": "cancel",
            "request_id": request_id,
            "state": "aborted",
            "attempts": op.attempts,
        })
    }

    fn op_reconcile(&mut self, req: &Value) -> Value {
        let Ok(request_id) = req_str(req, "request_id") else {
            return err_response(Some("reconcile"), "invalid_request");
        };
        let Some(probe) = req.get("probe").and_then(Value::as_object) else {
            return err_response(Some("reconcile"), "invalid_request");
        };
        let Some(index) = self.find_op(request_id) else {
            return err_response(Some("reconcile"), "not_found");
        };
        let op = &mut self.state.operations[index];
        if op.state != OpState::Sent {
            return err_response(Some("reconcile"), "invalid_state");
        }
        if !op.reconciliation_required {
            return err_response(Some("reconcile"), "reconciliation_not_required");
        }
        let Some(status) = probe.get("status").and_then(Value::as_str) else {
            return err_response(Some("reconcile"), "invalid_probe");
        };
        match status {
            "absent" => {
                op.state = OpState::Aborted;
                op.reconciliation_required = false;
                op.authorized = false;
                json!({
                    "ok": true,
                    "op": "reconcile",
                    "request_id": request_id,
                    "adopted": false,
                    "state": "aborted",
                    "result_sha256": Value::Null,
                    "attempts": op.attempts,
                })
            }
            "committed" => {
                let Some(probe_sha) = probe.get("request_sha256").and_then(Value::as_str) else {
                    return err_response(Some("reconcile"), "invalid_probe");
                };
                if probe_sha != op.request_sha256 {
                    return err_response(Some("reconcile"), "probe_hash_mismatch");
                }
                let Some(result) = probe.get("result").filter(|value| !value.is_null()) else {
                    return err_response(Some("reconcile"), "invalid_probe");
                };
                let result_sha = canonical_value_sha256(result);
                op.state = OpState::Committed;
                op.result = Some(result.clone());
                op.result_sha256 = Some(result_sha.clone());
                op.reconciliation_required = false;
                op.authorized = false;
                json!({
                    "ok": true,
                    "op": "reconcile",
                    "request_id": request_id,
                    "adopted": true,
                    "state": "committed",
                    "result_sha256": result_sha,
                    "attempts": op.attempts,
                })
            }
            _ => err_response(Some("reconcile"), "invalid_probe"),
        }
    }

    fn op_retry(&mut self, req: &Value) -> Value {
        let Ok(request_id) = req_str(req, "request_id") else {
            return err_response(Some("retry"), "invalid_request");
        };
        let Some(index) = self.find_op(request_id) else {
            return err_response(Some("retry"), "not_found");
        };
        let op = &mut self.state.operations[index];
        match op.state {
            OpState::Committed => {
                let Some(sha) = req.get("request_sha256").and_then(Value::as_str) else {
                    return err_response(Some("retry"), "invalid_request");
                };
                if sha != op.request_sha256 {
                    return err_response(Some("retry"), "idempotency_conflict");
                }
                json!({
                    "ok": true,
                    "op": "retry",
                    "deduplicated": true,
                    "request_id": request_id,
                    "state": "committed",
                    "result": op.result,
                    "result_sha256": op.result_sha256,
                    "attempts": op.attempts,
                })
            }
            OpState::Aborted => {
                if op.reconciliation_required {
                    return err_response(Some("retry"), "reconciliation_required");
                }
                op.state = OpState::Prepared;
                op.authorized = false;
                op.reconciliation_required = false;
                json!({
                    "ok": true,
                    "op": "retry",
                    "deduplicated": false,
                    "request_id": request_id,
                    "state": "prepared",
                    "attempts": op.attempts,
                })
            }
            OpState::Sent => err_response(Some("retry"), "reconciliation_required"),
            OpState::Prepared => err_response(Some("retry"), "invalid_state"),
        }
    }

    fn op_checkpoint(&mut self, req: &Value) -> Value {
        let Ok(path) = req_str(req, "path") else {
            return err_response(Some("checkpoint"), "invalid_request");
        };
        let mut next = self.state.clone();
        next.generation = next.generation.saturating_add(1);
        let (bytes, sha) = encode_snapshot(&next);
        match atomic_write(Path::new(path), &bytes) {
            Ok(()) => {
                let generation = next.generation;
                self.state = next;
                json!({
                    "ok": true,
                    "op": "checkpoint",
                    "path": path,
                    "generation": generation,
                    "sha256": sha,
                    "version": SNAPSHOT_VERSION,
                    "bytes": bytes.len(),
                })
            }
            Err(_) => err_response(Some("checkpoint"), "io_error"),
        }
    }

    fn op_restore(&mut self, req: &Value) -> Value {
        let Ok(path) = req_str(req, "path") else {
            return err_response(Some("restore"), "invalid_request");
        };
        let epoch = match req.get("epoch") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_u64() {
                Some(epoch) => Some(epoch),
                None => return err_response(Some("restore"), "invalid_request"),
            },
        };
        let snapshot = match read_snapshot(Path::new(path)) {
            Ok(snapshot) => snapshot,
            Err(code) => {
                return json!({"ok": false, "op": "restore", "accepted": false, "error": code});
            }
        };
        match restore_transform(snapshot, epoch) {
            Ok(outcome) => {
                self.state = outcome.state;
                outcome.report
            }
            Err(code) => json!({"ok": false, "op": "restore", "accepted": false, "error": code}),
        }
    }
}

/// Convenience helper used by CLI subcommands to write plain state JSON.
pub fn write_plain_state(path: &Path, state: &SessionState) -> io::Result<()> {
    atomic_write(path, &state_canonical_bytes(state))
}

/// Convenience helper for `checkpoint --state FILE`.
pub fn read_plain_state(path: &Path) -> Result<SessionState, &'static str> {
    let bytes = fs::read(path).map_err(|_| "state_unreadable")?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| "corrupt_state")?;
    validate_state_value(&value)?;
    let state: SessionState = serde_json::from_value(value).map_err(|_| "corrupt_state")?;
    if validate_state(&state).is_err() {
        return Err("corrupt_state");
    }
    Ok(state)
}

pub fn parse_epoch_arg(value: &str) -> Result<u64, &'static str> {
    value.parse::<u64>().map_err(|_| "invalid_epoch")
}

pub fn snapshot_path_display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub fn pathbuf(path: &str) -> PathBuf {
    PathBuf::from(path)
}
