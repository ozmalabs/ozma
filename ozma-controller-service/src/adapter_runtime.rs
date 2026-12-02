//! Bounded process loop for grant-bound controller service sessions.

use std::{collections::HashSet, fmt, sync::Arc, time::Duration};

use async_trait::async_trait;
use ring::signature::Ed25519KeyPair;
use tokio::{
    sync::{mpsc::UnboundedSender, watch},
    task::JoinSet,
    time::{interval, MissedTickBehavior},
};
use uuid::Uuid;

use crate::{
    adapter_handshake::{
        answer_pending_session, AdapterHandshakeError, AdapterWebRtcOptions, AdmittedServiceChannel,
    },
    connect_adapter::{ConnectAdapterClient, ConnectAdapterError},
};

const MAX_ACTIVE_SESSIONS: usize = 16;
const PENDING_PAGE_SIZE: usize = 16;
const POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterRuntimeEvent {
    SessionAdmitted(Uuid),
    SessionEnded(Uuid),
    SessionRejected(Uuid),
}

#[derive(Debug)]
pub enum AdapterRuntimeError {
    Connect(ConnectAdapterError),
    WorkerFailed,
}

impl fmt::Display for AdapterRuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connect(_) => "Connect adapter polling failed",
            Self::WorkerFailed => "controller service worker failed",
        })
    }
}

impl std::error::Error for AdapterRuntimeError {}

impl From<ConnectAdapterError> for AdapterRuntimeError {
    fn from(error: ConnectAdapterError) -> Self {
        Self::Connect(error)
    }
}

/// Handles already-admitted encrypted service channels. Implementations must
/// perform controller-user authentication and the fixed RPC operations only.
#[async_trait]
pub trait AdapterChannelHandler: Send + Sync + 'static {
    async fn serve(
        &self,
        channel: &mut AdmittedServiceChannel,
    ) -> Result<(), AdapterHandshakeError>;
}

/// Poll for grants and serve up to sixteen admitted sessions concurrently.
/// `shutdown` is a watch value set to true by the process owner. The mTLS
/// identity and app-signing key are injected and remain separate.
pub async fn run_adapter(
    connect: Arc<ConnectAdapterClient>,
    app_signing_key: Arc<Ed25519KeyPair>,
    webrtc_options: AdapterWebRtcOptions,
    handler: Arc<dyn AdapterChannelHandler>,
    mut shutdown: watch::Receiver<bool>,
    events: Option<UnboundedSender<AdapterRuntimeEvent>>,
) -> Result<(), AdapterRuntimeError> {
    let mut active = HashSet::new();
    let mut workers: JoinSet<(Uuid, Result<(), AdapterHandshakeError>)> = JoinSet::new();
    let mut poller = interval(POLL_INTERVAL);
    poller.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            joined = workers.join_next(), if !workers.is_empty() => {
                let joined = joined.ok_or(AdapterRuntimeError::WorkerFailed)?;
                let (session_id, outcome) = joined.map_err(|_| AdapterRuntimeError::WorkerFailed)?;
                active.remove(&session_id);
                if let Some(events) = &events {
                    let event = if outcome.is_ok() {
                        AdapterRuntimeEvent::SessionEnded(session_id)
                    } else {
                        AdapterRuntimeEvent::SessionRejected(session_id)
                    };
                    let _ = events.send(event);
                }
            }
            _ = poller.tick() => {
                let pending = connect.pending_sessions(PENDING_PAGE_SIZE).await?;
                for session in pending {
                    if active.len() >= MAX_ACTIVE_SESSIONS {
                        break;
                    }
                    if !active.insert(session.session_id) {
                        continue;
                    }
                    let connect = connect.clone();
                    let app_signing_key = app_signing_key.clone();
                    let handler = handler.clone();
                    let options = webrtc_options.clone();
                    let mut worker_shutdown = shutdown.clone();
                    let events = events.clone();
                    workers.spawn(async move {
                        let session_id = session.session_id;
                        let outcome: Result<(), AdapterHandshakeError> = match answer_pending_session(
                            &connect,
                            &session,
                            &app_signing_key,
                            options,
                        ).await {
                            Ok(mut channel) => {
                                if let Some(events) = &events {
                                    let _ = events.send(AdapterRuntimeEvent::SessionAdmitted(session_id));
                                }
                                let lease_guard = channel.lease_guard();
                                tokio::select! {
                                    result = handler.serve(&mut channel) => {
                                        channel.close().await;
                                        result
                                    }
                                    result = lease_guard.clone().maintain_lease(connect.clone()) => result,
                                    _ = worker_shutdown.changed() => {
                                        lease_guard.close().await;
                                        channel.close().await;
                                        Ok(())
                                    }
                                }
                            }
                            Err(error) => Err(error),
                        };
                        (session_id, outcome)
                    });
                }
            }
        }
    }

    workers.abort_all();
    while workers.join_next().await.is_some() {}
    Ok(())
}
