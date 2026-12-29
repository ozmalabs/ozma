// SPDX-License-Identifier: AGPL-3.0-only
//! One publication per grant. See ov_advertise/README.md for the wire contract
//! and a multi-process test. The collector alone owns the distribution registry.
use anyhow::{bail, ensure, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use clap::Parser;
use ozma_auth::{TokenClaims, TokenIssuer, TokenPolicy, TokenVerifier, DEFAULT_TOKEN_ISSUER};
use ozma_protocol::{NodeId, Permission, PermissionSet};
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicServer, QuicTransport, SessionTransport, TransportEvent,
};
use ozma_video::distribution::{Failures, Link, Report, Request};
use ozma_video::reservations::{Demand, Reservations};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    net::SocketAddr,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::timeout;

const MAX_AGE: u64 = 30_000;
const DEADLINE: Duration = Duration::from_secs(10);

#[derive(Parser)]
enum Command {
    /// Listen until interrupted; export a new DER pin and print the bound address.
    Listen {
        bind: SocketAddr,
        pin: PathBuf,
        key: PathBuf,
        config: PathBuf,
    },
    /// Trusted issuer only. Redirect stdout to a private token file.
    Issue {
        pin: PathBuf,
        key: PathBuf,
        node: String,
        grant: u64,
        site: u64,
    },
    /// Submit one JSON snapshot or withdrawal with a fresh token.
    Send {
        peer: SocketAddr,
        pin: PathBuf,
        token: PathBuf,
        snapshot: PathBuf,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    node: NodeId,
    grant: u64,
    source: u64,
    bps: u64,
    sites: BTreeMap<u64, Roles>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Roles {
    relay: bool,
    view: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    token: String,
    snapshot: Snapshot,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    grant: u64,
    site: u64,
    revision: u64,
    observed_ms: u64,
    expires_ms: u64,
    // Explicit withdrawal; an absent capacity field must never remove state.
    action: Action,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Update(Capacity),
    Withdraw,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Capacity {
    ingress_bps: u64,
    egress_bps: u64,
    publish: bool,
    relay: bool,
    view: bool,
    opaque_forward: bool,
    links: Vec<Edge>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Edge {
    to: u64,
    free_bps: u64,
    cost: u64,
    encrypted: bool,
}

fn now_ms() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

// Bind credentials to this collector incarnation as well as its node ID.
fn policy(pin: &[u8]) -> TokenPolicy {
    TokenPolicy::new(
        DEFAULT_TOKEN_ISSUER,
        URL_SAFE_NO_PAD.encode(Sha256::digest(pin)),
        "ov.advertise.v1",
    )
}

fn key(path: PathBuf) -> Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    ensure!(bytes.len() >= 32, "expected at least 32 random bytes");
    Ok(bytes)
}

struct Collector {
    config: Config,
    verifier: TokenVerifier,
    registry: Reservations,
}

impl Collector {
    fn apply(&mut self, envelope: Envelope, now: u64) -> Result<()> {
        let c = &self.config;
        let claims = self
            .verifier
            .verify_for_node(&envelope.token, now / 1000, &c.node)?;
        let s = envelope.snapshot;
        claims.ensure_session_binding(&s.grant.to_string().into(), &s.site.to_string().into())?;
        ensure!(s.grant == c.grant, "wrong grant");
        let Some(role) = c.sites.get(&s.site) else {
            bail!("unknown site")
        };
        ensure!(
            s.observed_ms <= now
                && now < s.expires_ms
                && s.expires_ms - s.observed_ms <= MAX_AGE
                && s.expires_ms <= claims.expires_at.saturating_mul(1000),
            "invalid lifetime"
        );
        self.registry.expire(now);
        let changed = match s.action {
            Action::Withdraw => self.registry.withdraw(s.grant, s.site, s.revision),
            Action::Update(a) => {
                ensure!(!a.publish || s.site == c.source, "wrong publisher");
                ensure!(
                    !a.view || (role.view && claims.permissions.contains(Permission::View)),
                    "view denied"
                );
                ensure!(!a.relay || role.relay, "relay denied");
                ensure!(
                    a.links
                        .iter()
                        .all(|l| l.to != s.site && c.sites.contains_key(&l.to)),
                    "invalid destination"
                );
                self.registry.update(Report {
                    site: s.site,
                    grant: s.grant,
                    revision: s.revision,
                    observed_ms: s.observed_ms,
                    expires_ms: s.expires_ms,
                    ingress_bps: a.ingress_bps,
                    egress_bps: a.egress_bps,
                    publish: a.publish,
                    relay: a.relay,
                    view: a.view,
                    opaque_forward: a.opaque_forward,
                    links: a
                        .links
                        .into_iter()
                        .map(|l| Link {
                            to: l.to,
                            free_bps: l.free_bps,
                            cost: l.cost,
                            encrypted: l.encrypted,
                        })
                        .collect(),
                })
            }
        };
        ensure!(changed, "stale revision");
        let viewers: Vec<_> = c
            .sites
            .iter()
            .filter_map(|(&id, r)| r.view.then_some(id))
            .collect();
        let request = Request {
            source: c.source,
            grant: c.grant,
            now_ms: now,
            max_age_ms: MAX_AGE,
            bps: c.bps,
            end_to_end: true,
        };
        let down = Failures::default();
        // The fixture has one fixed cohort and one stream per grant. A topology
        // update can replace a valid route only after whole-tree admission.
        if self.registry.tree(c.grant).is_some() {
            let _ = self.registry.failover(c.grant, now, &down);
        } else if !viewers.is_empty() {
            let _ = self.registry.reserve(
                Demand::new(c.grant, request, &viewers, now.saturating_add(MAX_AGE)),
                &down,
            );
        }
        let empty = ozma_video::distribution::Tree::default();
        let tree = self.registry.tree(c.grant).unwrap_or(&empty);
        let reserved_edges = self.registry.usage().links_bps.len();
        println!(
            "{}",
            serde_json::json!({"grant":s.grant,"site":s.site,"revision":s.revision,"parent":tree.parent,"delivered":tree.delivered,"reserved_edges":reserved_edges})
        );
        Ok(())
    }
}

async fn frame(t: &mut QuicTransport) -> Result<bytes::Bytes> {
    loop {
        match t.recv().await {
            TransportEvent::Payload {
                channel: ChannelId::CONTROL,
                payload,
            } if payload.len() <= 65536 => return Ok(payload),
            TransportEvent::Payload { .. }
            | TransportEvent::Closed { .. }
            | TransportEvent::Error { .. } => bail!("invalid or closed control stream"),
            _ => (),
        }
    }
}

async fn handle(mut t: QuicTransport, collector: &mut Collector) -> Result<()> {
    let data = frame(&mut t).await?;
    let accepted = serde_json::from_slice(&data)
        .ok()
        .is_some_and(|e| now_ms().and_then(|now| collector.apply(e, now)).is_ok());
    t.sender()
        .send(ChannelId::CONTROL, vec![accepted as u8].into())
        .await?;
    // Dropping the transport immediately can discard queued replies. Drain
    // independently: a short-lived sender can exit before flushing QUIC close.
    tokio::spawn(async move {
        let _ = timeout(DEADLINE, frame(&mut t)).await;
    });
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    match Command::parse() {
        Command::Listen {
            bind,
            pin,
            key: path,
            config,
        } => {
            let config: Config = serde_json::from_slice(&fs::read(config)?)?;
            ensure!(
                config.bps > 0 && config.sites.contains_key(&config.source),
                "invalid publication"
            );
            let server = QuicServer::bind(bind)?;
            let verifier = TokenVerifier::new(key(path)?)
                .with_policy(policy(server.certificate_der()))
                .with_clock_skew(0)
                .with_replay_cache(120, 4096);
            let mut collector = Collector {
                config,
                verifier,
                registry: Reservations::default(),
            };
            fs::write(pin, server.certificate_der())?;
            println!("{}", server.local_addr()?);
            loop {
                if let Ok(t) = server.accept().await {
                    let _ = timeout(DEADLINE, handle(t, &mut collector)).await;
                }
            }
        }
        Command::Issue {
            pin,
            key: path,
            node,
            grant,
            site,
        } => {
            let now = now_ms()? / 1000;
            let issuer = TokenIssuer::new(key(path)?).with_policy(policy(&fs::read(pin)?));
            let claims = TokenClaims::new(
                grant.to_string(),
                site.to_string(),
                PermissionSet::view_only(),
                now,
                now + 60,
            )
            .with_node_id(node);
            println!("{}", issuer.issue(&claims)?);
        }
        Command::Send {
            peer,
            pin,
            token,
            snapshot,
        } => {
            let envelope = Envelope {
                token: fs::read_to_string(token)?.trim().into(),
                snapshot: serde_json::from_slice(&fs::read(snapshot)?)?,
            };
            let data = serde_json::to_vec(&envelope)?;
            ensure!(data.len() <= 65536, "oversized advertisement");
            timeout(DEADLINE, async {
                let mut t = QuicClient::connect(
                    peer,
                    "localhost",
                    fs::read(pin)?,
                    ChannelMap::default_session(),
                )
                .await?;
                t.sender().send(ChannelId::CONTROL, data.into()).await?;
                ensure!(
                    frame(&mut t).await?.as_ref() == [1],
                    "advertisement rejected"
                );
                Ok::<_, anyhow::Error>(())
            })
            .await??;
        }
    }
    Ok(())
}
