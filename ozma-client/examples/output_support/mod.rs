// SPDX-License-Identifier: AGPL-3.0-only

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::Args;
use openh264::{decoder::Decoder, formats::YUVSource};
use ozma_client::{
    ClientEvent, NativeClientConfig, NativeSessionClient, NodeApiClient, VideoAssembler,
};
use ozma_protocol::{ChannelKind, SessionOffer};

#[derive(Args)]
pub struct SourceArgs {
    /// Session offer JSON file.
    #[arg(long)]
    offer: PathBuf,
    /// Node API URL for certificate discovery.
    #[arg(long)]
    node: String,
    /// Receive scene overlays as well as video.
    #[arg(long)]
    scene: bool,
}

const MAX_OFFER_BYTES: u64 = 1024 * 1024;

fn rgba_buffer_len(width: usize, height: usize) -> Result<usize> {
    height
        .checked_mul(width)
        .and_then(|pixels| pixels.checked_mul(4))
        .context("decoded video dimensions overflow RGBA buffer size")
}

fn read_offer_file(path: &Path) -> Result<Vec<u8>> {
    let mut file =
        File::open(path).with_context(|| format!("opening session offer {}", path.display()))?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_OFFER_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading session offer {}", path.display()))?;
    if bytes.len() as u64 > MAX_OFFER_BYTES {
        bail!("session offer exceeds {MAX_OFFER_BYTES} bytes");
    }
    // Ensure a file that grows after the bounded read is still rejected.
    let end = file.seek(SeekFrom::End(0)).unwrap_or(0);
    if end > MAX_OFFER_BYTES {
        bail!("session offer exceeds {MAX_OFFER_BYTES} bytes");
    }
    Ok(bytes)
}

pub async fn connect(args: &SourceArgs) -> Result<NativeSessionClient> {
    let offer: SessionOffer = serde_json::from_slice(&read_offer_file(&args.offer)?)
        .context("reading session offer JSON")?;
    let mut node = NodeApiClient::builder(&args.node);
    if let Ok(token) = std::env::var("OZMA_CONTROLLER_TOKEN") {
        node = node.token(token);
    }
    let node = node.build()?;
    let mut config = NativeClientConfig::new();
    if args.scene {
        config.scene_cache_bytes = Some(4 * 1024 * 1024);
    }
    Ok(NativeSessionClient::connect_with_node_api(&offer, &node, config).await?)
}

/// Consume video and Opus packets. Audio is passed through with its packet
/// metadata intact so an output can mux it into a receiver-native stream.
pub async fn consume_av(
    client: &mut NativeSessionClient,
    mut send: impl FnMut(u32, u32, &[u8], Option<&ozma_protocol::scene::SceneReceiver>) -> Result<()>,
    mut send_audio: impl FnMut(&[u8], u64, u32, u8) -> Result<()>,
) -> Result<()> {
    let mut assembler = VideoAssembler::default();
    let mut decoder = Decoder::new()?;
    let mut rgba = Vec::new();
    let mut dimensions = None;
    let mut last_sequence = None;
    let mut audio_pts = 0u64;

    loop {
        match client.recv_event().await? {
            ClientEvent::Media(packet) if packet.kind == ChannelKind::Audio => {
                let pts = audio_pts;
                audio_pts = audio_pts.saturating_add(20_000);
                send_audio(&packet.payload, pts, 48_000, 2)?;
            }
            ClientEvent::Media(packet) if packet.kind == ChannelKind::Video => {
                let Some(frame) = assembler.push(&packet.payload)? else {
                    continue;
                };
                if frame.track_id != 0 {
                    continue;
                }
                if !frame.keyframe
                    && last_sequence.and_then(|last: u64| last.checked_add(1))
                        != Some(frame.sequence)
                {
                    last_sequence = None;
                    continue;
                }
                let Some(decoded) = decoder.decode(&frame.data)? else {
                    last_sequence = Some(frame.sequence);
                    continue;
                };
                let (width, height) = decoded.dimensions();
                anyhow::ensure!(width <= 4096 && height <= 2160, "output exceeds 4096×2160");
                rgba.resize(rgba_buffer_len(width, height)?, 0);
                decoded.write_rgba8(&mut rgba);
                dimensions = Some((width as u32, height as u32));
                last_sequence = Some(frame.sequence);
            }
            ClientEvent::ScenePresented { .. } => {}
            ClientEvent::Error { error } => return Err(error.into()),
            ClientEvent::Bye { reason } => bail!("node ended session: {reason:?}"),
            ClientEvent::Closed { reason } => bail!("node connection closed: {reason:?}"),
            _ => continue,
        }
        if let Some((width, height)) = dimensions {
            send(width, height, &rgba, client.scene())?;
        }
    }
}

pub fn compose(
    revision: u64,
    width: u32,
    height: u32,
    video: &[u8],
    scene: Option<&ozma_protocol::scene::SceneReceiver>,
) -> Result<ozma_client::frame_output::ComposedFrame> {
    use ozma_client::frame_output::{ComposedFrame, DamageRect};
    let mut rgba = video.to_vec();
    if let Some(scene) = scene {
        ozma_client::scene_render::composite_over_video(scene, width, height, &mut rgba)?;
    }
    ComposedFrame::new(
        revision,
        width,
        height,
        rgba,
        vec![DamageRect::full(width, height)],
    )
    .context("invalid composed frame")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offer_file_rejects_oversized_input() {
        let path = std::env::temp_dir().join(format!(
            "ozma-offer-{}-{}.json",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        std::fs::write(&path, vec![b'x'; (MAX_OFFER_BYTES + 1) as usize]).unwrap();
        let result = read_offer_file(&path);
        let _ = std::fs::remove_file(&path);
        assert!(result.is_err());
    }

    #[test]
    fn rgba_buffer_size_rejects_overflowing_dimensions() {
        assert_eq!(rgba_buffer_len(4096, 2160).unwrap(), 4096 * 2160 * 4);
        assert!(rgba_buffer_len(usize::MAX, usize::MAX).is_err());
    }
}
