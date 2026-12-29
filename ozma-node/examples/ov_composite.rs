// SPDX-License-Identifier: AGPL-3.0-only
//! One trusted controller multiplexes logical viewers. The worker pulls one
//! immutable picture per pinned publisher. Rates and snapshot costs are estimates.
use anyhow::{ensure, Context, Result};
use ozma_media::composition::{Compositor, Content, Placement, Surface};
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicConfig, QuicServer, QuicTransport, SessionTransport,
    TransportEvent,
};
use ozma_video::{
    distribution::{Failures, Link, Report, Request},
    reservations::{Demand, Error, Reservations, Resources},
};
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

const SIDE: u32 = 32;
const BYTES: u64 = SIDE as u64 * SIDE as u64 * 4;
const RATE: u64 = BYTES * 8 * 30;
const TTL: u64 = 30_000;
// Two inputs, one shared group and a double-width root.
const LIMIT: Resources = Resources {
    compute: 2,
    storage_bytes: 5 * BYTES,
};
const DENIED: &[u8] = &[255];

async fn read(p: &mut QuicTransport) -> Result<Vec<u8>> {
    match p.recv().await {
        TransportEvent::Payload {
            channel: ChannelId::CONTROL,
            payload,
        } => Ok(payload.to_vec()),
        _ => anyhow::bail!("unexpected transport event"),
    }
}

async fn send(p: &mut QuicTransport, data: impl Into<Vec<u8>>) -> Result<()> {
    p.send(ChannelId::CONTROL, data.into().into()).await?;
    Ok(())
}

async fn accept() -> Result<QuicTransport> {
    let server = QuicServer::bind("127.0.0.1:0".parse()?)?;
    let nonce = rand::random::<[u8; 32]>();
    println!(
        "{}",
        json!([server.local_addr()?, server.certificate_der(), nonce])
    );
    let mut p = server.accept().await?;
    ensure!(read(&mut p).await? == nonce);
    Ok(p)
}

async fn launch(role: &str) -> Result<(Child, QuicTransport, SocketAddr)> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg(role)
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let line = BufReader::new(child.stdout.take().context("child stdout")?)
        .lines()
        .next_line()
        .await?
        .context("missing pin")?;
    let (addr, der, nonce): (SocketAddr, Vec<u8>, Vec<u8>) = serde_json::from_str(&line)?;
    ensure!(addr.ip().is_loopback());
    let mut p = QuicClient::connect_with_config(
        addr,
        "localhost",
        &der,
        QuicConfig::default(),
        ChannelMap::default_session(),
    )
    .await?;
    send(&mut p, nonce).await?;
    Ok((child, p, addr))
}

fn picture(id: u8) -> Vec<u8> {
    (0..SIDE * SIDE)
        .flat_map(|i| {
            let x = (i % SIDE) as u8;
            let y = (i / SIDE) as u8;
            if id == 1 {
                [7 * x, y, 51, 255]
            } else {
                [21, 6 * y, 3 * x, 255]
            }
        })
        .collect()
}

async fn publisher(id: u8) -> Result<()> {
    let mut p = accept().await?;
    ensure!(read(&mut p).await? == [id]);
    send(&mut p, picture(id)).await?;
    ensure!(read(&mut p).await? == [0]);
    Ok(())
}

async fn pull(id: u8) -> Result<(Content, (u32, SocketAddr))> {
    let (mut child, mut p, addr) = launch(if id == 1 { "--base" } else { "--overlay" }).await?;
    let pid = child.id().context("publisher pid")?;
    send(&mut p, [id]).await?;
    let bytes = read(&mut p).await?;
    ensure!(bytes == picture(id));
    send(&mut p, [0]).await?;
    ensure!(child.wait().await?.success());
    let frame = Surface::new(SIDE, SIDE, bytes).map_err(|e| anyhow::anyhow!("surface: {e:?}"))?;
    Ok((Content::Frame(frame), (pid, addr)))
}

