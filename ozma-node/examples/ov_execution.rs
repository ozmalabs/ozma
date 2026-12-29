// SPDX-License-Identifier: AGPL-3.0-only
//! Two-process synthetic AVC qualification. Requires FFmpeg with GPU 0 NVENC
//! and libx264. Capacity is an admission estimate for one job and its output.
#[path = "ov_execution/codec.rs"]
mod codec;

use anyhow::{ensure, Context, Result};
use codec::{synthetic, Attempt};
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
    process::Command,
    time::{sleep, timeout},
};

const LIMIT: Resources = Resources {
    compute: 1,
    storage_bytes: 65536,
};
const RATE: u64 = 2_000_000;
const TTL: u64 = 1500;
const HORIZON: u64 = 60000;
const MISSING_GPU: u32 = 999;

fn policy() -> Result<Reservations> {
    let mut r = Reservations::default();
    r.set_capacity(1, LIMIT);
    for grant in 1..=4 {
        for site in 1..=2 {
            let links = if site == 1 {
                vec![Link {
                    to: 2,
                    free_bps: RATE * 2,
                    cost: 1,
                    encrypted: true,
                }]
            } else {
                vec![]
            };
            ensure!(r.update(Report {
                site,
                grant,
                revision: 1,
                observed_ms: 0,
                expires_ms: HORIZON,
                ingress_bps: RATE * 2,
                egress_bps: RATE * 2,
                publish: site == 1,
                relay: false,
                view: site == 2,
                opaque_forward: false,
                links
            }));
        }
    }
    Ok(r)
}

async fn read(peer: &mut QuicTransport) -> Result<Vec<u8>> {
    match peer.recv().await {
        TransportEvent::Payload {
            channel: ChannelId::CONTROL,
            payload,
        } => Ok(payload.to_vec()),
        _ => anyhow::bail!("unexpected transport event"),
    }
}

async fn worker() -> Result<()> {
    let server = QuicServer::bind("127.0.0.1:0".parse()?)?;
    let nonce = rand::random::<[u8; 32]>();
    println!(
        "{}",
        json!([server.local_addr()?, server.certificate_der(), nonce])
    );
    let mut peer = server.accept().await?;
    ensure!(read(&mut peer).await? == nonce);
    let mut r = policy()?;
    let down = Failures::default();
    let start = Instant::now();
    let now = || start.elapsed().as_millis() as u64;
    let mut queued = None;
    loop {
        let msg = read(&mut peer).await?;
        if msg == [0] {
            ensure!(r.usage() == Default::default() && queued.is_none());
            return Ok(());
        }
        let [cmd, grant @ 1..=4, rest @ ..] = msg.as_slice() else {
            anyhow::bail!("invalid command")
        };
        let id = u64::from(*grant);
        let ms = now();
        r.expire(ms);
        let permits = || r.permits(id, 2, now(), &down);
        let reply = match cmd {
            1 if queued.is_none() => {
                let request = Request {
                    source: 1,
                    grant: id,
                    now_ms: ms,
                    max_age_ms: HORIZON,
                    bps: RATE,
                    end_to_end: true,
                };
                let mut d =
                    Demand::new(id, request, &[2], if id == 4 { ms + TTL } else { HORIZON });
                d.source = LIMIT;
                let before = r.usage();
                match r.reserve(d, &down) {
                    Ok(()) => {
                        ensure!(
                            r.usage().resources[&1] == LIMIT && r.usage().egress_bps[&1] == RATE
                        );
                        b"reserved".to_vec()
                    }
                    Err(Error::Unavailable(_)) => {
                        ensure!(r.usage() == before);
                        b"unavailable".to_vec()
                    }
                    other => anyhow::bail!("admission: {other:?}"),
                }
            }
            2 if permits() && rest == synthetic(*grant % 2) && queued.is_none() => {
                // Worker-owned immutable policy; requests cannot select a device
                // or enable fallback. Grant 4 is explicitly software-only.
                let gpu = match id {
                    1 => Some(0),
                    2 | 3 => Some(MISSING_GPU),
                    _ => None,
                };
                let (first, mut data) = codec::encode(rest, gpu).await?;
                let mut attempts = vec![first];
                if data.is_empty() && id == 3 && permits() {
                    let (fallback, output) = codec::encode(rest, None).await?;
                    attempts.push(fallback);
                    data = output;
                }
                if !data.is_empty() && permits() {
                    queued = Some((id, data));
                }
                serde_json::to_vec(&attempts)?
            }
            3 => match queued.take() {
                Some((owner, data)) if owner == id && permits() => data,
                _ => b"denied".to_vec(),
            },
            4 => {
                ensure!(r.withdraw(id, 1, 2) && r.usage() == Default::default());
                b"withdrawn".to_vec()
            }
            5 => {
                ensure!(r.usage() == Default::default());
                b"free".to_vec()
            }
            6 if permits() && queued.as_ref().is_some_and(|(owner, _)| *owner == id) => {
                b"queued".to_vec()
            }
            _ => b"denied".to_vec(),
        };
        peer.send(ChannelId::CONTROL, reply.into()).await?;
    }
}

