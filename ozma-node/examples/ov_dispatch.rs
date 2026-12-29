// SPDX-License-Identifier: AGPL-3.0-only
//! Single-owner, synthetic loopback qualification. Session policy and site
//! reports are fixture inputs. No peer can choose its own scope or lease.
#[path = "ov_dispatch/wire.rs"]
mod wire;

use anyhow::{ensure, Context, Result};
use ozma_encode::{annex_b_nal_types, H264SoftwareEncoder};
use ozma_media::{video_plan::Format, Encoder, Frame, FrameFormat};
use ozma_protocol::{Codec, MediaFormat};
use ozma_video::{
    distribution::{Failures, Link, Report, Request},
    operations::{Graph, Lease},
    publications::{Error, Grant, Limits, Poll, Publication, Receipt, Rendition, Unit},
    reservations::{Demand, Reservations, Resources},
};
use serde_json::json;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use wire::Peer;

const VIEWERS: [u64; 2] = [2, 3];
const DEADLINE: u64 = 30_000;
const COST: Resources = Resources {
    compute: 1,
    storage_bytes: 1 << 20,
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    source: u64,
    epoch: u64,
    grant: u64,
    rendition: Rendition,
}

const STREAM: Scope = Scope {
    source: 1,
    epoch: 4,
    grant: 7,
    rendition: Rendition {
        id: 0,
        codec: Format::Avc,
        config: 8,
    },
};

fn demand(id: u64, viewers: &[u64], now_ms: u64) -> Demand {
    let request = Request {
        source: STREAM.source,
        grant: STREAM.grant,
        now_ms,
        max_age_ms: DEADLINE * 2,
        bps: 1_000_000,
        end_to_end: true,
    };
    let mut d = Demand::new(id, request, viewers, DEADLINE);
    d.source = COST;
    d
}

fn admit() -> Result<Reservations> {
    let mut routes = Reservations::default();
    routes.set_capacity(STREAM.source, COST);
    for site in [STREAM.source, VIEWERS[0], VIEWERS[1]] {
        let publish = site == STREAM.source;
        ensure!(routes.update(Report {
            site,
            grant: STREAM.grant,
            revision: 1,
            observed_ms: 0,
            expires_ms: DEADLINE * 2,
            ingress_bps: 2_000_000,
            egress_bps: 4_000_000,
            publish,
            relay: false,
            view: !publish,
            opaque_forward: false,
            links: if publish {
                VIEWERS
                    .map(|to| Link {
                        to,
                        cost: 1,
                        free_bps: 2_000_000,
                        encrypted: true,
                    })
                    .to_vec()
            } else {
                vec![]
            },
        }));
    }
    let up = Failures::default();
    let shared = demand(1, &VIEWERS, 0);
    // Enough bandwidth for two encoders, only one compute/storage slot.
    ensure!(
        routes.reserve_batch(&[shared.clone(), demand(2, &VIEWERS, 0)], &up)
            == Err(ozma_video::reservations::Error::Unavailable(2))
    );
    ensure!(routes.usage() == Default::default() && routes.tree(1).is_none());
    ensure!(routes.reserve_batch(&[shared], &up).is_ok());
    let usage = routes.usage();
    ensure!(usage.resources[&STREAM.source] == COST && usage.links_bps.len() == 2);
    Ok(routes)
}

struct Delivery {
    viewer: u64,
    lease: Option<Arc<Lease>>,
    peer: Peer,
}

struct Pending {
    route: u64,
    delivery: u64,
    unit: Unit,
    receipt: Receipt,
}

struct Source {
    start: Instant,
    route: u64,
    routes: Reservations,
    publication: Publication,
    avc: Arc<Lease>,
    encoder: H264SoftwareEncoder,
    encoded: u64,
    bytes: usize,
    refreshes: Vec<u64>,
}

impl Source {
    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    fn subscribe(&mut self, scope: Scope, d: &mut Delivery) -> Result<bool> {
        if scope != STREAM
            || d.lease.is_some()
            || !self
                .routes
                .permits(self.route, d.viewer, self.now(), &Failures::default())
        {
            return Ok(false);
        }
        let lease = self.avc.delivery().context("delivery")?;
        ensure!(self
            .publication
            .subscribe(Grant {
                viewer: d.viewer,
                rendition: scope.rendition,
                ceiling: Default::default(),
                first: 1
            })
            .is_ok());
        d.lease = Some(lease);
        Ok(true)
    }

