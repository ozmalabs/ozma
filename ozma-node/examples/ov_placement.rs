// SPDX-License-Identifier: AGPL-3.0-only
//! One controller owns admission and also consumes the grayscale result.
//! Three independent worker processes advertise on pinned QUIC connections.
//! Rates, queue delays and pixel budgets are fixture inputs, not OS quotas.
use anyhow::{bail, ensure, Context, Result};
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicServer, QuicTransport, SessionTransport, TransportEvent,
};
use ozma_video::{
    distribution::{Failures, Link, Report, Request},
    hybrid::{Fanout, Measurement},
    reservations::{Demand, Error, Reservations, Resources},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    net::SocketAddr,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::timeout,
};

const SOURCE: u64 = 1;
const RGB: u64 = 2;
const DIRECT: u64 = 100;
const GRAY: u64 = 11;
const N: u64 = 64 * 64;
const RATE: u64 = 8 * 30 * N;
const LINK: u64 = 100_000_000;
const TTL: u64 = 20_000;
const WORK: Resources = Resources {
    compute: N,
    storage_bytes: 4 * N,
};
type Hash = [u8; 32];
fn hash(b: &[u8]) -> Hash {
    Sha256::digest(b).into()
}
fn input() -> Vec<u8> {
    (0..3 * N).map(|i| ((i * 73) ^ (i >> 4)) as u8).collect()
}
fn luma(rgb: &[u8]) -> Vec<u8> {
    rgb.as_chunks::<3>()
        .0
        .iter()
        .map(|p| ((77 * u32::from(p[0]) + 150 * u32::from(p[1]) + 29 * u32::from(p[2])) >> 8) as u8)
        .collect()
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
enum Op {
    Rgb64,
    Luma64,
}
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
struct Scope {
    pin: Hash,
    site: u64,
    grant: u64,
    viewer: u64,
    op: Op,
    input: Hash,
    revision: u64,
}
impl Scope {
    fn new(site: u64, pin: Hash) -> Self {
        let direct = site == RGB;
        Self {
            pin,
            site,
            grant: if direct { DIRECT } else { GRAY },
            viewer: if direct { RGB } else { SOURCE },
            op: if direct { Op::Rgb64 } else { Op::Luma64 },
            input: hash(&input()),
            revision: 1,
        }
    }
}
#[derive(Clone, Copy, Serialize, Deserialize)]
struct Offer {
    scope: Scope,
    compute: u64,
    storage: u64,
    bps: u64,
    queue_us: u64,
}
impl Offer {
    fn cost(self) -> Option<(u64, u64)> {
        let output = Measurement {
            bytes: N,
            encode_us: 0,
            decode_us: 0,
            max_error: 0,
            compatible: true,
            reference_confirmed: true,
        };
        Fanout {
            upload: Measurement {
                bytes: 3 * N,
                ..output
            },
            upload_bps: self.bps,
            outputs: &[(output, self.bps)],
            queue_us: self.queue_us,
            memory: WORK.storage_bytes,
            authorized: true,
        }
        .cost(0)
    }
}
#[derive(Serialize, Deserialize)]
enum CommandFrame {
    Reserve(Scope),
    Prepare(Scope),
    Dispatch(Scope),
    Withdraw,
    Stop,
}
#[derive(Serialize, Deserialize)]
enum Reply {
    Ready,
    Denied,
    Prepared(u128),
    Withdrawn(Scope),
}
async fn read(p: &mut QuicTransport) -> Result<bytes::Bytes> {
    match p.recv().await {
        TransportEvent::Payload {
            channel: ChannelId::CONTROL,
            payload,
        } if payload.len() <= 3 * N as usize => Ok(payload),
        _ => bail!("unexpected QUIC event"),
    }
}
async fn send(p: &QuicTransport, data: Vec<u8>) -> Result<()> {
    p.sender().send(ChannelId::CONTROL, data.into()).await?;
    Ok(())
}

async fn serve(site: u64) -> Result<()> {
    let server = QuicServer::bind("127.0.0.1:0".parse()?)?;
    let nonce = rand::random::<Hash>();
    let scope = Scope::new(site, hash(server.certificate_der()));
    println!(
        "{}",
        json!([server.local_addr()?, server.certificate_der(), nonce])
    );
    let mut p = server.accept().await?;
    ensure!(read(&mut p).await?[..] == nonce);
    if site == RGB {
        // The pre-authorized endpoint takes the original frame as its first
        // application message after binding. No offer exchange or job RPC.
        for _ in 0..2 {
            let data = read(&mut p).await?;
            ensure!(hash(&data) == scope.input);
            send(&p, hash(&data).to_vec()).await?;
        }
        ensure!(matches!(
            serde_json::from_slice(&read(&mut p).await?)?,
            CommandFrame::Stop
        ));
        return Ok(());
    }
    let offer = Offer {
        scope,
        compute: if site == 3 { N - 1 } else { N },
        storage: 4 * N,
        bps: LINK,
        queue_us: (site - 3) * 500,
    };
    let deadline = Instant::now() + Duration::from_millis(TTL);
    send(&p, serde_json::to_vec(&offer)?).await?;
    let mut active = false;
    let mut withdrawn = false;
    let mut pending = None;
    loop {
        let cmd = serde_json::from_slice(&read(&mut p).await?)?;
        let permits = |s| {
            s == scope
                && !withdrawn
                && Instant::now() < deadline
                && offer.compute >= WORK.compute
                && offer.storage >= WORK.storage_bytes
                && offer.bps >= 3 * RATE
        };
        let reply = match cmd {
            CommandFrame::Stop => break,
            CommandFrame::Reserve(s) if permits(s) && !active => {
                active = true;
                Reply::Ready
            }
            CommandFrame::Prepare(s) => {
                let data = read(&mut p).await?;
                if active && permits(s) && pending.is_none() && hash(&data) == scope.input {
                    let t = Instant::now();
                    pending = Some(luma(&data));
                    Reply::Prepared(t.elapsed().as_nanos())
                } else {
                    Reply::Denied
                }
            }
            CommandFrame::Dispatch(s) if active && permits(s) && pending.is_some() => {
                send(&p, pending.take().unwrap()).await?;
                continue;
            }
            CommandFrame::Withdraw if !withdrawn => {
                withdrawn = true;
                active = false;
                pending = None;
                Reply::Withdrawn(Scope {
                    revision: 2,
                    ..scope
                })
            }
            _ => Reply::Denied,
        };
        send(&p, serde_json::to_vec(&reply)?).await?;
    }
    Ok(())
}

struct Peer {
    child: Child,
    addr: SocketAddr,
    p: QuicTransport,
    scope: Scope,
    bytes: usize,
}
impl Peer {
    async fn start(site: u64) -> Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .arg(site.to_string())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let line = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .next_line()
            .await?
            .context("missing pin")?;
        let (addr, der, nonce): (SocketAddr, Vec<u8>, Hash) = serde_json::from_str(&line)?;
        ensure!(addr.ip().is_loopback() && !der.is_empty());
        let scope = Scope::new(site, hash(&der));
        let p = QuicClient::connect(addr, "localhost", der, ChannelMap::default_session()).await?;
        send(&p, nonce.to_vec()).await?;
        Ok(Self {
            child,
            addr,
            p,
            scope,
            bytes: nonce.len(),
        })
    }
    async fn receive(&mut self) -> Result<bytes::Bytes> {
        let b = read(&mut self.p).await?;
        self.bytes += b.len();
        Ok(b)
    }
    async fn write(&mut self, b: Vec<u8>) -> Result<()> {
        self.bytes += b.len();
        send(&self.p, b).await
    }
    async fn rpc(&mut self, cmd: CommandFrame, data: &[u8]) -> Result<bytes::Bytes> {
        self.write(serde_json::to_vec(&cmd)?).await?;
        if !data.is_empty() {
            self.write(data.to_vec()).await?;
        }
        self.receive().await
    }
    async fn control(&mut self, cmd: CommandFrame, data: &[u8]) -> Result<Reply> {
        Ok(serde_json::from_slice(&self.rpc(cmd, data).await?)?)
    }
    async fn stop(&mut self) -> Result<()> {
        self.write(serde_json::to_vec(&CommandFrame::Stop)?).await?;
        ensure!(self.child.wait().await?.success());
        Ok(())
    }
}

