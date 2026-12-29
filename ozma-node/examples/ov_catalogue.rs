// SPDX-License-Identifier: AGPL-3.0-only
//! Pinned QUIC startup with pre-provisioned observations and retained RGBA.
//! The private child pipe supplies the endpoint, certificate and session nonce.
//! Observations model an existing trusted session snapshot; no discovery RPC.
//! Limits cover application payloads and pixel work, not OS or QUIC overhead.
use anyhow::{bail, ensure, Context, Result};
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicServer, QuicTransport, SessionTransport, TransportEvent,
};
use ozma_video::live::LiveEncoder;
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

type Hash = [u8; 32];
const W: usize = 16;
const H: usize = 12;
const SIZE: usize = W * H * 4;
const EPOCH: u64 = 17;
const HEADER: usize = 41;
fn hash(b: &[u8]) -> Hash {
    Sha256::digest(b).into()
}
fn picture(seq: u64) -> Vec<u8> {
    let mut pixels: Vec<_> = (0..W * H)
        .flat_map(|i| [i as u8, (i * 11) as u8, 37, 255])
        .collect();
    pixels[20] = seq as u8;
    pixels
}

struct Object {
    bytes: Vec<u8>,
    digest: Hash,
    base: Option<Hash>,
    output: Hash,
    work: usize,
}
impl Object {
    fn new(bytes: Vec<u8>, seq: u64, dependent: bool) -> Self {
        Self {
            digest: hash(&bytes),
            bytes,
            base: dependent.then(|| hash(&picture(seq - 1))),
            output: hash(&picture(seq)),
            work: if dependent { 1 } else { W * H },
        }
    }
}

// Pre-encode both alternatives once for all recipients in this content domain.
fn catalogue() -> Result<Vec<Object>> {
    let mut enc = LiveEncoder::new(W as u32, H as u32, EPOCH).unwrap();
    enc.encode(&picture(1), true).unwrap();
    let mut objects = vec![];
    for seq in 2..=3 {
        let seed = enc.clone().encode(&picture(seq), true).unwrap();
        let edit = enc.encode(&picture(seq), false).unwrap();
        ensure!(seed[4] == 0 && edit[4] == 1 && edit.len() < seed.len());
        objects.push(Object::new(seed, seq, false));
        objects.push(Object::new(edit, seq, true));
    }
    Ok(objects)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    viewer: u32,
    epoch: u64,
    pin: Hash,
}
#[derive(Clone, Copy)]
struct Observation {
    scope: Scope,
    expires: Instant,
    retained: Option<Hash>,
    replace: bool,
    bytes: usize,
    storage: usize,
    pixels: usize,
}
struct Lease {
    scope: Scope,
    active: bool,
    remaining: usize,
}
impl Lease {
    fn permits(&self, o: &Observation, item: &Object) -> bool {
        self.active
            && self.scope == o.scope
            && Instant::now() < o.expires
            && o.storage >= SIZE
            && o.pixels >= item.work
            && item.bytes.len() <= self.remaining.min(o.bytes)
            && item.base.is_none_or(|h| o.replace && o.retained == Some(h))
            && hash(&item.bytes) == item.digest
    }
    fn choose<'a>(&self, o: &Observation, items: &'a [Object]) -> Option<&'a Object> {
        items
            .iter()
            .filter(|i| self.permits(o, i))
            .min_by_key(|i| i.bytes.len())
    }
}

