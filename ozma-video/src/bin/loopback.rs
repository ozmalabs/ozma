// SPDX-License-Identifier: AGPL-3.0-only
//! Private loopback only. Direct playback by default; explicit comparison modes.
use anyhow::{ensure, Context, Result};
use bytes::{BufMut, Bytes, BytesMut};
use ozma_media::video_plan::Format;
use ozma_transport::{
    quic::{QuicClient, QuicServer, QuicTransport},
    ChannelId, ChannelMap, SessionTransport, TransportEvent,
};
use ozma_video::{Compiler, Route, Ticket};
use std::{
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    time::timeout,
};
#[path = "loopback/stream.rs"]
mod stream;

const MAX: usize = 8 * 1024 * 1024;
const CHUNK: usize = 60000;
struct Worker(Child);
impl Worker {
    async fn start(mode: &str, codec: &str, c: &Config) -> Result<Self> {
        let mut w = Self(
            Command::new(&c.provider)
                .args([mode, codec, &c.width.to_string(), &c.height.to_string()])
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?,
        );
        ensure!(
            timeout(Duration::from_secs(5), w.read()).await?? == b"ok",
            "provider unavailable"
        );
        Ok(w)
    }
    async fn read(&mut self) -> Result<Vec<u8>> {
        let pipe = self.0.stdout.as_mut().unwrap();
        let size = pipe.read_u32().await? as usize;
        ensure!((1..=MAX).contains(&size));
        let mut data = vec![0; size];
        pipe.read_exact(&mut data).await?;
        Ok(data)
    }
    async fn frame(&mut self, pixels: &[u8], reset: bool) -> Result<Vec<u8>> {
        timeout(Duration::from_secs(2), self.exchange(pixels, reset)).await?
    }
    async fn exchange(&mut self, pixels: &[u8], reset: bool) -> Result<Vec<u8>> {
        let pipe = self.0.stdin.as_mut().unwrap();
        pipe.write_u8(reset.into()).await?;
        pipe.write_u32(pixels.len() as u32).await?;
        pipe.write_all(pixels).await?;
        self.read().await
    }
    async fn stop(mut self) -> Result<()> {
        drop(self.0.stdin.take());
        ensure!(self.0.wait().await?.success());
        Ok(())
    }
}

struct Config {
    provider: String,
    width: usize,
    height: usize,
    frames: usize,
}
impl Config {
    fn source(&self, t: usize) -> Vec<u8> {
        let mut yuv = vec![128; self.width * self.height * 3 / 2];
        for (i, v) in yuv[..self.width * self.height].iter_mut().enumerate() {
            let x = i % self.width;
            let y = i / self.width;
            *v = if (x + t * 3) % self.width < 32 && y % 128 < 64 {
                230
            } else {
                (20 + ((x / 4 + y / 4 + t) % 176)) as u8
            };
        }
        yuv
    }
}

