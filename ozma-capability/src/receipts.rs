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
            Err(Fault::Uncertain)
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
    digest: [u8; 32],
    state: State,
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

    pub fn begin(&mut self, scope: &ReceiptScope, request_id: &str, digest: [u8; 32], now_ms: u64) -> Begin {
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
                        digest,
                        state: State::Pending(tx),
                    },
                );
                Begin::Run
            }
            Some(row) if row.digest != digest => Begin::Replay(Err(Fault::Conflict)),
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

    pub fn commit(&mut self, scope: &ReceiptScope, request_id: &str, digest: [u8; 32], result: WireResult, now_ms: u64) {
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
                digest,
                state: State::Done {
                    result,
                    expires_ms: now_ms + self.ttl_ms,
                },
            },
        );
    }

    pub fn cancel(&mut self, scope: &ReceiptScope, request_id: &str, digest: [u8; 32], effect_started: bool, now_ms: u64) {
        if effect_started {
            self.commit(scope, request_id, digest, Err(Fault::Uncertain), now_ms);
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
            tx.send_replace(Some(Err(Fault::Uncertain)));
        }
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
        assert!(matches!(r.begin(&scope, "a", [1; 32], 0), Begin::Run));
        r.commit(&scope, "a", [1; 32], Ok(Value::Null), 0);
        // The sweep at 0 set the next one to 1000; these do not sweep.
        assert!(matches!(r.begin(&scope, "a", [1; 32], 99), Begin::Replay(Ok(Value::Null))));
        assert!(matches!(r.begin(&scope, "a", [2; 32], 99), Begin::Replay(Err(Fault::Conflict))));
        assert!(matches!(r.begin(&scope, "a", [2; 32], 100), Begin::Run));
    }
}