fn report(site: u64, grant: u64, bps: u64, targets: &[u64]) -> Report {
    Report {
        site,
        grant,
        revision: 1,
        observed_ms: 0,
        expires_ms: TTL,
        ingress_bps: bps,
        egress_bps: bps,
        publish: !targets.is_empty(),
        relay: false,
        view: grant == GRAY || site == RGB,
        opaque_forward: false,
        links: targets
            .iter()
            .map(|&to| Link {
                to,
                free_bps: bps,
                cost: 1,
                encrypted: true,
            })
            .collect(),
    }
}
fn demand(id: u64, grant: u64, source: u64, to: u64, bps: u64, now_ms: u64) -> Demand {
    Demand::new(
        id,
        Request {
            source,
            grant,
            now_ms,
            max_age_ms: TTL,
            bps,
            end_to_end: true,
        },
        &[to],
        TTL,
    )
}
struct Catalogue {
    r: Reservations,
    start: Instant,
}
impl Catalogue {
    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
    fn permits(&self, id: u64, to: u64) -> bool {
        self.r.permits(id, to, self.now(), &Failures::default())
    }
    async fn forward(&self, peer: &mut Peer, b: &[u8]) -> Result<u128> {
        ensure!(peer.scope.site == RGB && hash(b) == peer.scope.input && self.permits(DIRECT, RGB));
        let t = Instant::now();
        peer.write(b.to_vec()).await?;
        ensure!(peer.receive().await?[..] == peer.scope.input);
        Ok(t.elapsed().as_micros())
    }
    // Reserve both directions atomically. A worker is a trusted decoder
    // and a new publisher, not an opaque relay of the RGB stream.
    fn place(&mut self, offers: &[Offer], rejected: &mut Vec<u64>) -> Result<usize> {
        for (i, o) in offers.iter().enumerate() {
            let site = o.scope.site;
            let now = self.now();
            let upload = demand(2 * site, GRAY, SOURCE, site, 3 * RATE, now);
            let mut download = demand(2 * site + 1, GRAY, site, SOURCE, RATE, now);
            download.source = WORK;
            let before = self.r.usage();
            match self
                .r
                .reserve_batch(&[upload, download], &Failures::default())
            {
                Ok(()) => return Ok(i),
                Err(Error::Unavailable(_)) => {
                    ensure!(before == self.r.usage());
                    rejected.push(site)
                }
                Err(e) => bail!("admission: {e:?}"),
            }
        }
        bail!("no admissible worker")
    }
    async fn prepare(&self, p: &mut Peer, b: &[u8]) -> Result<u128> {
        let s = p.scope;
        ensure!(
            hash(b) == s.input
                && self.permits(2 * s.site, s.site)
                && self.permits(2 * s.site + 1, SOURCE)
        );
        let Reply::Prepared(ns) = p.control(CommandFrame::Prepare(s), b).await? else {
            bail!("prepare denied")
        };
        Ok(ns)
    }
    async fn execute(&self, p: &mut Peer, b: &[u8], expected: &[u8]) -> Result<serde_json::Value> {
        let s = p.scope;
        let before = p.bytes;
        let t = Instant::now();
        let ns = self.prepare(p, b).await?;
        ensure!(self.permits(2 * s.site + 1, SOURCE));
        let out = p.rpc(CommandFrame::Dispatch(s), &[]).await?;
        ensure!(out[..] == *expected);
        Ok(
            json!({"site":s.site,"compute_ns":ns,"round_trip_us":t.elapsed().as_micros(),"application_bytes":p.bytes-before,"sha256":format!("{:x}",Sha256::digest(out))}),
        )
    }
}