// Strict decoder for the two OVO1 forms used here. Check the complete previous
// surface, including untouched pixels, before using a retained reference.
fn apply(packet: &[u8], seq: u64, canvas: &mut [u8]) -> Result<Option<Hash>> {
    ensure!((HEADER..=HEADER + SIZE).contains(&packet.len()) && &packet[..4] == b"OVO1");
    let num = |i: usize| u64::from_be_bytes(packet[i..i + 8].try_into().unwrap());
    let dim = |i: usize| u16::from_be_bytes(packet[i..i + 2].try_into().unwrap()) as usize;
    ensure!(num(5) == EPOCH && num(21) == seq);
    let (x, y, w, h) = (dim(29), dim(31), dim(33), dim(35));
    let data = &packet[HEADER..];
    ensure!(
        w > 0
            && h > 0
            && x + w <= W
            && y + h <= H
            && data.len() == 4 * w * h
            && data.len() == u32::from_be_bytes(packet[37..41].try_into()?) as usize
    );
    match packet[4] {
        0 => ensure!(num(13) == 0 && (x, y, w, h) == (0, 0, W, H)),
        1 if num(13) == seq - 1 => {
            if hash(canvas) != hash(&picture(seq - 1)) {
                return Ok(None);
            }
        }
        _ => bail!("unexpected operation"),
    }
    for (row, src) in data.chunks_exact(w * 4).enumerate() {
        let start = ((row + y) * W + x) * 4;
        canvas[start..start + src.len()].copy_from_slice(src);
    }
    let output = hash(canvas);
    ensure!(output == hash(&picture(seq)));
    Ok(Some(output))
}

async fn receiver(corrupt: bool) -> Result<()> {
    let mut canvas = picture(1);
    if corrupt {
        canvas[0] ^= 1;
    }
    let server = QuicServer::bind("127.0.0.1:0".parse()?)?;
    let nonce = rand::random::<[u8; 32]>();
    println!(
        "{}",
        json!([server.local_addr()?, server.certificate_der(), nonce])
    );
    let mut peer = server.accept().await?;
    // QUIC datagrams may overtake the session stream. Hold at most one until
    // the sender proves possession of the out-of-band session credential.
    let mut pending = None;
    loop {
        match peer.recv().await {
            TransportEvent::Payload {
                channel: ChannelId::CONTROL,
                payload,
            } if payload[..] == nonce => break,
            event @ TransportEvent::Datagram {
                channel: ChannelId::VIDEO,
                ..
            } if pending.is_none() => pending = Some(event),
            _ => bail!("invalid session binding"),
        }
    }
    let mut seq = 2;
    let mut misses = 0;
    loop {
        let event = match pending.take() {
            Some(e) => e,
            None => peer.recv().await,
        };
        match event {
            TransportEvent::Datagram {
                channel: ChannelId::VIDEO,
                payload,
            } => {
                let receipt = match apply(&payload, seq, &mut canvas)? {
                    Some(h) => {
                        seq += 1;
                        h.to_vec()
                    }
                    None => {
                        misses += 1;
                        vec![0]
                    }
                };
                peer.send(ChannelId::CONTROL, receipt.into()).await?;
            }
            TransportEvent::Payload {
                channel: ChannelId::CONTROL,
                payload,
            } if payload[..] == [255] => {
                ensure!(seq == if corrupt { 3 } else { 4 } && misses == usize::from(corrupt));
                return Ok(());
            }
            _ => bail!("unexpected receiver event"),
        }
    }
}

struct Viewer {
    child: Child,
    addr: SocketAddr,
    peer: QuicTransport,
    lease: Lease,
    obs: Observation,
    sent: Vec<usize>,
}
impl Viewer {
    async fn start(mode: &str) -> Result<Self> {
        let retained = hash(&picture(1));
        let expires = Instant::now() + Duration::from_secs(20);
        let mut child = Command::new(std::env::current_exe()?)
            .arg(mode)
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let line = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .next_line()
            .await?
            .context("missing pin")?;
        let (addr, der, nonce): (SocketAddr, Vec<u8>, [u8; 32]) = serde_json::from_str(&line)?;
        ensure!(addr.ip().is_loopback() && !der.is_empty());
        let scope = Scope {
            viewer: child.id().context("missing pid")?,
            pin: hash(&der),
            epoch: EPOCH,
        };
        let obs = Observation {
            scope,
            expires,
            retained: Some(retained),
            replace: true,
            bytes: HEADER + SIZE,
            storage: SIZE,
            pixels: W * H,
        };
        let lease = Lease {
            scope,
            active: true,
            remaining: 1024,
        };
        let peer =
            QuicClient::connect(addr, "localhost", der, ChannelMap::default_session()).await?;
        peer.send(ChannelId::CONTROL, nonce.to_vec().into()).await?;
        Ok(Self {
            child,
            addr,
            peer,
            lease,
            obs,
            sent: vec![],
        })
    }
    async fn dispatch(&mut self, item: &Object) -> Result<bool> {
        ensure!(self.lease.permits(&self.obs, item), "dispatch denied");
        self.peer
            .send(ChannelId::VIDEO, item.bytes.clone().into())
            .await?;
        self.sent.push(item.bytes.len());
        self.lease.remaining -= item.bytes.len();
        match self.peer.recv().await {
            TransportEvent::Payload {
                channel: ChannelId::CONTROL,
                payload,
            } => {
                if payload[..] == [0] {
                    self.obs.retained = None;
                    return Ok(false);
                }
                ensure!(payload[..] == item.output);
                self.obs.retained = Some(item.output);
                Ok(true)
            }
            _ => bail!("missing receipt"),
        }
    }
    async fn stop(&mut self) -> Result<()> {
        self.peer.send(ChannelId::CONTROL, vec![255].into()).await?;
        ensure!(self.child.wait().await?.success());
        Ok(())
    }
}

