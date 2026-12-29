// SPDX-License-Identifier: AGPL-3.0-only
//! Loopback qualification only. See ov_relay/README.md for measurement boundaries.
use anyhow::{bail, ensure, Context, Result};
use clap::Parser;
use ozma_client::VideoAssembler;
use ozma_decode::{DecodeMeta, H264Decoder, VideoDecoder};
use ozma_encode::H264SoftwareEncoder;
use ozma_media::{EncodedFrame, Encoder, Frame, FrameFormat};
use ozma_protocol::{media::VideoFragmentHeader, Codec, MediaFormat};
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicConfig, QuicServer, QuicTransport, SessionTransport,
    TransportEvent,
};
use ozma_video::distribution::{Failures, Link, Report, Request};
use ozma_video::reservations::{Demand, Reservations, Resources};
use serde_json::json;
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

const WAIT: Duration = Duration::from_secs(10);
const VIEWERS: [u64; 2] = [4, 5];

#[derive(Parser)]
#[command(about = "Synthetic AVC through two pinned loopback QUIC relay processes")]
struct Options {
    #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(2..=1_000_000_000))]
    frames: u64,
    /// Kill primary before this zero-based frame (default: halfway).
    #[arg(long)]
    fail_at: Option<u64>,
    /// Omit every Nth frame for viewer 5, except first frame on each path (0 disables).
    #[arg(long, default_value_t = 0)]
    drop_every: u64,
    #[arg(long, hide = true)]
    worker: bool,
}

impl Options {
    fn drop_frame(&self, seq: u64) -> bool {
        self.drop_every != 0
            && seq != 0
            && Some(seq) != self.fail_at
            && (seq + 1).is_multiple_of(self.drop_every)
    }
}

async fn accept(server: &QuicServer, role: u8) -> Result<QuicTransport> {
    let mut peer = server.accept().await?;
    ensure!(
        matches!(peer.recv().await, TransportEvent::Payload {channel: ChannelId::CONTROL, payload} if payload[..] == [role]),
        "wrong peer role"
    );
    peer.send(ChannelId::CONTROL, vec![role].into()).await?;
    Ok(peer)
}

async fn worker(opts: Options) -> Result<()> {
    let server = QuicServer::bind("127.0.0.1:0".parse()?)?;
    println!(
        "{}",
        json!([server.local_addr()?, server.certificate_der()])
    );
    let (mut source, a, b) = timeout(WAIT, async {
        Ok::<_, anyhow::Error>((
            accept(&server, 1).await?,
            accept(&server, 4).await?,
            accept(&server, 5).await?,
        ))
    })
    .await??;
    loop {
        match source.recv().await {
            TransportEvent::Datagram {
                channel: ChannelId::VIDEO,
                payload,
            } => {
                let (header, _) =
                    VideoFragmentHeader::parse(&payload).context("bad upstream fragment")?;
                a.send(ChannelId::VIDEO, payload.clone()).await?;
                if !opts.drop_frame(header.frame_sequence) {
                    b.send(ChannelId::VIDEO, payload).await?;
                } else if header.index == 0 {
                    // Explicit loss notification avoids a timer per intentional omission.
                    b.send(
                        ChannelId::CONTROL,
                        header.frame_sequence.to_le_bytes().to_vec().into(),
                    )
                    .await?;
                }
            }
            TransportEvent::Payload {
                channel: ChannelId::CONTROL,
                payload,
            } if payload[..] == [0] => return Ok(()),
            event => bail!("unexpected upstream event: {event:?}"),
        }
    }
}

struct Region {
    child: Child,
    source: QuicTransport,
    a: QuicTransport,
    b: QuicTransport,
}

