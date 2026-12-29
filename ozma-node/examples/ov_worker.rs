// SPDX-License-Identifier: AGPL-3.0-only
//! Independent pinned loopback worker, with fixture-owned session policy.
use anyhow::{ensure, Context, Result};
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicConfig, QuicServer, QuicTransport, SessionTransport,
    TransportEvent,
};
use ozma_video::{
    hybrid::{choose_fanout, Fanout, Limits, Measurement},
    output_cache::{Error, Grant, Key, OutputCache},
    temporal::{self, Authority, Reference},
};
use sha2::{Digest, Sha256};
use std::{
    net::SocketAddr,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::timeout,
};
const SIZE: usize = 64 * 64 * 4;
async fn read(peer: &mut QuicTransport) -> Result<Vec<u8>> {
    match peer.recv().await {
        TransportEvent::Payload {
            channel: ChannelId::CONTROL,
            payload,
        } => Ok(payload.to_vec()),
        _ => anyhow::bail!("worker disconnected"),
    }
}
fn reference(data: &[u8], seq: u64) -> Reference<'_> {
    Reference {
        epoch: 1,
        revision: 1,
        sequence: seq,
        width: 64,
        height: 64,
        rgba: data,
    }
}
fn grant(seq: u64) -> Authority {
    Authority {
        epoch: 1,
        revision: 1,
        allowed: true,
        confirmed: Some(seq),
        next: seq + 1,
    }
}
async fn serve() -> Result<()> {
    let listener = QuicServer::bind("127.0.0.1:0".parse()?)?;
    let nonce = rand::random::<[u8; 32]>();
    println!(
        "{}",
        serde_json::json!([listener.local_addr()?, listener.certificate_der(), nonce])
    );
    let mut peer = listener.accept().await?;
    ensure!(read(&mut peer).await? == nonce, "unauthorized controller");
    let domain = Sha256::digest(nonce).into();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut cache = OutputCache::new(8, 256 * 1024).unwrap();
    let mut revoked = false;
    // Keep one confirmed picture and its verified incoming operation. A
    // compatible viewer can consume that operation without another encode.
    let mut current = Vec::new();
    let mut incoming = Vec::new();
    let mut ingest_us = 0;
    let mut position = 0u64;
    let mut base_hash = [0u8; 32];
    let mut current_hash = [0u8; 32];
    let mut delivered = [0u64; 2];
    loop {
        let input = read(&mut peer).await?;
        if input == [0] {
            break;
        }
        if input == [3] {
            revoked = true;
            continue;
        }
        ensure!(Instant::now() < deadline && input.len() >= 9);
        let viewer = input[0] as u64;
        let seq = u64::from_be_bytes(input[1..9].try_into()?);
        ensure!((1..=1000).contains(&seq));
        if viewer == 4 || viewer == 5 {
            ensure!(seq == position + 1);
            let start = Instant::now();
            let next = if viewer == 4 {
                ensure!(input.len() == 9 + SIZE);
                input[9..].to_vec()
            } else {
                ensure!(position > 0);
                temporal::decode(reference(&current, position), grant(position), &input[9..])
                    .map_err(|e| anyhow::anyhow!("invalid upstream operation: {e:?}"))?
            };
            current = next;
            incoming.clear();
            if viewer == 5 {
                incoming.extend_from_slice(&input[9..]);
            }
            base_hash = current_hash;
            current_hash = Sha256::digest(&current).into();
            position = seq;
            ingest_us = start.elapsed().as_micros() as u64;
            continue;
        }
        ensure!((1..=2).contains(&viewer) && input.len() == 41);
        if revoked && viewer == 2 {
            peer.send(ChannelId::CONTROL, vec![255].into()).await?;
            continue;
        }
        let last = &mut delivered[viewer as usize - 1];
        ensure!(seq == position && seq > *last);
        let confirmed =
            !incoming.is_empty() && seq > 1 && *last == seq - 1 && input[9..] == base_hash;
        let digest = Sha256::new()
            .chain_update(seq.to_be_bytes())
            .chain_update(base_hash)
            .chain_update(current_hash)
            .chain_update(&incoming)
            .finalize();
        let key = Key::new(
            domain,
            digest.into(),
            if confirmed {
                "motion32:v1:epoch1:rev1"
            } else {
                "seed:v1:epoch1:rev1"
            },
            "rgba8:64x64",
        )
        .unwrap();
        let auth = |v: u64, k: &Key| {
            (k.domain() == domain && (v == 1 || (v == 2 && !revoked))).then_some(Grant {
                domain,
                generation: 1,
                expires_at: deadline,
            })
        };
        let ticket = cache.get_or_compute(viewer, &key, auth, || {
            let new = &current;
            if !confirmed {
                let mut seed = vec![0];
                seed.extend(new);
                return Ok(seed);
            }
            let raw = Measurement {
                bytes: SIZE as u64,
                encode_us: ingest_us,
                decode_us: 0,
                max_error: 0,
                compatible: true,
                reference_confirmed: true,
            };
            let delta = Measurement {
                bytes: incoming.len() as u64,
                // Same native implementation on this fixture's two ends.
                decode_us: ingest_us,
                ..raw
            };
            let limits = Limits {
                max_error: 0,
                bytes: SIZE as u64,
                latency_us: 33333,
                link_bps: 100_000_000,
            };
            let mode = limits.choose(&[raw, delta]).ok_or(Error::Compute)?;
            let mut answer = vec![mode as u8];
            answer.extend_from_slice(if mode == 0 { new } else { &incoming });
            Ok(answer)
        });
        let response = match ticket {
            Ok(t) => {
                let mut r = vec![t.hit() as u8];
                r.extend_from_slice(&cache.dispatch(viewer, &t, auth).unwrap());
                r
            }
            Err(Error::Unauthorized) => vec![255],
            Err(e) => anyhow::bail!("compute failed: {e:?}"),
        };
        peer.send(ChannelId::CONTROL, response.into()).await?;
        *last = seq;
    }
    Ok(())
}
async fn run() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--worker") {
        return serve().await;
    }
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--worker")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let line = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .next_line()
        .await?
        .context("missing pin")?;
    let (addr, der, nonce): (SocketAddr, Vec<u8>, Vec<u8>) = serde_json::from_str(&line)?;
    ensure!(addr.ip().is_loopback());
    let mut peer = QuicClient::connect_with_config(
        addr,
        "localhost",
        &der,
        QuicConfig::default(),
        ChannelMap::default_session(),
    )
    .await?;
    let mut ingress = nonce.len();
    peer.send(ChannelId::CONTROL, nonce.into()).await?;
    let mut old: Vec<u8> = (0..SIZE).map(|i| ((i * 73) ^ (i >> 5)) as u8).collect();
    let (mut hits, mut motion, mut denied, mut bytes) = (0, 0, 0, 0);
    let mut viewers = [Vec::new(), Vec::new()];
    let mut egress = 0;
    let mut seeds = 0;
    let mut upstream_deltas = 0;
    let mut export = std::env::var_os("OV_MOTION_EXPORT")
        .map(std::fs::File::create_new)
        .transpose()?;
    for seq in 1u64..=33 {
        if seq == 26 {
            peer.send(ChannelId::CONTROL, vec![3].into()).await?;
            ingress += 1;
        }
        let mut new = old.clone();
        new.rotate_left(4 * 64);
        new[0] = seq as u8;
        if seq == 12 {
            viewers[1].clear();
        }
        let started = Instant::now();
        let delta = if seq == 1 {
            None
        } else {
            temporal::encode(reference(&old, seq - 1), grant(seq - 1), &new, SIZE - 1).unwrap()
        };
        let delta = if let Some(packet) = delta {
            // Budget the upload once and every authorized response, including
            // the per-viewer reference report and framing overhead.
            let n = if seq < 26 { 2 } else { 1 };
            let raw = Measurement {
                bytes: SIZE as u64 + 43,
                encode_us: 0,
                decode_us: 0,
                max_error: 0,
                compatible: true,
                reference_confirmed: true,
            };
            let predicted = Measurement {
                bytes: packet.len() as u64 + 43,
                ..raw
            };
            let outputs: Vec<_> = viewers[..n]
                .iter()
                .map(|v| (if *v == old { predicted } else { raw }, 100_000_000))
                .collect();
            let raw_outputs = vec![(raw, 100_000_000); n];
            let full = Fanout {
                upload: Measurement {
                    bytes: SIZE as u64 + 9,
                    ..raw
                },
                upload_bps: 100_000_000,
                outputs: &raw_outputs,
                queue_us: 0,
                memory: SIZE as u64 * 2,
                authorized: true,
            };
            let motion_route = Fanout {
                upload: Measurement {
                    bytes: packet.len() as u64 + 9,
                    encode_us: started.elapsed().as_micros() as u64,
                    ..raw
                },
                outputs: &outputs,
                ..full
            };
            match choose_fanout(&[full, motion_route], n, 0, 65536, 33333, 65536)
                .context("no admissible fanout")?
            {
                1 => Some(packet),
                _ => None,
            }
        } else {
            None
        };
        let mut upload = vec![if delta.is_some() {
            upstream_deltas += 1;
            5
        } else {
            4
        }];
        upload.extend(seq.to_be_bytes());
        upload.extend(delta.as_ref().unwrap_or(&new));
        ingress += upload.len();
        peer.send(ChannelId::CONTROL, upload.into()).await?;
        for viewer in [1, 2] {
            let history = &mut viewers[viewer as usize - 1];
            let mut input = vec![viewer];
            input.extend(seq.to_be_bytes());
            input.extend(Sha256::digest(&*history));
            ingress += input.len();
            peer.send(ChannelId::CONTROL, input.into()).await?;
            let out = read(&mut peer).await?;
            egress += out.len();
            if viewer == 2 && seq >= 26 {
                ensure!(out == [255]);
                denied += 1;
                continue;
            }
            ensure!(
                out.len() > 2 && out[0] == u8::from(viewer == 2 && (seq != 12 || delta.is_none()))
            );
            hits += out[0] as usize;
            bytes += out.len() - 2;
            let result = if out[1] == 1 {
                motion += 1;
                temporal::decode(reference(history, seq - 1), grant(seq - 1), &out[2..]).unwrap()
            } else {
                seeds += 1;
                out[2..].to_vec()
            };
            ensure!(new == result);
            if let Some(file) = export.as_mut().filter(|_| viewer == 1) {
                use std::io::Write;
                file.write_all(&((out.len() - 1) as u32).to_be_bytes())?;
                file.write_all(&Sha256::digest(&result))?;
                file.write_all(&out[1..])?;
            }
            *history = result;
        }
        old = new;
    }
    peer.send(ChannelId::CONTROL, vec![0].into()).await?;
    ingress += 1;
    ensure!(child.wait().await?.success() && hits == 24 && denied == 8 && motion > 0 && seeds >= 3);
    println!(
        "{}",
        serde_json::json!({"prepared_outputs":58-hits,"exact":58,"cache_hits":hits,"denied":denied,"motion_forwarded":motion,"response_bytes":bytes,"ingress":ingress,"egress":egress,"seeds":seeds,"upstream_deltas":upstream_deltas,"total_application_bytes":ingress+egress})
    );
    Ok(())
}
#[tokio::main]
async fn main() -> Result<()> {
    timeout(Duration::from_secs(35), run()).await?
}
