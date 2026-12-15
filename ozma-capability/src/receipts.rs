// SPDX-License-Identifier: AGPL-3.0-only
//! Receiver-side receipts: one execution per request ID and scope within the
//! TTL (A4.1 "Deadlines and retries").
//!
//! * `begin` starts an execution, finds a running one (`Wait`), or replays a
//!   committed result. A changed digest replays `conflict`.
//! * `commit` records a result whenever the work finishes, even after the
//!   sender's deadline (timeout after commit), for `ttl_ms` from completion.
//! * `cancel` drops the receipt only if no effect started, else records
//!   `uncertain`.
//! * A streamed response cannot be replayed: its retry gets `uncertain`.

use std::collections::HashMap;

use serde_json::Value;
use tokio::sync::watch;

use crate::canonical::{Digest, DigestVersion};
use crate::fault::Fault;
use crate::wire::{Operation, WireResult};

/// Which receipts a request shares.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ReceiptScope {
    /// Lifecycle receipts: one connection (one generation).
    Connection(u64),
    /// `rpc`, `event` and `http` receipts: one capability instance, across
    /// its connections.
    Instance(String),
}

/// Lifecycle receipts belong to the connection; everything else to the
/// capability instance.
pub fn receipt_scope(operation: Operation, instance: &str, connection: u64) -> ReceiptScope {
    if operation == Operation::Lifecycle {
        ReceiptScope::Connection(connection)
    } else {
        ReceiptScope::Instance(instance.to_string())
    }
}

/// The result a retry learns from a committed result.
pub fn replayable(result: &WireResult) -> WireResult {
    match result {
        Ok(Value::Object(m)) if m.get("streamed") == Some(&Value::Bool(true)) => {
            Err(Fault::Uncertain.into())
        }
        other => other.clone(),
    }
}

#[derive(Debug)]
enum State {
    Pending(watch::Sender<Option<WireResult>>),
    Done { result: WireResult, expires_ms: u64 },
}

#[derive(Debug)]
struct Row {
    /// The digest version the row was recorded under, and its digest.
    version: DigestVersion,
    digest: [u8; 32],
    state: State,
}

impl Row {
    fn matches(&self, d: &Digest) -> bool {
        self.digest == d.get(self.version)
    }
}

/// What `begin` decided.
#[derive(Debug)]
pub enum Begin {
    /// Run the request; then `commit` or `cancel`.
    Run,
    /// The first execution is still running; wait for its result.
    Wait(watch::Receiver<Option<WireResult>>),
    /// Answer with this result without running.
    Replay(WireResult),
}

/// Wait for a running execution's result until `deadline`.
pub async fn wait_result(
    mut rx: watch::Receiver<Option<WireResult>>,
    deadline: tokio::time::Instant,
) -> Option<WireResult> {
    let waited = tokio::time::timeout_at(deadline, async {
        match rx.wait_for(Option::is_some).await {
            Ok(r) => r.clone(),
            Err(_) => None,
        }
    })
    .await;
    waited.ok().flatten()
}

impl Begin {
    /// `("run" | "wait" | "replay", result)` as the vectors spell it.
    pub fn label(&self) -> (&'static str, Option<&WireResult>) {
        match self {
            Begin::Run => ("run", None),
            Begin::Wait(_) => ("wait", None),
            Begin::Replay(r) => ("replay", Some(r)),
        }
    }
}

/// Receipts keyed by `(scope, request_id)`. Times are milliseconds on the
/// caller's clock.
#[derive(Debug)]
pub struct Receipts {
    ttl_ms: u64,
    rows: HashMap<(ReceiptScope, String), Row>,
    /// When `begin` next sweeps expired rows.
    next_sweep_ms: u64,
}

/// How often `begin` sweeps expired rows. Rows live for the TTL (ten
/// minutes by default), so sweeping on every request would make each one
/// cost a pass over every receipt of that period.
const SWEEP_INTERVAL_MS: u64 = 1_000;