async fn run() -> Result<()> {
    if let Some(arg) = std::env::args().nth(1) {
        return serve(arg.parse()?).await;
    }
    let mut cat = Catalogue {
        r: Reservations::default(),
        start: Instant::now(),
    };
    let b = input();
    let mut rgb = Peer::start(RGB).await?;
    ensure!(
        cat.r.update(report(SOURCE, DIRECT, LINK, &[RGB]))
            && cat.r.update(report(RGB, DIRECT, LINK, &[]))
    );
    ensure!(cat
        .r
        .reserve(
            demand(DIRECT, DIRECT, SOURCE, RGB, 3 * RATE, cat.now()),
            &Failures::default()
        )
        .is_ok());
    let first = cat.forward(&mut rgb, &b).await?;
    let mut peers = vec![rgb];
    let mut offers = vec![];
    for site in 3..=5 {
        let mut peer = Peer::start(site).await?;
        let offer: Offer = serde_json::from_slice(&peer.receive().await?)?;
        ensure!(offer.scope == peer.scope && offer.cost().is_some());
        cat.r.set_capacity(
            site,
            Resources {
                compute: offer.compute,
                storage_bytes: offer.storage,
            },
        );
        ensure!(cat.r.update(report(site, GRAY, offer.bps, &[SOURCE])));
        offers.push(offer);
        peers.push(peer);
    }
    let sites: Vec<_> = offers.iter().map(|o| o.scope.site).collect();
    ensure!(cat.r.update(report(SOURCE, GRAY, LINK, &sites)));
    offers.sort_by_key(|o| o.cost().unwrap());
    let costs:Vec<_>=offers.iter().map(|o|json!({"site":o.scope.site,"compute":o.compute,"storage":o.storage,"bps":o.bps,"estimated_us":o.cost().unwrap().1})).collect();
    let endpoints: Vec<_> = peers
        .iter()
        .map(|p| json!({"site":p.scope.site,"pid":p.child.id(),"addr":p.addr}))
        .collect();
    let t = Instant::now();
    let expected: Vec<u8> = b
        .as_chunks::<3>()
        .0
        .iter()
        .map(|p| {
            ([77, 150, 29]
                .iter()
                .zip(p)
                .map(|(w, &c)| w * u32::from(c))
                .sum::<u32>()
                / 256) as u8
        })
        .collect();
    let reference_ns = t.elapsed().as_nanos();
    let t = Instant::now();
    let local = luma(&b);
    let local_ns = t.elapsed().as_nanos();
    ensure!(local == expected);
    let mut rejected = vec![];
    let primary = offers[cat.place(&offers, &mut rejected)?];
    let s = primary.scope;
    ensure!(s.site == 4 && rejected == [3]);
    let p = peers.iter_mut().find(|p| p.scope == s).context("primary")?;
    use CommandFrame::*;
    ensure!(matches!(p.control(Dispatch(s), &[]).await?, Reply::Denied));
    for wrong in [
        Scope { viewer: RGB, ..s },
        Scope { op: Op::Rgb64, ..s },
        Scope { grant: DIRECT, ..s },
        Scope { pin: [0; 32], ..s },
        Scope { revision: 0, ..s },
    ] {
        ensure!(matches!(
            p.control(Reserve(wrong), &[]).await?,
            Reply::Denied
        ));
    }
    ensure!(matches!(p.control(Reserve(s), &[]).await?, Reply::Ready));
    let mut bad = b.clone();
    bad[0] ^= 1;
    ensure!(matches!(p.control(Prepare(s), &bad).await?, Reply::Denied));
    let a = cat.execute(p, &b, &expected).await?;
    let discarded_ns = cat.prepare(p, &b).await?;
    let Reply::Withdrawn(tombstone) = p.control(Withdraw, &[]).await? else {
        bail!("missing withdrawal")
    };
    ensure!(tombstone == Scope { revision: 2, ..s });
    cat.r.expire(cat.now());
    ensure!(cat.r.withdraw(s.grant, s.site, tombstone.revision));
    ensure!(!cat.r.update(report(s.site, GRAY, primary.bps, &[SOURCE])));
    ensure!(!cat.permits(2 * s.site, s.site) && !cat.permits(2 * s.site + 1, SOURCE));
    for cmd in [Dispatch(s), Reserve(s)] {
        ensure!(matches!(p.control(cmd, &[]).await?, Reply::Denied));
    }
    let continued = cat.forward(&mut peers[0], &b).await?;
    let backup = offers[cat.place(&offers, &mut rejected)?].scope;
    // Even a planner holding the old catalogue snapshot must skip site 4.
    ensure!(backup.site == 5 && rejected == [3, 3, 4]);
    let p = peers
        .iter_mut()
        .find(|p| p.scope == backup)
        .context("backup")?;
    ensure!(matches!(
        p.control(Reserve(backup), &[]).await?,
        Reply::Ready
    ));
    let z = cat.execute(p, &b, &expected).await?;
    ensure!(
        matches!(p.control(Withdraw, &[]).await?, Reply::Withdrawn(scope) if scope == Scope {revision:2,..backup})
    );
    ensure!(cat.r.revoke(GRAY) == 2 && cat.permits(DIRECT, RGB) && cat.r.release(DIRECT));
    ensure!(cat.r.usage() == Default::default());
    for p in &mut peers {
        p.stop().await?;
    }
    println!(
        "{}",
        json!({"fixture":"ov_placement","controller_pid":std::process::id(),"pinned_quic":endpoints,
        "direct":{"before_discovery":true,"exact":2,"frame_bytes":b.len(),"receipt_us":[first,continued]},
        "catalogue":costs,"required_compute":WORK.compute,"atomic_rejections":rejected,
        "primary":a,"backup":z,"withdrawn_site":s.site,"discarded_compute_ns":discarded_ns,
        "denied":["unleased","viewer","op","grant","pin","revision","input","stale_offer","queued_dispatch","readmission"],
        "remote_media_bytes_per_job":b.len()+expected.len(),"local_media_bytes_per_job":0,"local_compute_ns":local_ns,"reference_ns":reference_ns,
        "total_quic_application_bytes":peers.iter().map(|p|p.bytes).sum::<usize>(),"final_reservations":0})
    );
    Ok(())
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    timeout(Duration::from_millis(TTL), run()).await?
}