    async fn encode(&mut self, refresh: bool) -> Result<()> {
        let seq = self.encoded + 1;
        let mut rgb = vec![40; 160 * 96 * 3];
        let left = seq as usize * 8 * 3;
        for row in rgb.as_chunks_mut::<480>().0.iter_mut().take(32) {
            row[left..left + 96].fill(220);
        }
        if refresh {
            self.encoder.request_keyframe().await?;
        }
        let frame = Frame::with_data(FrameFormat::rgb24(160, 96), seq * 33333, seq, false, rgb)?;
        let packet = self.encoder.encode(frame).await?;
        self.encoded += 1;
        let types = annex_b_nal_types(packet.data());
        ensure!(packet.sequence() == seq && packet.is_keyframe() == (seq == 1 || refresh));
        // The fixture requires a continuous decode chain between complete IDRs.
        let references: Arc<[u64]> = if packet.is_keyframe() {
            ensure!([7, 8, 5].iter().all(|n| types.contains(n)));
            self.refreshes.push(seq);
            Arc::from([])
        } else {
            ensure!(types.contains(&1) && !types.contains(&5));
            Arc::from([seq - 1])
        };
        self.bytes += packet.data().len();
        ensure!(self
            .publication
            .publish(
                STREAM.rendition,
                Unit {
                    sequence: seq,
                    layer: Default::default(),
                    references,
                    payload: Arc::from(packet.data())
                }
            )
            .is_ok());
        Ok(())
    }

    fn prepare(&mut self, d: &Delivery) -> Result<Option<Pending>> {
        let delivery = d.lease.as_ref().context("withdrawn")?.node().id;
        match self.publication.poll(d.viewer) {
            Ok(Poll::Ready {
                unit,
                receipt,
                rendition,
            }) if rendition == STREAM.rendition && unit.sequence == self.encoded => {
                Ok(Some(Pending {
                    route: self.route,
                    delivery,
                    unit,
                    receipt,
                }))
            }
            Ok(Poll::NeedRefresh(r)) if r == STREAM.rendition => Ok(None),
            other => anyhow::bail!("unexpected poll: {other:?}"),
        }
    }

    // The same owner serializes revocation, route changes and fragment sends.
    async fn dispatch(&self, d: &mut Delivery, p: &Pending) -> Result<bool> {
        d.peer
            .send(&p.unit, || {
                p.route == self.route
                    && d.lease.as_ref().is_some_and(|l| l.node().id == p.delivery)
                    && self.publication.current(&p.receipt)
                    && self
                        .routes
                        .permits(p.route, d.viewer, self.now(), &Failures::default())
            })
            .await
    }

    async fn confirm(&mut self, d: &mut Delivery, p: Pending) -> Result<bool> {
        ensure!(
            d.lease.as_ref().context("withdrawn")?.node().id == p.delivery && p.route == self.route
        );
        let usable = d.peer.feedback(p.unit.sequence).await?;
        ensure!(self.publication.finish(&p.receipt, usable).is_ok());
        ensure!(self.publication.finish(&p.receipt, true) == Err(Error::Stale));
        Ok(usable)
    }
}