async fn rpc(p: &mut QuicTransport, cmd: u8, id: u8) -> Result<Vec<u8>> {
    let mut msg = vec![cmd, id];
    if cmd == 2 {
        msg.extend(synthetic(id % 2));
    }
    p.send(ChannelId::CONTROL, msg.into()).await?;
    read(p).await
}

async fn check(p: &mut QuicTransport, cmd: u8, id: u8, expected: &[u8]) -> Result<()> {
    let got = rpc(p, cmd, id).await?;
    ensure!(
        got == expected,
        "unexpected response to {cmd}/{id}: {} bytes",
        got.len()
    );
    Ok(())
}

async fn run() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--worker") {
        return worker().await;
    }
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--worker")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let pid = child.id().context("worker pid")?;
    let line = BufReader::new(child.stdout.take().context("worker stdout")?)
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
    p.send(ChannelId::CONTROL, nonce.into()).await?;
    check(&mut p, 2, 1, b"denied").await?;
    let mut cases = vec![];
    for id in 1..=4 {
        check(&mut p, 1, id, b"reserved").await?;
        if id == 1 {
            check(&mut p, 1, 2, b"unavailable").await?;
        }
        let attempts: Vec<Attempt> = serde_json::from_slice(&rpc(&mut p, 2, id).await?)?;
        let mut case = json!({"grant":id, "attempts":attempts, "fallback_permitted":id == 3});
        ensure!(attempts.len() == if id == 3 { 2 } else { 1 }, "{case}");
        if matches!(id, 2 | 3) {
            ensure!(attempts[0].gpu == Some(MISSING_GPU) && attempts[0].error.is_some());
        }
        if id == 2 {
            check(&mut p, 3, id, b"denied").await?;
        } else {
            let last = attempts.last().context("missing attempt")?;
            ensure!(
                last.error.is_none() && last.gpu == (id == 1).then_some(0),
                "{case}"
            );
            let data = rpc(&mut p, 3, id).await?;
            let input = synthetic(id % 2);
            let mae = codec::validate(&data, &input).await?;
            case["decoded"] = json!({"bytes":data.len(), "sha256":format!("{:x}", Sha256::digest(&data)), "mae_yuv":mae});
        }
        if id == 1 || id == 4 {
            let repeat: Vec<Attempt> = serde_json::from_slice(&rpc(&mut p, 2, id).await?)?;
            ensure!(repeat.len() == 1 && repeat[0].error.is_none());
            case["queued_attempt"] = json!(repeat[0]);
            check(&mut p, 6, id, b"queued").await?;
        }
        if id == 4 {
            sleep(Duration::from_millis(TTL + 10)).await;
        } else {
            check(&mut p, 4, id, b"withdrawn").await?;
        }
        check(&mut p, 3, id, b"denied").await?;
        check(&mut p, 2, id, b"denied").await?;
        check(&mut p, 5, id, b"free").await?;
        cases.push(case);
    }
    p.send(ChannelId::CONTROL, vec![0].into()).await?;
    ensure!(child.wait().await?.success());
    println!(
        "{}",
        json!({"fixture":"ov_execution", "controller_pid":std::process::id(), "worker_pid":pid,
        "pinned_quic":addr, "input":"synthetic I420 256x144", "decoder":"OpenH264", "cases":cases,
        "overbooking_denied":true, "unleased_denied":true, "withdrawal_denied":["queued","fresh"],
        "expiry_ms":TTL, "expiry_denied":["queued","fresh"], "final_reservations":0})
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    timeout(Duration::from_secs(60), run()).await?
}
