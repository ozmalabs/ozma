// SPDX-License-Identifier: AGPL-3.0-only
//! Bounded source, relay and presentation stages. Keep CPU frames inside
//! libavcodec workers; pass only encoded bytes across process boundaries.
use super::*;
use tokio::sync::mpsc;

const PERIOD: Duration = Duration::from_nanos(16_666_667);
#[derive(Clone)]
struct Picture {
    tick: u32,
    start: Instant,
    ticket: Ticket,
    data: Bytes,
}

struct Sink {
    decoder: Worker,
    link: Link,
    prior: Option<Ticket>,
}
impl Sink {
    async fn open(c: &Config, route: Route) -> Result<Self> {
        let (decoder, link) = tokio::try_join!(
            Worker::start(
                "verify",
                if route == Route::Forward {
                    "h264"
                } else {
                    "hevc"
                },
                c
            ),
            Link::open()
        )?;
        Ok(Self {
            decoder,
            link,
            prior: None,
        })
    }
    async fn show(&mut self, p: &Picture) -> Result<u8> {
        let (received, data) = timeout(
            Duration::from_secs(3),
            self.link.transfer(p.ticket, &p.data),
        )
        .await
        .context("downstream transfer timeout")??;
        ensure!(
            received == p.ticket
                && (received.refresh
                    || self
                        .prior
                        .is_some_and(|old| old.revision == received.revision
                            && old.route == received.route
                            && old.sequence.checked_add(1) == Some(received.sequence))),
            "missing predecessor"
        );
        let mut frame = p.tick.to_be_bytes().to_vec();
        frame.extend(data);
        let result = self
            .decoder
            .frame(&frame, received.refresh)
            .await
            .context("viewer decode")?;
        ensure!(result.len() == 1);
        let accepted = result[0]
            <= if received.route == Route::Forward {
                0
            } else {
                48
            };
        ensure!(
            timeout(Duration::from_secs(3), self.link.ack(received, accepted))
                .await
                .context("confirmation timeout")??,
            "quality gate failed at {}: {}",
            p.tick,
            result[0]
        );
        self.prior = Some(received);
        Ok(result[0])
    }
}

#[derive(Debug)]
struct Report {
    bytes: usize,
    peak: u8,
    p95: u128,
    overruns: usize,
    skipped: usize,
    elapsed: Duration,
}

async fn trial(c: &Config, route: Route, repair: bool) -> Result<Report> {
    let (mut source, mut upstream, mut a, mut b) = tokio::try_join!(
        Worker::start("source", "h264", c),
        Link::open(),
        Sink::open(c, route),
        Sink::open(c, route)
    )?;
    let mut relay = if route == Route::Transcode {
        Some(Worker::start("relay", "hevc", c).await?)
    } else {
        None
    };
    let (tx, mut rx) = mpsc::channel::<Picture>(1);
    let (delivered, mut incoming) = mpsc::channel::<Picture>(1);
    let start = Instant::now();
    let capture = async move {
        let mut slot = 0;
        let mut skipped = 0;
        for i in 0..c.frames {
            let permit = tx.reserve().await?;
            let fresh = (start.elapsed().as_nanos() / PERIOD.as_nanos()) as u32;
            skipped += fresh.saturating_sub(slot) as usize;
            slot = slot.max(fresh);
            let due = start + PERIOD * slot;
            slot += 1;
            tokio::time::sleep_until(due.into()).await;
            let begin = Instant::now();
            let data = source
                .frame(&(i as u32).to_be_bytes(), i == 0)
                .await
                .context("AVC source")?;
            let ticket = Ticket {
                sequence: i as u64 + 1,
                revision: 1,
                route: Route::Forward,
                refresh: i == 0,
            };
            let (got, data) = timeout(Duration::from_secs(3), upstream.transfer(ticket, &data))
                .await
                .context("upstream transfer timeout")??;
            ensure!(ticket == got);
            permit.send(Picture {
                tick: i as u32,
                ticket,
                start: begin,
                data: data.into(),
            });
        }
        drop(tx);
        source.stop().await?;
        Ok::<_, anyhow::Error>(skipped)
    };
    let transform = async move {
        let mut bytes = 0;
        while let Some(mut p) = rx.recv().await {
            bytes += p.data.len();
            if let Some(worker) = relay.as_mut() {
                p.data = worker
                    .frame(&p.data, p.ticket.refresh)
                    .await
                    .context("relay transcode")?
                    .into();
                p.ticket.route = Route::Transcode;
            }
            delivered
                .send(p)
                .await
                .map_err(|_| anyhow::anyhow!("viewer stopped"))?;
        }
        drop(delivered);
        if let Some(w) = relay {
            w.stop().await?;
        }
        Ok::<_, anyhow::Error>(bytes)
    };
    let playback = async move {
        let mut durations = vec![];
        let mut peak = 0;
        let mut down = 0;
        let mut cached = None::<Picture>;
        let mut recovered = 0;
        while let Some(p) = incoming.recv().await {
            down += 2 * p.data.len();
            if repair && p.tick as usize == c.frames / 2 {
                // Inject a missed access unit before transmission to B. Its
                // previous decoder state remains live. A receives it once.
                peak = peak.max(a.show(&p).await?);
                cached = Some(p);
                continue;
            }
            let (ea, eb) = tokio::try_join!(a.show(&p), async {
                if let Some(missing) = cached.take() {
                    ensure!(missing.ticket.sequence + 1 == p.ticket.sequence);
                    peak = peak.max(b.show(&missing).await?);
                    durations.push(missing.start.elapsed());
                    recovered += 1;
                }
                b.show(&p).await
            })?;
            peak = peak.max(ea).max(eb);
            durations.push(p.start.elapsed());
        }
        let elapsed = start.elapsed();
        ensure!(durations.len() == c.frames && recovered == usize::from(repair));
        tokio::try_join!(a.decoder.stop(), b.decoder.stop())?;
        durations.sort_unstable();
        Ok::<_, anyhow::Error>((down, durations, peak, elapsed))
    };
    let (skipped, up, (down, durations, peak, elapsed)) =
        tokio::try_join!(capture, transform, playback)?;
    let report = Report {
        bytes: up + down,
        peak,
        p95: durations[c.frames * 95 / 100].as_micros(),
        overruns: durations.iter().filter(|&&d| d > PERIOD).count(),
        skipped,
        elapsed,
    };
    println!("{route:?} repair={repair} up={up} down={down} total={} max_error={} p95_us={} over_budget={} skipped_slots={} elapsed_ms={} fps={:.2}",report.bytes,report.peak,report.p95,report.overruns,report.skipped,report.elapsed.as_millis(),(c.frames-1) as f64/report.elapsed.as_secs_f64());
    Ok(report)
}

