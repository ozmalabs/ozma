// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! One-shot synthetic I420 correction trial over pinned reliable QUIC.
use anyhow::{ensure, Result};
use ozma_decode::{DecodeMeta, H264Decoder};
use ozma_encode::registry::AvcProvider;
use ozma_media::{Encoder, Frame, FrameFormat, PixelFormat};
use ozma_protocol::{Codec, MediaFormat};
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicConfig, QuicServer, QuicTransport, SessionTransport,
    TransportEvent,
};
use ozma_video::correction::{apply_i420, encode_i420};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    net::SocketAddr,
    time::{Duration, Instant},
};

const W: usize = 1920;
const H: usize = 1080;
const COUNT: u64 = 72;
const CAP: usize = 512 * 1024;
type Offer = (SocketAddr, Vec<u8>, [u8; 32]);

fn pattern(seq: u64) -> [Vec<u8>; 3] {
    let x = seq as usize * 23 % (W - 160);
    std::array::from_fn(|i| {
        let scale = if i == 0 { 1 } else { 2 };
        let mut line = vec![[50, 90, 170][i]; W / scale];
        line[x / scale..(x + 159) / scale].fill([198, 181, 76][i]);
        let mut plane = line.repeat(H / scale);
        for row in (100 + seq as usize) / scale..(164 + seq as usize) / scale {
            let start = (row * W + 1630) / scale;
            plane[start..start + 64 / scale].fill([115, 63, 199][i]);
        }
        plane
    })
}
fn limits(seq: u64) -> [u8; 3] {
    if seq < COUNT / 2 {
        [0; 3]
    } else {
        [12, 6, 6]
    }
}
async fn read(peer: &mut QuicTransport) -> Result<Vec<u8>> {
    match peer.recv().await {
        TransportEvent::Payload {
            channel: ChannelId::CONTROL,
            payload,
        } if payload.len() <= CAP + 45 => Ok(payload.to_vec()),
        _ => anyhow::bail!("invalid delivery or disconnect"),
    }
}
fn digest(planes: [&[u8]; 3]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for p in planes {
        hash.update(p);
    }
    hash.finalize().into()
}
async fn publish(bind: SocketAddr) -> Result<()> {
    ensure!(
        bind.ip().is_loopback() || matches!(bind.ip(),std::net::IpAddr::V4(ip) if ip.is_private())
    );
    let format = FrameFormat::new(PixelFormat::Nv12, W as u32, H as u32);
    let mut encoder = AvcProvider::Software.build(
        format,
        MediaFormat::new(Codec::H264, W as u32, H as u32, 60, 3000),
    )?;
    let mut decoder = H264Decoder::new()?;
    let server = QuicServer::bind(bind)?;
    let nonce = rand::random::<[u8; 32]>();
    println!(
        "{}",
        json!([server.local_addr()?, server.certificate_der(), nonce])
    );
    std::io::stdout().flush()?;
    let mut peer = server.accept().await?;
    ensure!(read(&mut peer).await? == nonce, "invalid fixture grant");
    let start = Instant::now();
    let mut rows = Vec::new();
    for seq in 0..COUNT {
        let [y, u, v] = pattern(seq);
        let mut nv = y.clone();
        nv.reserve(u.len() * 2);
        for (&a, &b) in u.iter().zip(&v) {
            nv.extend_from_slice(&[a, b]);
        }
        if seq > 0 && seq % 18 == 0 {
            encoder.request_keyframe().await?;
        }
        let unit = encoder
            .encode(Frame::with_data(format, seq * 16667, seq, false, nv)?)
            .await?;
        let key = unit.is_keyframe();
        if key {
            decoder = H264Decoder::new()?;
        }
        let mut pic = decoder
            .decode_low_delay(unit.data(), DecodeMeta::new(0, seq, key))
            .await?
            .yuv;
        let t = Instant::now();
        let repair = encode_i420(
            [&y, &u, &v],
            [&pic.y, &pic.u, &pic.v],
            W,
            limits(seq),
            CAP.saturating_sub(unit.data().len()),
        )
        .map_err(|e| anyhow::anyhow!("encode {e:?}"))?
        .ok_or_else(|| anyhow::anyhow!("over budget"))?;
        let cost = t.elapsed().as_micros();
        apply_i420([&mut pic.y, &mut pic.u, &mut pic.v], W, &repair)
            .map_err(|e| anyhow::anyhow!("apply {e:?}"))?;
        ensure!(unit.data().len() + repair.len() <= CAP);
        let mut packet = seq.to_be_bytes().to_vec();
        packet.push(u8::from(key));
        packet.extend_from_slice(&(unit.data().len() as u32).to_be_bytes());
        packet.extend_from_slice(&digest([&pic.y, &pic.u, &pic.v]));
        packet.extend_from_slice(unit.data());
        packet.extend_from_slice(&repair);
        peer.send(ChannelId::CONTROL, packet.into()).await?;
        rows.push(json!([seq, key, unit.data().len(), repair.len(), cost]));
    }
    let report = read(&mut peer).await?;
    let viewer: serde_json::Value = serde_json::from_slice(&report)?;
    ensure!(viewer.as_array().is_some_and(|a| a.len() == COUNT as usize));
    println!(
        "{}",
        json!({"sender":rows,"viewer":viewer,"elapsed_us":start.elapsed().as_micros()})
    );
    peer.close().await?;
    Ok(())
}
async fn receive() -> Result<()> {
    let (addr, der, nonce): Offer = serde_json::from_reader(std::io::stdin().lock())?;
    let mut peer = QuicClient::connect_with_config(
        addr,
        "localhost",
        &der,
        QuicConfig::default(),
        ChannelMap::default_session(),
    )
    .await?;
    peer.send(ChannelId::CONTROL, nonce.to_vec().into()).await?;
    let start = Instant::now();
    let mut decoder = H264Decoder::new()?;
    let mut rows = Vec::new();
    for seq in 0..COUNT {
        let packet = read(&mut peer).await?;
        ensure!(packet.len() > 45 && packet[..8] == seq.to_be_bytes() && packet[8] <= 1);
        let key = packet[8] == 1;
        ensure!(key || seq % 18 != 0);
        let end = 45 + u32::from_be_bytes(packet[9..13].try_into()?) as usize;
        ensure!(end > 45 && end <= packet.len());
        if key {
            decoder = H264Decoder::new()?;
        }
        let mut pic = decoder
            .decode_low_delay(&packet[45..end], DecodeMeta::new(0, seq, key))
            .await?
            .yuv;
        let t = Instant::now();
        apply_i420([&mut pic.y, &mut pic.u, &mut pic.v], W, &packet[end..])
            .map_err(|e| anyhow::anyhow!("invalid correction {e:?}"))?;
        let cost = t.elapsed().as_micros();
        let ready = start.elapsed().as_micros();
        let planes = [&pic.y[..], &pic.u[..], &pic.v[..]];
        ensure!(digest(planes) == packet[13..45]);
        let expected = pattern(seq);
        let mut errors = [0; 3];
        for i in 0..3 {
            ensure!(planes[i].len() == expected[i].len());
            errors[i] = planes[i]
                .iter()
                .zip(&expected[i])
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            ensure!(errors[i] <= limits(seq)[i]);
        }
        rows.push(json!([seq, errors, cost, ready]));
    }
    peer.send(ChannelId::CONTROL, serde_json::to_vec(&rows)?.into())
        .await?;
    ensure!(matches!(peer.recv().await, TransportEvent::Closed { .. }));
    Ok(())
}
#[tokio::main]
async fn main() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(45), async {
        match std::env::args().nth(1) {
            Some(addr) => publish(addr.parse()?).await,
            None => receive().await,
        }
    })
    .await?
}