impl Receipts {
    pub fn new(ttl_ms: u64) -> Self {
        Self {
            ttl_ms,
            rows: HashMap::new(),
            next_sweep_ms: 0,
        }
    }

    pub fn ttl_ms(&self) -> u64 {
        self.ttl_ms
    }

    fn expire(&mut self, now_ms: u64) {
        if now_ms < self.next_sweep_ms {
            return;
        }
        self.next_sweep_ms = now_ms.saturating_add(SWEEP_INTERVAL_MS);
        self.rows.retain(|_, row| match &row.state {
            State::Done { expires_ms, .. } => now_ms < *expires_ms,
            State::Pending(_) => true,
        });
    }

    pub fn begin(&mut self, scope: &ReceiptScope, request_id: &str, digest: Digest, now_ms: u64) -> Begin {
        self.expire(now_ms);
        let key = (scope.clone(), request_id.to_string());
        // The sweep is periodic; the row this request names expires exactly.
        if matches!(self.rows.get(&key), Some(Row { state: State::Done { expires_ms, .. }, .. }) if now_ms >= *expires_ms) {
            self.rows.remove(&key);
        }
        match self.rows.get(&key) {
            None => {
                let (tx, _) = watch::channel(None);
                self.rows.insert(
                    key,
                    Row {
                        version: DigestVersion::V2,
                        digest: digest.v2,
                        state: State::Pending(tx),
                    },
                );
                Begin::Run
            }
            Some(row) if !row.matches(&digest) => Begin::Replay(Err(Fault::Conflict.into())),
            // A v1 row matched, but v1 rounded a number of this request: a
            // retry cannot be told from a collision.
            Some(Row {
                version: DigestVersion::V1,
                state: State::Done { .. },
                ..
            }) if !digest.v1_exact => Begin::Replay(Err(Fault::Uncertain.into())),
            Some(Row {
                state: State::Pending(tx),
                ..
            }) => Begin::Wait(tx.subscribe()),
            Some(Row {
                state: State::Done { result, .. },
                ..
            }) => Begin::Replay(replayable(result)),
        }
    }

    /// A committed receipt read back from persistent state, recorded under
    /// `version` (`digest` is that version's bytes).
    pub fn restore(
        &mut self,
        scope: &ReceiptScope,
        request_id: &str,
        version: DigestVersion,
        digest: [u8; 32],
        result: WireResult,
        expires_ms: u64,
    ) {
        self.rows.insert(
            (scope.clone(), request_id.to_string()),
            Row {
                version,
                digest,
                state: State::Done { result, expires_ms },
            },
        );
    }

    pub fn commit(&mut self, scope: &ReceiptScope, request_id: &str, digest: Digest, result: WireResult, now_ms: u64) {
        let key = (scope.clone(), request_id.to_string());
        if let Some(Row {
            state: State::Pending(tx),
            ..
        }) = self.rows.get(&key)
        {
            tx.send_replace(Some(replayable(&result)));
        }
        self.rows.insert(
            key,
            Row {
                version: DigestVersion::V2,
                digest: digest.v2,
                state: State::Done {
                    result,
                    expires_ms: now_ms + self.ttl_ms,
                },
            },
        );
    }

    pub fn cancel(&mut self, scope: &ReceiptScope, request_id: &str, digest: Digest, effect_started: bool, now_ms: u64) {
        if effect_started {
            self.commit(scope, request_id, digest, Err(Fault::Uncertain.into()), now_ms);
            return;
        }
        let key = (scope.clone(), request_id.to_string());
        if let Some(Row {
            state: State::Pending(tx),
            ..
        }) = self.rows.remove(&key)
        {
            // Waiters learn nothing ran; they resolve as uncertain at their
            // own deadline or retry.
            tx.send_replace(Some(Err(Fault::Uncertain.into())));
        }
    }

