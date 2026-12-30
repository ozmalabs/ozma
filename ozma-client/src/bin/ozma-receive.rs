// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Receive a trusted private `{offer, transport}` handoff from scoped admission.
//! The handoff itself is the trust anchor. Never print its contents or peer errors.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use clap::Parser;
use ozma_client::certificate_fingerprint;
use ozma_client_core::VideoAssembler;
use ozma_decode::{DecodeMeta, H264Decoder, VideoDecoder};
use ozma_playback::{PlaybackError, VideoSink};
use ozma_protocol::scene::{DisplayCapabilities, DisplayProfile};
use ozma_protocol::transport::TransportInfo;
use ozma_protocol::{
    ControlMessage, EndReason, Permission, PermissionSet, SessionOffer, SessionState, WireFormat,
    CURRENT_PROTOCOL_VERSION,
};
use ozma_transport::offer::TransportDescriptorBuilder;
use ozma_transport::{ChannelId, ChannelMap, QuicClient, SessionTransport, TransportEvent};
use serde::Deserialize;
use tokio::time::{timeout, timeout_at, Instant};

#[derive(Parser)]
#[command(about = "Receive view-only video over pinned direct QUIC")]
struct Cli {
    /// Owner-only JSON file from the trusted admission client.
    #[arg(long)]
    handoff: PathBuf,
    /// Show live video until closed or expired (requires --features window).
    /// Without this flag, verify one decoded H.264 frame and exit.
    #[arg(long)]
    window: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Handoff {
    offer: SessionOffer,
    transport: TransportInfo,
}

#[cfg(target_os = "linux")]
fn read_private(path: &Path) -> Result<Vec<u8>> {
    use std::fs::OpenOptions;
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    // Linux UAPI flags differ across architectures. Fail closed elsewhere.
    let flags = if cfg!(any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "riscv64"
    )) {
        0x20000 | 0x800 // O_NOFOLLOW | O_NONBLOCK
    } else if cfg!(any(target_arch = "aarch64", target_arch = "arm")) {
        0x8000 | 0x800
    } else {
        anyhow::bail!("unsupported platform");
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)?;
    let meta = file.metadata()?;
    let status = std::fs::read_to_string("/proc/self/status")?;
    let uid: u32 = status
        .lines()
        .find_map(|s| s.strip_prefix("Uid:"))
        .and_then(|s| s.split_whitespace().nth(1))
        .context("missing effective uid")?
        .parse()?;
    const LIMIT: u64 = 1 << 20;
    ensure!(
        meta.is_file()
            && meta.uid() == uid
            && meta.nlink() == 1
            && matches!(meta.mode() & 0o7777, 0o400 | 0o600)
            && meta.len() <= LIMIT,
        "unsafe handoff"
    );
    let mut data = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= LIMIT, "oversized handoff");
    Ok(data)
}

#[cfg(not(target_os = "linux"))]
fn read_private(_: &Path) -> Result<Vec<u8>> {
    anyhow::bail!("private handoffs require Linux")
}

fn remaining(expires_at: u64) -> Result<Duration> {
    Duration::from_millis(expires_at)
        .checked_sub(UNIX_EPOCH.elapsed()?)
        .filter(|d| !d.is_zero())
        .context("expired handoff")
}

fn parse(data: &[u8]) -> Result<(SessionOffer, SocketAddr, Vec<u8>)> {
    let Handoff { offer, transport } =
        serde_json::from_slice(data).map_err(|_| anyhow::anyhow!("invalid handoff JSON"))?;
    remaining(offer.expires_at)?;
    let addr: SocketAddr = transport
        .endpoint
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid endpoint"))?;
    ensure!(
        addr.port() != 0 && !addr.ip().is_unspecified() && !addr.ip().is_multicast(),
        "invalid endpoint"
    );
    let der = STANDARD
        .decode(transport.certificate_der_base64)
        .map_err(|_| anyhow::anyhow!("invalid certificate"))?;
    ensure!(
        !der.is_empty() && certificate_fingerprint(&der) == transport.fingerprint,
        "invalid pin"
    );
    // Match the scoped issuer's entire descriptor, including ALPN, channels and absence of relay paths.
    let expected = TransportDescriptorBuilder::quic(transport.endpoint)
        .certificate_fingerprint(transport.fingerprint)
        .build();
    ensure!(
        offer.transports == [expected]
            && offer.candidates.is_empty()
            && !offer.session_id.as_str().trim().is_empty()
            && !offer.token.trim().is_empty(),
        "invalid direct offer"
    );
    Ok((offer, addr, der))
}

async fn send(client: &dyn SessionTransport, msg: ControlMessage) -> Result<()> {
    timeout(
        WAIT,
        client.send(ChannelId::CONTROL, serde_json::to_vec(&msg)?.into()),
    )
    .await
    .context("control timeout")?
    .map_err(|_| anyhow::anyhow!("control send failed"))
}

const WAIT: Duration = Duration::from_secs(10);