// Grants 1 and 2 each allow one publisher -> compositor. Grant 3
// authorizes the fixed graph's output to viewers 4 and 5 only.
fn admit(r: &mut Reservations, ms: u64) -> Result<()> {
    r.set_capacity(3, LIMIT);
    let mut batch = Vec::new();
    for source in 1..=3 {
        let viewers: &[u64] = if source == 3 { &[4, 5] } else { &[3] };
        let bps = if source == 3 { 2 * RATE } else { RATE };
        for site in std::iter::once(source).chain(viewers.iter().copied()) {
            let publish = site == source;
            let links = if publish {
                viewers
                    .iter()
                    .map(|&to| Link {
                        to,
                        free_bps: 4 * RATE,
                        cost: 1,
                        encrypted: true,
                    })
                    .collect()
            } else {
                vec![]
            };
            ensure!(r.update(Report {
                site,
                grant: source,
                revision: 1,
                observed_ms: ms,
                expires_ms: TTL,
                ingress_bps: 4 * RATE,
                egress_bps: 4 * RATE,
                publish,
                relay: false,
                view: !publish,
                opaque_forward: false,
                links
            }));
        }
        let request = Request {
            source,
            grant: source,
            now_ms: ms,
            max_age_ms: TTL,
            bps,
            end_to_end: true,
        };
        let mut d = Demand::new(source, request, viewers, TTL);
        if source == 3 {
            d.source = LIMIT;
        }
        batch.push(d);
    }
    let down = Failures::default();
    for axis in 0..3 {
        let mut probe = batch.clone();
        match axis {
            0 => probe[2].source.compute += 1,
            1 => probe[2].source.storage_bytes += 1,
            _ => probe[2].request.bps += 1,
        }
        ensure!(r.reserve_batch(&probe, &down) == Err(Error::Unavailable(3)));
        ensure!(r.usage() == Default::default());
    }
    ensure!(r.reserve_batch(&batch, &down).is_ok());
    let usage = r.usage();
    ensure!(
        usage.resources[&3] == LIMIT
            && usage.ingress_bps[&3] == 2 * RATE
            && usage.egress_bps[&3] == 4 * RATE
    );
    Ok(())
}

fn allowed(r: &Reservations, viewer: u8, ms: u64) -> bool {
    let down = Failures::default();
    r.permits(1, 3, ms, &down)
        && r.permits(2, 3, ms, &down)
        && r.permits(3, viewer.into(), ms, &down)
}

fn graph(a: &Content, b: &Content, shift: u8) -> [(u64, Content); 4] {
    let layer = |child, x, opacity| Placement {
        child,
        x,
        y: 0,
        opacity,
    };
    let group = |width, layers| Content::Group {
        width,
        height: SIDE,
        layers,
    };
    [
        (1, a.clone()),
        (2, b.clone()),
        (3, group(SIDE, vec![layer(1, 0, 255), layer(2, 8, 128)])),
        (
            4,
            group(
                2 * SIDE,
                vec![
                    layer(3, 0, 255),
                    layer(3, SIDE as i32 + i32::from(shift), 255),
                ],
            ),
        ),
    ]
}

async fn worker() -> Result<()> {
    let mut p = accept().await?;
    let start = Instant::now();
    let now = || start.elapsed().as_millis() as u64;
    let mut r = Reservations::default();
    let mut scene = None;
    let mut pending = None;
    loop {
        let msg = read(&mut p).await?;
        r.expire(now());
        let reply = match msg.as_slice() {
            [0] => {
                ensure!(r.usage() == Default::default() && scene.is_none() && pending.is_none());
                return Ok(());
            }
            [1] => {
                admit(&mut r, now())?;
                ensure!(allowed(&r, 4, now()));
                let ((a, left), (b, right)) = tokio::try_join!(pull(1), pull(2))?;
                scene = Some((a, b, Compositor::new(LIMIT.storage_bytes as usize)));
                serde_json::to_vec(&[left, right])?
            }
            [action @ 2..=3, viewer, 1, 2, shift @ 0..=1] if allowed(&r, *viewer, now()) => {
                let (a, b, c) = scene.as_mut().context("missing scene")?;
                let render = c
                    .render(&graph(a, b, *shift))
                    .map_err(|e| anyhow::anyhow!("render: {e:?}"))?;
                if *action == 3 {
                    ensure!(pending.is_none());
                    pending = Some((*viewer, render.output));
                    vec![3]
                } else {
                    let mut bytes = match render.rebuilt.as_slice() {
                        [3, 4] => vec![2],
                        [4] => vec![1],
                        [] => vec![0],
                        other => anyhow::bail!("unexpected rebuild {other:?}"),
                    };
                    bytes.extend_from_slice(render.output.pixels());
                    if allowed(&r, *viewer, now()) {
                        bytes
                    } else {
                        DENIED.to_vec()
                    }
                }
            }
            [4] => {
                ensure!(r.withdraw(2, 2, 2));
                ensure!(r.tree(2).is_none() && r.tree(1).is_some() && r.tree(3).is_some());
                scene = None;
                vec![4]
            }
            [5] => {
                let (viewer, output) = pending.take().context("missing queued output")?;
                if allowed(&r, viewer, now()) {
                    output.pixels().to_vec()
                } else {
                    DENIED.to_vec()
                }
            }
            [6] => {
                ensure!(r.release(1) && r.release(3) && r.usage() == Default::default());
                vec![6]
            }
            _ => DENIED.to_vec(),
        };
        send(&mut p, reply).await?;
    }
}