async fn run() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--warm") => return receiver(false).await,
        Some("--corrupt") => return receiver(true).await,
        Some(_) => bail!("unexpected argument"),
        None => (),
    }
    let items = catalogue()?;
    let (first, next) = items.split_at(2);
    let (mut a, mut b) = tokio::try_join!(Viewer::start("--warm"), Viewer::start("--corrupt"))?;
    let o = a.obs;
    for denied in [
        b.obs,
        Observation {
            expires: Instant::now(),
            ..o
        },
        Observation { bytes: 44, ..o },
        Observation {
            storage: SIZE - 1,
            ..o
        },
        Observation { pixels: 0, ..o },
        Observation {
            scope: Scope {
                epoch: EPOCH - 1,
                ..o.scope
            },
            ..o
        },
    ] {
        ensure!(a.lease.choose(&denied, first).is_none());
    }
    for cold in [
        Observation {
            replace: false,
            ..o
        },
        Observation {
            retained: Some([0; 32]),
            ..o
        },
    ] {
        ensure!(a
            .lease
            .choose(&cold, first)
            .context("no fallback")?
            .base
            .is_none());
    }
    let left = a.lease.choose(&o, first).context("left")?;
    let right = b.lease.choose(&b.obs, first).context("right")?;
    ensure!(std::ptr::eq(left, right) && left.base.is_some());
    let start = Instant::now();
    let results = tokio::try_join!(a.dispatch(left), b.dispatch(right))?;
    ensure!(results == (true, false));
    let first_us = start.elapsed().as_micros();
    let repair = b.lease.choose(&b.obs, first).context("repair")?;
    ensure!(repair.base.is_none() && b.dispatch(repair).await? && a.obs.retained == b.obs.retained);
    let recovered_us = start.elapsed().as_micros();
    let queued = b.lease.choose(&b.obs, next).context("queued")?;
    b.lease.active = false;
    ensure!(b.dispatch(queued).await.is_err() && b.lease.choose(&b.obs, next).is_none());
    let continued = a.lease.choose(&a.obs, next).context("continue")?;
    ensure!(continued.base.is_some() && a.dispatch(continued).await?);
    tokio::try_join!(a.stop(), b.stop())?;
    println!(
        "{}",
        json!({
            "fixture":"ov_catalogue", "sender_pid":std::process::id(),
            "receiver_pids":[o.scope.viewer,b.obs.scope.viewer], "pinned_quic":[a.addr,b.addr],
            "video_handshake_messages":0, "one_way_session_binding_bytes_per_peer":32,
            "preencoded_objects":items.len(), "warm_video_bytes":a.sent, "damaged_video_bytes":b.sent,
            "first_receipts_us":first_us, "recovered_us":recovered_us,
            "startup_sha256":format!("{:x}",Sha256::digest(picture(2))),
            "retained_verified":true, "independent_repairs":[0,1],
            "rejected":["foreign_scope","expired","bytes","storage","pixels","epoch","revoked_queued","revoked_fresh"],
            "per_viewer_payload_budget":1024, "remaining":[a.lease.remaining,b.lease.remaining]
        })
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    timeout(Duration::from_secs(20), run()).await?
}
