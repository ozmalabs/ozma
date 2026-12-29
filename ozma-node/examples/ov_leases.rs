// SPDX-License-Identifier: AGPL-3.0-only
//! One authenticated controller multiplexes logical viewers to a loopback worker.
//! Rates and compute units are admission estimates, not OS quotas.
use anyhow::{ensure, Context, Result};
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicConfig, QuicServer, QuicTransport, SessionTransport,
    TransportEvent,
};
use ozma_video::{
    distribution::{Failures, Link, Report, Request},
    output_cache::{Error, Grant, Key, OutputCache},
    reservations::{Demand, Error as Admission, Reservations, Resources},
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

const TTL: u64 = 1000;
const PIXELS: u64 = 64 * 64;
const RATE: u64 = PIXELS * 8 * 30;
const OP: &str = "rgb8:64x64:luma77-150-29:v1";
const COST: Resources = Resources {
    compute: 1,
    storage_bytes: PIXELS,
};
const LIMIT: Resources = Resources {
    compute: 2,
    storage_bytes: 2 * PIXELS,
};
fn frame() -> Vec<u8> {
    (0..PIXELS * 3)
        .map(|i| ((i * 73) ^ (i >> 4)) as u8)
        .collect()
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

fn policy() -> Result<Reservations> {
    let mut r = Reservations::default();
    r.set_capacity(1, LIMIT);
    for grant in 1..=3 {
        for site in 1..=4 {
            let links = if site == 1 {
                (2..=4)
                    .map(|to| Link {
                        to,
                        free_bps: 3 * RATE,
                        cost: 1,
                        encrypted: true,
                    })
                    .collect()
            } else {
                vec![]
            };
            ensure!(r.update(Report {
                site,
                grant,
                revision: 1,
                observed_ms: 0,
                expires_ms: 30000,
                ingress_bps: 3 * RATE,
                egress_bps: 3 * RATE,
                publish: site == 1,
                relay: false,
                view: site != 1,
                opaque_forward: false,
                links
            }));
        }
    }
    Ok(r)
}

fn demand(id: u64, now_ms: u64) -> Demand {
    let request = Request {
        source: 1,
        grant: id,
        now_ms,
        max_age_ms: 30000,
        bps: RATE,
        end_to_end: true,
    };
    let mut d = Demand::new(
        id,
        request,
        if id == 1 { &[2, 3] } else { &[4] },
        if id == 1 { TTL } else { 30000 },
    );
    d.source = COST;
    d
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
    let mut cache = OutputCache::new(2, LIMIT.storage_bytes as usize).unwrap();
    let digest = Sha256::digest(frame()).into();
    let domain = |id: u64| -> [u8; 32] {
        Sha256::new()
            .chain_update(nonce)
            .chain_update(id.to_be_bytes())
            .finalize()
            .into()
    };
    let mut pending = None;
    let mut computes = 0;
    let start = Instant::now();
    let now = || start.elapsed().as_millis() as u64;
    loop {
        let msg = read(&mut peer).await?;
        let ms = now();
        r.expire(ms);
        let reply = match msg.as_slice() {
            [0] => break,
            [1, id @ 1..=3] => {
                let d = demand(*id as u64, ms);
                match r.reserve(d, &down) {
                    Ok(()) => vec![1],
                    Err(Admission::Revoked(_)) => vec![2],
                    Err(Admission::Unavailable(_)) => vec![3],
                    e => anyhow::bail!("unexpected admission: {e:?}"),
                }
            }
            // Each candidate fits an empty site. Change just one dimension
            // relative to the second lease and require atomic rejection.
            [2] => {
                let before = r.usage();
                ensure!(before.resources[&1] == COST && before.egress_bps[&1] == 2 * RATE);
                for axis in 0..3 {
                    let mut probe = demand(2, ms);
                    match axis {
                        0 => probe.source.compute += 1,
                        1 => probe.source.storage_bytes += 1,
                        _ => probe.request.bps += 1,
                    }
                    ensure!(
                        r.reserve(probe, &down) == Err(Admission::Unavailable(2))
                            && r.usage() == before
                    );
                }
                vec![3]
            }
            [3, id] => {
                let count = r.revoke(*id as u64);
                vec![count as u8]
            }
            [4] => {
                let usage = r.usage();
                ensure!(usage.resources[&1] == LIMIT && usage.egress_bps[&1] == 3 * RATE);
                vec![1]
            }
            [5] => {
                ensure!(r.usage() == Default::default());
                vec![computes]
            }
            // Execute, prepare only, or dispatch a previously queued ticket.
            [action @ 6..=8, id @ 1..=3, viewer, op, input @ ..] => {
                let (id, viewer) = (*id as u64, *viewer as u64);
                let expected = Key::new(domain(id), digest, OP, "gray8:64x64").unwrap();
                let auth = |v, k: &Key| {
                    (k == &expected && r.permits(id, v, now(), &down)).then_some(Grant {
                        generation: id,
                        domain: domain(id),
                        expires_at: start
                            + Duration::from_millis(if id == 1 { TTL } else { 30000 }),
                    })
                };
                let ticket = if *action == 8 {
                    ensure!(input.is_empty() && *op == 1);
                    Ok(pending.take().context("no queued ticket")?)
                } else {
                    ensure!(input.len() == 3 * PIXELS as usize);
                    let key = Key::new(
                        domain(id),
                        Sha256::digest(input).into(),
                        if *op == 1 { OP } else { "unsupported" },
                        "gray8:64x64",
                    )
                    .unwrap();
                    cache.get_or_compute(viewer, &key, auth, || {
                        computes += 1;
                        Ok(input
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .map(|p| {
                                ((77 * p[0] as u32 + 150 * p[1] as u32 + 29 * p[2] as u32) >> 8)
                                    as u8
                            })
                            .collect())
                    })
                };
                match ticket {
                    Ok(t) if *action == 7 => {
                        ensure!(pending.is_none());
                        pending = Some(t);
                        vec![7]
                    }
                    result => match result.and_then(|t| {
                        cache
                            .dispatch(viewer, &t, auth)
                            .map(|bytes| (t.hit(), bytes))
                    }) {
                        Ok((hit, bytes)) => {
                            let mut out = vec![hit as u8];
                            out.extend_from_slice(&bytes);
                            out
                        }
                        Err(Error::Unauthorized) => vec![255],
                        Err(e) => anyhow::bail!("cache: {e:?}"),
                    },
                }
            }
            _ => anyhow::bail!("invalid command"),
        };
        peer.send(ChannelId::CONTROL, reply.into()).await?;
    }
    Ok(())
}

async fn check(peer: &mut QuicTransport, msg: Vec<u8>, expected: &[u8]) -> Result<()> {
    let command = msg[..msg.len().min(4)].to_vec();
    peer.send(ChannelId::CONTROL, msg.into()).await?;
    let got = read(peer).await?;
    ensure!(
        got == expected,
        "command {command:?}: status {:?}, {} bytes",
        got.first(),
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
    let line = BufReader::new(child.stdout.take().unwrap())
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
    let input = frame();
    let job = |a, id, v, op| {
        let mut m = vec![a, id, v, op];
        m.extend_from_slice(&input);
        m
    };
    let mut exact = vec![0];
    for i in 0..PIXELS as usize {
        let y: u32 = [77, 150, 29]
            .iter()
            .enumerate()
            .map(|(c, w)| w * u32::from(input[3 * i + c]))
            .sum();
        exact.push((y / 256) as u8);
    }
    check(&mut p, job(6, 1, 2, 1), &[255]).await?;
    check(&mut p, vec![1, 1], &[1]).await?;
    check(&mut p, vec![2], &[3]).await?;
    check(&mut p, vec![1, 2], &[1]).await?;
    check(&mut p, vec![4], &[1]).await?;
    check(&mut p, vec![1, 3], &[3]).await?;
    check(&mut p, job(6, 1, 2, 1), &exact).await?;
    exact[0] = 1;
    check(&mut p, job(6, 1, 3, 1), &exact).await?;
    check(&mut p, job(6, 1, 4, 1), &[255]).await?;
    check(&mut p, job(6, 1, 2, 2), &[255]).await?;
    let mut changed = job(6, 1, 2, 1);
    changed[4] ^= 128;
    check(&mut p, changed, &[255]).await?;
    exact[0] = 0;
    check(&mut p, job(6, 2, 4, 1), &exact).await?;
    check(&mut p, job(7, 1, 2, 1), &[7]).await?;
    sleep(Duration::from_millis(TTL + 10)).await;
    check(&mut p, vec![8, 1, 2, 1], &[255]).await?;
    check(&mut p, job(6, 1, 3, 1), &[255]).await?;
    check(&mut p, vec![1, 3], &[1]).await?;
    check(&mut p, job(7, 2, 4, 1), &[7]).await?;
    check(&mut p, vec![3, 2], &[1]).await?;
    check(&mut p, vec![8, 2, 4, 1], &[255]).await?;
    check(&mut p, job(6, 2, 4, 1), &[255]).await?;
    check(&mut p, vec![1, 2], &[2]).await?;
    check(&mut p, job(6, 3, 4, 1), &exact).await?;
    check(&mut p, vec![3, 3], &[1]).await?;
    check(&mut p, vec![5], &[3]).await?;
    p.send(ChannelId::CONTROL, vec![0].into()).await?;
    ensure!(child.wait().await?.success());
    println!(
        "{}",
        json!({
            "fixture":"ov_leases", "controller_pid":std::process::id(), "worker_pid":pid,
            "pinned_quic":addr, "transform":OP,
            "output_sha256":format!("{:x}",Sha256::digest(&exact[1..])),
            "exact":4, "computes":3, "shared_deliveries":1, "isolated_domains":3,
            "lease_ms":TTL, "limits":{
                "compute":LIMIT.compute, "storage_bytes":LIMIT.storage_bytes, "egress_bps":3*RATE
            },
            "atomic_rejections":["compute","storage","egress"],
            "scope_denied":["unleased","viewer","operation","input"],
            "expired_denied":["queued","fresh"],
            "revoked_denied":["queued","fresh","readmission"],
            "capacity_reused":true, "final_reservations":0
        })
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    timeout(Duration::from_secs(20), run()).await?
}