async fn run() -> Result<()> {
    let graph = Graph::new(0);
    let format = FrameFormat::rgb24(160, 96);
    let mut source = Source {
        start: Instant::now(),
        route: 1,
        routes: admit()?,
        publication: Publication::new(
            Limits {
                viewers: 2,
                units_per_rendition: 16,
                bytes_per_rendition: COST.storage_bytes as usize,
            },
            &[STREAM.rendition],
        )
        .map_err(|e| anyhow::anyhow!("publication: {e:?}"))?,
        avc: graph
            .capture(format)
            .i420()
            .context("conversion")?
            .avc(30, 1000)
            .context("encoder")?,
        encoder: H264SoftwareEncoder::new(
            format,
            MediaFormat::new(Codec::H264, 160, 96, 30, 1000),
        )?,
        encoded: 0,
        bytes: 0,
        refreshes: vec![],
    };
    let connect = |viewer| async move {
        Ok::<_, anyhow::Error>(Delivery {
            viewer,
            lease: None,
            peer: Peer::new().await?,
        })
    };
    let (mut a, mut b) = tokio::try_join!(connect(VIEWERS[0]), connect(VIEWERS[1]))?;
    for wrong in [
        Scope {
            source: 9,
            ..STREAM
        },
        Scope { epoch: 3, ..STREAM },
        Scope { grant: 6, ..STREAM },
        Scope {
            rendition: Rendition {
                config: 9,
                ..STREAM.rendition
            },
            ..STREAM
        },
    ] {
        ensure!(!source.subscribe(wrong, &mut b)?);
    }
    ensure!(source.subscribe(STREAM, &mut a)? && source.subscribe(STREAM, &mut b)?);
    ensure!(graph.snapshot().len() == 5);
    let mut refresh = false;
    for seq in 1..=12 {
        source.encode(refresh).await?;
        refresh = false;
        if seq == 10 {
            let stale = source.prepare(&b)?.context("pending withdrawal")?;
            ensure!(source.routes.withdraw(STREAM.grant, b.viewer, 2));
            ensure!(!source.dispatch(&mut b, &stale).await?);
            ensure!(source.publication.revoke(b.viewer));
            b.lease.take();
            ensure!(
                graph.snapshot().len() == 4
                    && source.publication.finish(&stale.receipt, true) == Err(Error::Stale)
            );
            // A report withdrawal retires the entire tree. Re-admit the survivor
            // under a fresh stream ID without resetting its decoder or encoder.
            source.route = 3;
            ensure!(source
                .routes
                .reserve(demand(3, &[a.viewer], source.now()), &Failures::default())
                .is_ok());
            ensure!(!source.subscribe(STREAM, &mut b)? && !source.dispatch(&mut b, &stale).await?);
        }
        let pa = source.prepare(&a)?.context("healthy viewer blocked")?;
        let pb = if seq < 10 { source.prepare(&b)? } else { None };
        ensure!(pb.is_some() == (seq < 10 && seq != 5));
        if let Some(p) = &pb {
            ensure!(Arc::ptr_eq(&pa.unit.payload, &p.unit.payload));
            ensure!(!source.dispatch(&mut a, p).await?);
            ensure!(source.dispatch(&mut b, p).await?);
        } else if seq == 5 {
            refresh = true;
        }
        ensure!(source.dispatch(&mut a, &pa).await?);
        let ya = a.peer.receive(&pa.unit, false).await?;
        ensure!(source.confirm(&mut a, pa).await?);
        if let Some(p) = pb {
            let yb = b.peer.receive(&p.unit, seq == 4).await?;
            ensure!(source.confirm(&mut b, p).await? == (seq != 4));
            ensure!(seq == 4 || ya == yb);
        }
    }
    ensure!(
        source.refreshes == [1, 6]
            && a.peer.decoded == (1..=12).collect::<Vec<_>>()
            && b.peer.decoded == [1, 2, 3, 6, 7, 8, 9]
    );
    ensure!(a.peer.sent_bytes == source.bytes);
    source.encode(false).await?;
    let expired = source.prepare(&a)?.context("expiry probe")?;
    // Advance the fixture clock to the exclusive lease deadline.
    source.start -= Duration::from_millis(DEADLINE);
    ensure!(!source.dispatch(&mut a, &expired).await?);
    ensure!(source.routes.expire(source.now()) == 1 && source.routes.usage() == Default::default());
    let report = json!({"transport":"pinned loopback QUIC", "encoder":"OpenH264", "encoders":1, "encoded":source.encoded, "encoded_bytes":source.bytes, "idr":source.refreshes, "predictive":source.encoded - source.refreshes.len() as u64, "decoded":[a.peer.decoded, b.peer.decoded], "sent_payload_bytes":[a.peer.sent_bytes,b.peer.sent_bytes], "receiver_discard":4, "dependency_suppressed":5, "withdrawal":10, "expiry_blocked":13, "atomic_rollback":true, "scope_denials":4});
    drop((a, b, source));
    ensure!(graph.snapshot().is_empty());
    println!("{report}");
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(20), run()).await?
}