impl Region {
    async fn start(opts: &Options) -> Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .args([
                "--worker",
                "--fail-at",
                &opts.fail_at.unwrap().to_string(),
                "--drop-every",
                &opts.drop_every.to_string(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let line = lines
            .next_line()
            .await?
            .context("relay exited before publishing pin")?;
        let (addr, der): (SocketAddr, Vec<u8>) = serde_json::from_str(&line)?;
        ensure!(addr.ip().is_loopback() && !der.is_empty());
        let der = der.as_slice();
        let connect = |role: u8| async move {
            let config = QuicConfig {
                keep_alive_interval: Some(Duration::from_secs(3)),
                ..Default::default()
            };
            let mut peer = QuicClient::connect_with_config(
                addr,
                "localhost",
                der,
                config,
                ChannelMap::default_session(),
            )
            .await?;
            peer.send(ChannelId::CONTROL, vec![role].into()).await?;
            ensure!(
                matches!(peer.recv().await, TransportEvent::Payload {channel: ChannelId::CONTROL, payload} if payload[..] == [role]),
                "relay handshake failed"
            );
            Ok::<_, anyhow::Error>(peer)
        };
        Ok(Self {
            child,
            source: connect(1).await?,
            a: connect(4).await?,
            b: connect(5).await?,
        })
    }
}

fn topology(q: Request) -> Reservations {
    let mut reg = Reservations::default();
    for (site, targets) in [
        (1, vec![2, 3]),
        (2, VIEWERS.to_vec()),
        (3, VIEWERS.to_vec()),
        (4, vec![]),
        (5, vec![]),
    ] {
        assert!(reg.update(Report {
            site,
            grant: q.grant,
            revision: 1,
            observed_ms: 0,
            expires_ms: u64::MAX,
            ingress_bps: q.bps,
            egress_bps: if site == 1 { q.bps } else { 2 * q.bps },
            publish: site == 1,
            relay: matches!(site, 2 | 3),
            view: VIEWERS.contains(&site),
            opaque_forward: false,
            links: targets
                .into_iter()
                .map(|to| Link {
                    to,
                    cost: if to == 3 { 4 } else { 1 },
                    free_bps: q.bps,
                    encrypted: true
                })
                .collect()
        }));
    }
    reg
}

struct Receiver {
    assembler: VideoAssembler,
    decoder: H264Decoder,
    decoded: [u64; 2],
    dropped: u64,
    recovery_us: u64,
}

impl Receiver {
    fn new() -> Result<Self> {
        Ok(Self {
            assembler: VideoAssembler::new(1 << 20, 4),
            decoder: H264Decoder::new()?,
            decoded: [0; 2],
            dropped: 0,
            recovery_us: 0,
        })
    }

    async fn check(
        &mut self,
        peer: &mut QuicTransport,
        expected: &EncodedFrame,
        drop: bool,
        failure: Option<Instant>,
    ) -> Result<Vec<u8>> {
        let seq = expected.sequence();
        loop {
            match peer.recv().await {
                TransportEvent::Payload {
                    channel: ChannelId::CONTROL,
                    payload,
                } if drop && payload[..] == seq.to_le_bytes() => {
                    self.dropped += 1;
                    return Ok(Vec::new());
                }
                TransportEvent::Datagram {
                    channel: ChannelId::VIDEO,
                    payload,
                } if !drop => {
                    let Some(packet) = self.assembler.push(&payload)? else {
                        continue;
                    };
                    ensure!(
                        packet.track_id == 0
                            && packet.sequence == seq
                            && packet.keyframe == expected.is_keyframe()
                            && packet.data == expected.data(),
                        "mismatch at {seq}"
                    );
                    let meta =
                        DecodeMeta::new(expected.pts_micros(), packet.sequence, packet.keyframe);
                    let frame = self
                        .decoder
                        .decode(&packet.data, meta)
                        .await?
                        .context("no decoded picture")?;
                    let y = frame.yuv.y;
                    ensure!(
                        y.len() == 160 * 96
                            && y[16 * 160 + left(seq) + 16] > 150
                            && y[80 * 160] < 100,
                        "wrong picture at {seq}"
                    );
                    if let Some(start) = failure {
                        if self.decoded[1] == 0 {
                            self.recovery_us = start.elapsed().as_micros() as u64;
                        }
                    }
                    self.decoded[usize::from(failure.is_some())] += 1;
                    return Ok(y);
                }
                event => bail!("unexpected event at {seq}: {event:?}"),
            }
        }
    }

    fn stats(&self, site: u64) -> serde_json::Value {
        json!({"site":site,"primary_decoded":self.decoded[0],"standby_decoded":self.decoded[1],"dropped":self.dropped,"recovery_us":self.recovery_us})
    }
}

fn left(seq: u64) -> usize {
    ((seq * 5) % 129) as usize
}

async fn run(opts: Options) -> Result<()> {
    let cut = opts.fail_at.unwrap();
    ensure!(
        cut > 0 && cut < opts.frames,
        "--fail-at must be between 1 and frames-1"
    );
    ensure!(opts.drop_every != 1, "--drop-every must be 0 or >= 2");
    let mut q = Request {
        source: 1,
        grant: 7,
        now_ms: 0,
        max_age_ms: u64::MAX,
        bps: 1_000_000,
        end_to_end: false,
    };
    let mut reg = topology(q);
    let mut down = Failures::default();
    let unit = Resources {
        compute: 1,
        storage_bytes: 1 << 20,
    };
    for site in [1, 2, 3] {
        reg.set_capacity(site, unit);
    }
    let mut demand = Demand::new(1, q, &VIEWERS, u64::MAX);
    demand.source = unit;
    demand.relay = unit;
    reg.reserve(demand.clone(), &down)
        .map_err(|e| anyhow::anyhow!("admission: {e:?}"))?;
    let initial = reg.usage();
    demand.id = 2;
    ensure!(reg.reserve(demand, &down).is_err() && reg.usage() == initial);
    let start = Instant::now();
    let mut primary = timeout(WAIT, Region::start(&opts)).await??;
    let mut standby = timeout(WAIT, Region::start(&opts)).await??;
    let pids = [primary.child.id().unwrap(), standby.child.id().unwrap()];
    let format = FrameFormat::rgb24(160, 96);
    let mut encoder =
        H264SoftwareEncoder::new(format, MediaFormat::new(Codec::H264, 160, 96, 30, 1000))?;
    let (mut a, mut b) = (Receiver::new()?, Receiver::new()?);
    let (mut bytes, mut fragments, mut drops) = (0u64, 0u64, 0u64);
    let mut failure = None;
    let mut reap_us = 0;
    let mut first_us = 0;
    // Fine stationary detail makes refresh pictures span multiple datagrams.
    let mut background = vec![41; 160 * 96 * 3];
    for (i, pixel) in background[32 * 480..64 * 480]
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .enumerate()
    {
        let (x, y) = (i % 160, i / 160);
        pixel.fill(((x * 31 + y * 17 + x * y) % 220) as u8);
    }
    let media_start = Instant::now();
    for seq in 0..opts.frames {
        q.now_ms = start.elapsed().as_millis() as u64;
        if seq == cut {
            ensure!(primary.child.try_wait()?.is_none());
            let kill = Instant::now();
            failure = Some(kill);
            primary.child.start_kill()?;
            let status = timeout(WAIT, primary.child.wait()).await??;
            ensure!(!status.success());
            #[cfg(unix)]
            ensure!(std::os::unix::process::ExitStatusExt::signal(&status) == Some(libc::SIGKILL));
            reap_us = kill.elapsed().as_micros();
            down.sites.insert(2);
            ensure!(VIEWERS.iter().all(|&v| !reg.permits(1, v, q.now_ms, &down)));
            reg.failover(1, q.now_ms, &down)
                .map_err(|e| anyhow::anyhow!("failover: {e:?}"))?;
            let usage = reg.usage();
            ensure!(
                !usage.resources.contains_key(&2)
                    && usage.resources[&3] == unit
                    && usage.links_bps.len() == 3
            );
        }
        let refresh = seq == cut || (seq > 0 && opts.drop_frame(seq - 1));
        if refresh {
            encoder.request_keyframe().await?;
        }
        let mut rgb = background.clone();
        for row in rgb.as_chunks_mut::<480>().0.iter_mut().take(32) {
            row[left(seq) * 3..left(seq) * 3 + 96].fill(215);
        }
        let packet = encoder
            .encode(Frame::with_data(format, seq * 33333, seq, false, rgb)?)
            .await?;
        ensure!(packet.sequence() == seq && (!(refresh || seq == 0) || packet.is_keyframe()));
        let tree = reg.tree(1).context("inactive stream")?;
        let relay = tree.parent[&4];
        ensure!(
            tree.parent[&5] == relay
                && tree.parent[&relay] == 1
                && relay == if failure.is_some() { 3 } else { 2 }
        );
        let region = if relay == 2 {
            &mut primary
        } else {
            &mut standby
        };
        let drop = opts.drop_frame(seq);
        timeout(WAIT, async {
            let count = u16::try_from(packet.data().len().div_ceil(1000))?;
            for (i, chunk) in packet.data().chunks(1000).enumerate() {
                ensure!(VIEWERS.iter().all(|&v| reg.permits(
                    1,
                    v,
                    start.elapsed().as_millis() as u64,
                    &down
                )));
                let header =
                    VideoFragmentHeader::new(packet.is_keyframe(), 0, seq, i as u16, count);
                region
                    .source
                    .send(ChannelId::VIDEO, header.encode_into(chunk).into())
                    .await?;
                fragments += 1;
            }
            let (ya, yb) = tokio::try_join!(
                a.check(&mut region.a, &packet, false, failure),
                b.check(&mut region.b, &packet, drop, failure)
            )?;
            ensure!(drop || ya == yb, "receiver luma differs at {seq}");
            Ok::<_, anyhow::Error>(())
        })
        .await
        .with_context(|| format!("frame {seq} timed out on relay {relay}"))??;
        if seq == 0 {
            first_us = start.elapsed().as_micros();
        }
        drops += u64::from(drop);
        bytes += packet.data().len() as u64;
    }
    let media_us = media_start.elapsed().as_micros();
    ensure!(reg.revoke(q.grant) == 1 && reg.usage().links_bps.is_empty());
    ensure!(
        a.decoded == [cut, opts.frames - cut]
            && b.decoded.iter().sum::<u64>() + drops == opts.frames
            && b.dropped == drops
            && !b.decoded.contains(&0)
    );
    standby
        .source
        .send(ChannelId::CONTROL, vec![0].into())
        .await?;
    ensure!(timeout(WAIT, standby.child.wait()).await??.success());
    println!(
        "{}",
        json!({
            "ok": true, "reservation_released":true,"contention_rejected":true,"frames": opts.frames, "fail_at": cut, "drop_every": opts.drop_every,
            "primary_pid": pids[0], "standby_pid": pids[1], "primary_kill_to_wait_us": reap_us,
            "recovery_us": a.recovery_us.max(b.recovery_us), "first_picture_us": first_us,
            "media_us": media_us, "upstream_datagrams": fragments, "encoded_bytes": bytes,
            "receivers": [a.stats(4), b.stats(5)]
        })
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut opts = Options::parse();
    if opts.worker {
        return worker(opts).await;
    }
    opts.fail_at.get_or_insert(opts.frames / 2);
    run(opts).await
}