async fn receive(
    client: &mut dyn SessionTransport,
    offer: SessionOffer,
    mut window: Option<Box<dyn VideoSink>>,
) -> Result<()> {
    let mut decoder = H264Decoder::new().map_err(|_| anyhow::anyhow!("decoder unavailable"))?;
    let mut assembler = VideoAssembler::default();
    remaining(offer.expires_at)?;
    send(
        client,
        ControlMessage::Hello {
            session_id: offer.session_id.clone(),
            token: offer.token,
            wire_formats: vec![WireFormat::Json],
            protocol: Some(CURRENT_PROTOCOL_VERSION),
            display: Some(DisplayCapabilities::default()),
        },
    )
    .await?;
    let mut accepted = false;
    let mut decoded = false;
    let mut deadline = Instant::now() + WAIT;
    loop {
        ensure!(Instant::now() < deadline, "video stalled");
        if window.as_ref().is_some_and(|sink| !sink.is_open()) {
            break;
        }
        match timeout_at(deadline, client.recv())
            .await
            .context("video stalled")?
        {
            TransportEvent::Payload {
                channel: ChannelId::CONTROL,
                payload,
            } => {
                match serde_json::from_slice(&payload)
                    .map_err(|_| anyhow::anyhow!("invalid response"))?
                {
                    ControlMessage::HelloAck {
                        session,
                        display: Some(DisplayProfile::Video),
                        wire_format: WireFormat::Json,
                        protocol: Some(CURRENT_PROTOCOL_VERSION),
                    } if !accepted
                        && session.id == offer.session_id
                        && session.state == SessionState::Streaming
                        && session.permissions == PermissionSet::from_iter([Permission::View])
                        && session.spec.required_permissions() == session.permissions =>
                    {
                        accepted = true;
                        send(client, ControlMessage::KeyframeRequest { track: None }).await?;
                    }
                    ControlMessage::HelloAck { .. } | ControlMessage::Error { .. } => {
                        anyhow::bail!("view denied")
                    }
                    ControlMessage::Bye { .. } => break,
                    _ => {}
                }
            }
            TransportEvent::Datagram {
                channel: ChannelId::VIDEO,
                payload,
            } if accepted => {
                let Some(frame) = assembler
                    .push(&payload)
                    .map_err(|_| anyhow::anyhow!("invalid video"))?
                else {
                    continue;
                };
                if !decoded && !frame.keyframe {
                    continue;
                }
                let meta = DecodeMeta::new(0, frame.sequence, frame.keyframe);
                let Some(picture) = decoder
                    .decode(&frame.data, meta)
                    .await
                    .map_err(|_| anyhow::anyhow!("decode failed"))?
                else {
                    continue;
                };
                ensure!(picture.width > 0 && picture.height > 0, "empty frame");
                if !decoded {
                    println!(
                        "Decoded view-only video: {}x{}",
                        picture.width, picture.height
                    );
                }
                decoded = true;
                deadline = Instant::now() + WAIT;
                let Some(sink) = window.as_mut() else { break };
                match sink.present(&picture) {
                    Ok(()) | Err(PlaybackError::Busy { .. }) => (),
                    Err(_) if !sink.is_open() => break,
                    Err(_) => anyhow::bail!("display failed"),
                }
            }
            TransportEvent::Closed { .. } => break,
            TransportEvent::Error { .. } => anyhow::bail!("transport failed"),
            _ => {}
        }
    }
    ensure!(decoded, "no decoded video");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let data = zeroize::Zeroizing::new(
        read_private(&cli.handoff)
            .map_err(|_| anyhow::anyhow!("expected private Linux handoff (0400 or 0600)"))?,
    );
    let (offer, addr, der) = parse(&data)?;
    drop(data);
    let window: Option<Box<dyn VideoSink>> = if cli.window {
        #[cfg(feature = "window")]
        {
            Some(Box::new(
                ozma_playback::WindowVideoSink::new("Ozma view only", 1280, 720)
                    .map_err(|_| anyhow::anyhow!("window unavailable"))?,
            ))
        }
        #[cfg(not(feature = "window"))]
        anyhow::bail!("rebuild with --features window");
    } else {
        None
    };
    let mut client = timeout(
        WAIT.min(remaining(offer.expires_at)?),
        QuicClient::connect(addr, "localhost", der, ChannelMap::default_session()),
    )
    .await
    .context("connection timeout")?
    .map_err(|_| anyhow::anyhow!("pinned QUIC connection failed"))?;
    let lifetime = remaining(offer.expires_at).unwrap_or_default();
    let result = tokio::select! {
        res = timeout(lifetime, receive(&mut client, offer, window)) =>
            res.unwrap_or_else(|_| Err(anyhow::anyhow!("handoff expired"))),
        _ = tokio::signal::ctrl_c() => Ok(()),
    };
    let _ = timeout(Duration::from_secs(1), async {
        send(
            &client,
            ControlMessage::Bye {
                reason: EndReason::ClientDisconnected,
            },
        )
        .await?;
        while !matches!(client.recv().await, TransportEvent::Closed { .. }) {}
        Ok::<_, anyhow::Error>(())
    })
    .await;
    let _ = client.close().await;
    result
}