fn prefer_conversion(forward: &Report, converted: &Report, refresh: usize) -> bool {
    converted.peak <= 48
        && converted.p95 <= PERIOD.as_micros()
        && converted.skipped == 0
        && converted
            .bytes
            .checked_add(refresh)
            .is_some_and(|cost| cost < forward.bytes)
}

pub(super) async fn compare(c: &Config) -> Result<()> {
    let refresh = qualify(c).await?;
    let first = trial(c, Route::Forward, false).await?;
    let second = trial(c, Route::Transcode, false).await?;
    // Estimate one extra upstream AVC refresh and two downstream copies.
    let chosen = if prefer_conversion(&first, &second, refresh) {
        Route::Transcode
    } else {
        Route::Forward
    };
    println!("replay selection {chosen:?}, AVC restart reserve {refresh} B");
    trial(c, chosen, true).await?;
    Ok(())
}

// Check both worker roles against an independent Rust oracle before timing.
async fn qualify(c: &Config) -> Result<usize> {
    let (mut source, mut avc, mut relay, mut hevc, mut verify) = tokio::try_join!(
        Worker::start("source", "h264", c),
        Worker::start("decode", "h264", c),
        Worker::start("relay", "hevc", c),
        Worker::start("decode", "hevc", c),
        Worker::start("verify", "hevc", c)
    )?;
    let mut refresh = 0;
    for tick in [0u32, 1, 11] {
        let key = tick == 0;
        let raw = c.source(tick as usize);
        let packet = source
            .frame(&tick.to_be_bytes(), key)
            .await
            .context("qualification encode")?;
        if key {
            refresh = 3 * packet.len();
        }
        let decoded = avc.frame(&packet, key).await?;
        ensure!(decoded == raw, "fixture generator disagrees with Rust");
        let coded = relay.frame(&packet, key).await?;
        let actual = hevc.frame(&coded, key).await?;
        ensure!(actual.len() == raw.len());
        let peak = actual
            .iter()
            .zip(raw)
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap();
        let mut input = tick.to_be_bytes().to_vec();
        input.extend(coded);
        ensure!(
            verify.frame(&input, key).await? == [peak],
            "native verification differs from Rust"
        );
    }
    tokio::try_join!(
        source.stop(),
        avc.stop(),
        relay.stop(),
        hevc.stop(),
        verify.stop()
    )?;
    Ok(refresh)
}

#[test]
fn refresh_and_latency_can_reverse_a_byte_saving() {
    let mut a = Report {
        bytes: 100,
        peak: 0,
        p95: 100,
        overruns: 0,
        skipped: 0,
        elapsed: Duration::ZERO,
    };
    let mut b = Report { bytes: 75, ..a };
    assert!(prefer_conversion(&a, &b, 24));
    assert!(!prefer_conversion(&a, &b, 25));
    b.p95 = 17000;
    assert!(!prefer_conversion(&a, &b, 0));
    a.bytes = usize::MAX;
    b.p95 = 1;
    assert!(!prefer_conversion(&a, &b, usize::MAX));
}