struct Link {
    tx: QuicTransport,
    rx: Option<QuicTransport>,
    accepting: Option<tokio::task::JoinHandle<Result<QuicTransport>>>,
    _server: std::sync::Arc<QuicServer>,
}
impl Drop for Link {
    fn drop(&mut self) {
        if let Some(task) = self.accepting.take() {
            task.abort();
        }
    }
}
impl Link {
    async fn open() -> Result<Self> {
        let server = std::sync::Arc::new(QuicServer::bind("127.0.0.1:0".parse()?)?);
        let listener = server.clone();
        let addr = server.local_addr()?;
        // accept() needs the client's first control write. Use the real
        // picture descriptor to open the stream instead of a greeting.
        let accepting =
            tokio::spawn(async move { Ok::<_, anyhow::Error>(listener.accept().await?) });
        let tx = match QuicClient::connect(
            addr,
            "localhost",
            server.certificate_der(),
            ChannelMap::default_session(),
        )
        .await
        {
            Ok(tx) => tx,
            Err(e) => {
                accepting.abort();
                return Err(e.into());
            }
        };
        Ok(Self {
            tx,
            rx: None,
            accepting: Some(accepting),
            _server: server,
        })
    }
    async fn transfer(&mut self, t: Ticket, packet: &[u8]) -> Result<(Ticket, Vec<u8>)> {
        ensure!(!packet.is_empty() && packet.len() <= MAX);
        let mut head = BytesMut::new();
        head.extend_from_slice(b"OV10");
        head.put_u64(t.sequence);
        head.put_u64(t.revision);
        head.put_u8(u8::from(t.route == Route::Transcode));
        head.put_u8(t.refresh.into());
        head.put_u32(packet.len() as u32);
        let tx = &mut self.tx;
        let receiver = &mut self.rx;
        let accepting = &mut self.accepting;
        let send = async {
            tx.send(ChannelId::CONTROL, head.freeze()).await?;
            for b in packet.chunks(CHUNK) {
                tx.send(ChannelId::BULK, Bytes::copy_from_slice(b)).await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let receive = async {
            if receiver.is_none() {
                *receiver = Some(accepting.as_mut().context("missing listener")?.await??);
                accepting.take();
            }
            let rx = receiver.as_mut().context("missing receiver")?;
            let h = recv(rx, ChannelId::CONTROL).await?;
            ensure!(h.len() == 26 && &h[..4] == b"OV10" && h[20] <= 1 && h[21] <= 1);
            let ticket = Ticket {
                sequence: u64::from_be_bytes(h[4..12].try_into()?),
                revision: u64::from_be_bytes(h[12..20].try_into()?),
                route: if h[20] == 0 {
                    Route::Forward
                } else {
                    Route::Transcode
                },
                refresh: h[21] == 1,
            };
            let n = u32::from_be_bytes(h[22..].try_into()?) as usize;
            ensure!((1..=MAX).contains(&n));
            let mut bytes = Vec::with_capacity(n);
            while bytes.len() < n {
                let part = recv(rx, ChannelId::BULK).await?;
                ensure!(!part.is_empty() && part.len() <= n - bytes.len());
                bytes.extend(part);
            }
            Ok::<_, anyhow::Error>((ticket, bytes))
        };
        Ok(tokio::try_join!(send, receive)?.1)
    }
    async fn ack(&mut self, t: Ticket, ok: bool) -> Result<bool> {
        let mut msg = BytesMut::new();
        msg.put_u64(t.sequence);
        msg.put_u64(t.revision);
        msg.put_u8(ok.into());
        self.rx
            .as_ref()
            .context("no picture received")?
            .send(ChannelId::CONTROL, msg.freeze())
            .await?;
        let reply = recv(&mut self.tx, ChannelId::CONTROL).await?;
        ensure!(
            reply.len() == 17
                && reply[..8] == t.sequence.to_be_bytes()
                && reply[8..16] == t.revision.to_be_bytes()
                && reply[16] <= 1
        );
        Ok(reply[16] == 1)
    }
}
async fn recv(rx: &mut QuicTransport, ch: ChannelId) -> Result<Bytes> {
    match rx.recv().await {
        TransportEvent::Payload { channel, payload } if channel == ch => Ok(payload),
        other => anyhow::bail!("unexpected event: {other:?}"),
    }
}

struct Viewer {
    link: Link,
    avc: Worker,
    hevc: Worker,
    last: Option<Ticket>,
}
impl Viewer {
    async fn new(c: &Config) -> Result<Self> {
        let (link, avc, hevc) = tokio::try_join!(
            Link::open(),
            Worker::start("decode", "h264", c),
            Worker::start("decode", "hevc", c)
        )?;
        Ok(Self {
            link,
            avc,
            hevc,
            last: None,
        })
    }
    async fn present(&mut self, t: Ticket, data: &[u8], reference: &[u8]) -> Result<(bool, u8)> {
        let (got, packet) = self.link.transfer(t, data).await?;
        let valid = if got.refresh {
            self.last
                .is_none_or(|p| p.sequence < got.sequence && p.revision < got.revision)
        } else {
            self.last.is_some_and(|p| {
                p.sequence.checked_add(1) == Some(got.sequence)
                    && p.revision == got.revision
                    && p.route == got.route
            })
        };
        if !valid {
            return Ok((self.link.ack(got, false).await?, 0));
        }
        let decoder = match got.route {
            Route::Forward => &mut self.avc,
            Route::Transcode => &mut self.hevc,
        };
        let decoded = decoder.frame(&packet, got.refresh).await?;
        ensure!(decoded.len() == reference.len());
        let error = decoded
            .iter()
            .zip(reference)
            .map(|(x, y)| x.abs_diff(*y))
            .max()
            .unwrap();
        if error > if got.route == Route::Forward { 0 } else { 48 } {
            return Ok((self.link.ack(got, false).await?, error));
        }
        self.last = Some(got);
        Ok((self.link.ack(got, true).await?, error))
    }
    async fn stop(self) -> Result<()> {
        tokio::try_join!(self.avc.stop(), self.hevc.stop())?;
        Ok(())
    }
}

async fn run(c: &Config, adaptive: bool, guard: bool) -> Result<()> {
    let (mut source, mut upstream, mut a, mut b) = tokio::try_join!(
        Worker::start("encode", "h264", c),
        Link::open(),
        Viewer::new(c),
        Viewer::new(c)
    )?;
    let mut relay = Worker::start("decode", "h264", c).await?;
    let mut encoder = if adaptive {
        Some(Worker::start("encode", "hevc", c).await?)
    } else {
        None
    };
    let mut graph = Compiler::default();
    let mut force = true;
    let mut last = None;
    let mut rate = 0;
    let mut degraded = false;
    let mut rejected_peak = 0;
    let mut target = MAX;
    let mut dropped = 0;
    let mut upstream_keys = 0;
    let (mut up, mut down, mut refreshes, mut retries, mut encodes, mut peak) = (0, 0, 0, 0, 0, 0);
    let mut times = vec![];
    let mut planning = 0;
    let mut missed = 0;
    let mut late = 0;
    let start = Instant::now();
    let mut clock = 0usize;
    for i in 0..c.frames {
        let newest = (start.elapsed().as_secs_f64() * 60.) as usize;
        dropped += newest.saturating_sub(clock);
        clock = clock.max(newest);
        let due = start + Duration::from_secs_f64(clock as f64 / 60.);
        tokio::time::sleep_until(due.into()).await;
        let begin = Instant::now();
        // Render the same sequence in both runs; discard stale pacing slots.
        let raw = c.source(i);
        clock += 1;
        let section = i * 4 / c.frames;
        if section == 3 {
            if let Some(worker) = encoder.take() {
                worker.stop().await?;
            }
        }
        // A constrained downstream link is simulated during the middle half.
        // Its target is based on prior AVC observations; the HEVC provider
        // is withdrawn in the final quarter. Keep one upstream decoder warm.
        if i == c.frames.div_ceil(4) {
            target = rate / 2;
        }
        if adaptive && i == c.frames / 2 {
            b.last = None;
        }
        for attempt in 0..2 {
            let available = encoder.is_some() && !degraded && (rate > target || last == Some(true));
            let key = force || last != Some(available);
            let upstream_key = i == 0 || (!available && key);
            upstream_keys += usize::from(upstream_key);
            let avc = source.frame(&raw, upstream_key).await?;
            up += avc.len();
            let (header, input) = upstream
                .transfer(
                    Ticket {
                        sequence: (2 * i + attempt + 1) as u64,
                        revision: 1,
                        refresh: upstream_key,
                        route: Route::Forward,
                    },
                    &avc,
                )
                .await?;
            ensure!(
                header.route == Route::Forward
                    && header.sequence == (2 * i + attempt + 1) as u64
                    && header.refresh == upstream_key
            );
            rate = if rate == 0 {
                input.len()
            } else {
                (7 * rate + input.len()) / 8
            };
            let pixels = if adaptive && !degraded && section != 3 {
                relay.frame(&input, header.refresh).await?
            } else {
                vec![]
            };
            let hevc = if available {
                encodes += 1;
                Some(
                    encoder
                        .as_mut()
                        .context("HEVC unavailable")?
                        .frame(&pixels, key)
                        .await?,
                )
            } else {
                None
            };
            let before = Instant::now();
            let accepts: &[_] = if available {
                &[Format::Hevc]
            } else {
                &[Format::Avc]
            };
            let ticket = graph
                .prepare(
                    accepts,
                    input.len(),
                    hevc.as_ref().map(Vec::len),
                    target,
                    MAX,
                )
                .context("no route")?;
            planning += before.elapsed().as_nanos();
            ensure!(ticket.refresh == key);
            if key {
                refreshes += 1;
            }
            let packet = hevc.as_ref().unwrap_or(&input);
            down += 2 * packet.len();
            let (x, y) = tokio::try_join!(
                a.present(ticket, packet, &raw),
                b.present(ticket, packet, &raw)
            )?;
            force = !(x.0 && y.0);
            last = Some(available);
            if force {
                rejected_peak =
                    rejected_peak
                        .max(if x.0 { 0 } else { x.1 })
                        .max(if y.0 { 0 } else { y.1 });
                if rejected_peak > 48 {
                    degraded = true;
                }
            } else {
                peak = peak.max(x.1).max(y.1);
            }
            ensure!(graph.finish(ticket, !force));
            if !force {
                break;
            }
            retries += 1;
        }
        ensure!(!force);
        times.push(begin.elapsed().as_micros());
        let slow = begin.elapsed() > Duration::from_secs_f64(1. / 60.);
        missed += usize::from(slow);
        late = if slow && last == Some(true) {
            late + 1
        } else {
            0
        };
        if guard && late >= 3 {
            degraded = true;
        }
    }
    times.sort_unstable();
    println!("adaptive={adaptive} {}x{} frames={} AVC_up={up} downstream_two={down} relay_encodes={encodes} refreshes={refreshes} retries={retries} max_error={peak} p50_us={} p95_us={} over_16ms={missed} plan_ns/frame={}",c.width,c.height,c.frames,times[c.frames/2],times[c.frames*95/100],planning/c.frames as u128);
    println!("guard={guard} degraded={degraded} upstream_keys={upstream_keys} pacing_slots_skipped={dropped} rejected_peak={rejected_peak} elapsed_ms={}",start.elapsed().as_millis());
    if adaptive {
        ensure!(encodes > 0);
    }
    tokio::try_join!(source.stop(), relay.stop(), a.stop(), b.stop())?;
    Ok(())
}

// The synthetic session has a fixed grant and a known lossless AVC profile.
// No capability probe, trial encodes, retained pixels or ACK before playback.
async fn direct(c: &Config, restart: bool) -> Result<()> {
    let start = Instant::now();
    let mut revision = 1;
    let mut request = start;
    let mut next = start;
    let period = Duration::from_nanos(16_666_667);
    let mut last = None;
    let source = async {
        let mut worker = Worker::start("source", "h264", c).await?;
        let first = worker.frame(&0u32.to_be_bytes(), true).await?;
        Ok::<_, anyhow::Error>((worker, first))
    };
    let ((mut encoder, first), mut upstream, mut downstream, mut decoder) = tokio::try_join!(
        source,
        Link::open(),
        Link::open(),
        Worker::start("verify", "h264", c)
    )?;
    let mut initial = Some(first);
    for i in 0..c.frames {
        let refresh = i == 0 || (restart && i == c.frames / 2);
        if refresh && i != 0 {
            revision += 1;
            request = Instant::now();
        }
        if !refresh && next > Instant::now() {
            tokio::time::sleep_until(next.into()).await;
        }
        next = Instant::now() + period;
        let tick = (i as u32).to_be_bytes();
        let packet = match initial.take() {
            Some(data) => data,
            None => encoder.frame(&tick, refresh).await?,
        };
        let ticket = Ticket {
            sequence: i as u64 + 1,
            revision,
            route: Route::Forward,
            refresh,
        };
        let (header, data) = upstream.transfer(ticket, &packet).await?;
        ensure!(header == ticket);
        let (got, received) = downstream.transfer(header, &data).await?;
        ensure!(got == ticket && (refresh || last == Some((got.revision, got.sequence - 1))));
        let mut input = tick.to_vec();
        input.extend(received);
        ensure!(
            decoder.frame(&input, refresh).await? == [0],
            "lossless verification failed"
        );
        last = Some((got.revision, got.sequence));
        if refresh {
            println!(
                "{} first_verified_us={} bytes={} sequence={}",
                if i == 0 { "cold" } else { "warm" },
                request.elapsed().as_micros(),
                packet.len(),
                got.sequence
            );
        }
    }
    tokio::try_join!(encoder.stop(), decoder.stop())?;
    println!(
        "verified={} application_handshakes=0 picture_acks=0",
        c.frames
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let c = Config {
        provider: args.next().context("provider path")?,
        width: args.next().unwrap_or("320".into()).parse()?,
        height: args.next().unwrap_or("180".into()).parse()?,
        frames: args.next().unwrap_or("120".into()).parse()?,
    };
    ensure!(
        (12..=216000).contains(&c.frames)
            && (64..=1920).contains(&c.width)
            && (64..=1080).contains(&c.height)
    );
    match args.next().as_deref() {
        mode @ (None | Some("direct" | "startup")) => {
            return timeout(
                Duration::from_secs(c.frames as u64 + 10),
                direct(&c, mode == Some("startup")),
            )
            .await?
        }
        Some("pipeline") => {
            return timeout(
                Duration::from_secs(c.frames as u64 + 30),
                stream::compare(&c),
            )
            .await?
        }
        Some("serial") => {}
        _ => anyhow::bail!("expected direct, startup, pipeline or serial"),
    }
    for (mode, guard) in [(false, false), (true, false), (true, true)] {
        timeout(
            Duration::from_secs(c.frames as u64 + 10),
            run(&c, mode, guard),
        )
        .await??;
    }
    Ok(())
}