// Independent row oracle: overlay starts at column eight, and the shifted
// second copy leaves a transparent strip and clips at the right edge.
fn oracle(shift: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let w = SIDE as usize;
    for y in 0..w {
        let mut row = Vec::new();
        for x in 0..w {
            let base = [7 * x, y, 51];
            if x < 8 {
                row.extend(base.map(|v| v as u8));
            } else {
                for (a, b) in base.into_iter().zip([21, 6 * y, 3 * (x - 8)]) {
                    row.push(((a * 127 + 127) / 255 + (b * 128 + 127) / 255) as u8);
                }
            }
            row.push(255);
        }
        out.extend_from_slice(&row);
        out.resize(out.len() + 4 * shift, 0);
        out.extend_from_slice(&row[..4 * (w - shift)]);
    }
    out
}

async fn check(p: &mut QuicTransport, cmd: &[u8], expected: &[u8]) -> Result<()> {
    send(p, cmd).await?;
    let got = read(p).await?;
    ensure!(
        got == expected,
        "command {cmd:?}: got status {:?}, {} bytes",
        got.first(),
        got.len()
    );
    Ok(())
}

async fn controller() -> Result<()> {
    let (mut child, mut p, addr) = launch("--worker").await?;
    let pid = child.id().context("worker pid")?;
    check(&mut p, &[2, 4, 1, 2, 0], DENIED).await?;
    send(&mut p, [1]).await?;
    let sources: [(u32, SocketAddr); 2] = serde_json::from_slice(&read(&mut p).await?)?;
    ensure!(sources[0].0 != sources[1].0);
    let mut hashes = Vec::new();
    for shift in 0..=1 {
        let pixels = oracle(shift as usize);
        hashes.push(format!("{:x}", Sha256::digest(&pixels)));
        let mut expected = vec![2 - shift];
        expected.extend_from_slice(&pixels);
        check(&mut p, &[2, 4, 1, 2, shift], &expected).await?;
        expected[0] = 0;
        check(&mut p, &[2, 5, 1, 2, shift], &expected).await?;
    }
    for cmd in [
        [2, 6, 1, 2, 1],
        [2, 4, 2, 1, 1],
        [2, 4, 1, 3, 1],
        [2, 4, 1, 2, 2],
    ] {
        check(&mut p, &cmd, DENIED).await?;
    }
    check(&mut p, &[3, 5, 1, 2, 1], &[3]).await?;
    check(&mut p, &[4], &[4]).await?;
    check(&mut p, &[5], DENIED).await?;
    check(&mut p, &[2, 4, 1, 2, 1], DENIED).await?;
    check(&mut p, &[6], &[6]).await?;
    send(&mut p, [0]).await?;
    ensure!(child.wait().await?.success());
    println!(
        "{}",
        json!({
            "fixture":"ov_composite", "controller_pid":std::process::id(), "worker_pid":pid,
            "pinned_quic":addr,"publisher_pids_and_pinned_quic":sources,
            "logical_viewers":[4,5],"format":"premultiplied RGBA8", "size":[2*SIDE,SIDE],
            "output_sha256":hashes,"exact":4,"shared_deliveries":2,"group_rebuilds":[[3,4],[],[4],[]],
            "limits":{"compute":LIMIT.compute,"storage_bytes":LIMIT.storage_bytes,"egress_bps":4*RATE},
            "atomic_rejections":["compute","storage","egress"],
            "scope_denied":["unleased","viewer","source_order","source_id","layout"],
            "withdrawn_source":2,"withdrawal_denied":["queued","fresh"],"final_reservations":0
        })
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    timeout(Duration::from_secs(20), async {
        match std::env::args().nth(1).as_deref() {
            Some("--worker") => worker().await,
            Some("--base") => publisher(1).await,
            Some("--overlay") => publisher(2).await,
            None => controller().await,
            _ => anyhow::bail!("unknown role"),
        }
    })
    .await?
}