    /// A handler returned with `result`: recorded if its execution is still
    /// pending (`true`), else discarded (`false`). A handler that returns
    /// after its work was cancelled (late-work cap, fence) neither replaces
    /// the `uncertain` receipt nor creates one where the cancellation
    /// dropped it (revision 4 item 3).
    pub fn finish(&mut self, scope: &ReceiptScope, request_id: &str, digest: Digest, result: WireResult, now_ms: u64) -> bool {
        let key = (scope.clone(), request_id.to_string());
        let pending = matches!(self.rows.get(&key), Some(r @ Row { state: State::Pending(_), .. }) if r.matches(&digest));
        if pending {
            self.commit(scope, request_id, digest, result, now_ms);
        }
        pending
    }

    /// Drop every receipt of a scope (a connection's lifecycle receipts when
    /// it ends).
    pub fn drop_scope(&mut self, scope: &ReceiptScope) {
        self.rows.retain(|(s, _), _| s != scope);
    }
}

/// `rpc`, `event`, `lifecycle` and write- or admin-class `http` keep a
/// receipt (an `auth: none` route has the class of its methods); read-class
/// `http` and WebSocket upgrades do not.
pub fn needs_receipt(
    operation: Operation,
    route: Option<&crate::manifest::Route>,
) -> bool {
    match operation {
        Operation::Http => match route {
            Some(r) => {
                r.kind != crate::manifest::RouteKind::Websocket
                    && r.class() != crate::scopes::Scope::Read
            }
            None => true,
        },
        Operation::Rpc | Operation::Event | Operation::Lifecycle => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expiry is exact for the named row even between periodic sweeps.
    #[test]
    fn expiry_is_exact_between_sweeps() {
        let scope = ReceiptScope::Instance("c".into());
        let mut r = Receipts::new(100);
        let d = |b: u8| Digest { v2: [b; 32], v1: [b; 32], v1_exact: true };
        assert!(matches!(r.begin(&scope, "a", d(1), 0), Begin::Run));
        r.commit(&scope, "a", d(1), Ok(Value::Null), 0);
        // The sweep at 0 set the next one to 1000; these do not sweep.
        assert!(matches!(r.begin(&scope, "a", d(1), 99), Begin::Replay(Ok(Value::Null))));
        assert!(matches!(r.begin(&scope, "a", d(2), 99), Begin::Replay(Err(crate::wire::WireFault { fault: Fault::Conflict, code: None }))));
        assert!(matches!(r.begin(&scope, "a", d(2), 100), Begin::Run));
    }

    /// A v1-persisted receipt is compared under v1; a retry whose numbers
    /// v1 rounded learns uncertain instead of a replay.
    #[test]
    fn v1_rows_compare_under_v1() {
        let scope = ReceiptScope::Instance("c".into());
        let mut r = Receipts::new(1000);
        let a: Value = serde_json::from_str(r#"{"args":{"q":9007199254740993}}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"args":{"q":9007199254740992}}"#).unwrap();
        let (da, db) = (crate::canonical::request_digest("rpc", &a), crate::canonical::request_digest("rpc", &b));
        r.restore(&scope, "x", DigestVersion::V1, db.v1, Ok(Value::Null), 500);
        // v1 wrote both requests as the same double: a retry of either
        // cannot be told from a collision.
        assert!(matches!(r.begin(&scope, "x", da, 0), Begin::Replay(Err(crate::wire::WireFault { fault: Fault::Uncertain, code: None }))));
        assert!(matches!(r.begin(&scope, "x", db, 0), Begin::Replay(Err(crate::wire::WireFault { fault: Fault::Uncertain, code: None }))));
        // A v1 row whose request v1 wrote exactly replays.
        let c: Value = serde_json::from_str(r#"{"args":{"q":5}}"#).unwrap();
        let dc = crate::canonical::request_digest("rpc", &c);
        r.restore(&scope, "y", DigestVersion::V1, dc.v1, Ok(Value::Null), 500);
        assert!(matches!(r.begin(&scope, "y", dc, 0), Begin::Replay(Ok(Value::Null))));
    }
}
