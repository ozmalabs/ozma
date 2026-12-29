// SPDX-License-Identifier: AGPL-3.0-only
use crate::{Key, Window};
use bytes::Bytes;
use ozma_client_core::{channel_map_for, ChannelTransport, ClientDriver, ClientEvent};
use ozma_protocol::{
    ChannelKind, Codec, ControlMessage, EndReason, InputEvent, Permission, Session, SessionEvent,
    SessionOffer, SessionState, TransportMode,
};
use ozma_transport::{
    ChannelId, ChannelMap, CloseReason, QuicClient, QuicTransport, SessionTransport, TransportEvent,
};
use std::{
    fs::File,
    io::Read,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::{interval, timeout, MissedTickBehavior},
};

const USAGE: &str = "--kvma --offer FILE --cert FILE [--control]";
const PIXELS: usize = 1280 * 720;
const IO_TIMEOUT: Duration = Duration::from_secs(2);

struct Direct(QuicTransport);

#[async_trait::async_trait(?Send)]
impl ChannelTransport for Direct {
    fn mode(&self) -> TransportMode {
        self.0.mode()
    }
    fn channel_map(&self) -> &ChannelMap {
        self.0.channel_map()
    }
    async fn send(&self, channel: ChannelId, payload: Bytes) -> ozma_protocol::Result<()> {
        self.0.send(channel, payload).await
    }
    async fn recv(&mut self) -> TransportEvent {
        self.0.recv().await
    }
    async fn close_with_reason(&self, reason: CloseReason) -> ozma_protocol::Result<()> {
        self.0.close_with_reason(reason).await
    }
}

fn load(path: &str, private: bool) -> Result<Vec<u8>, String> {
    const LIMIT: u64 = 1024 * 1024;
    let mut data = Vec::new();
    let file = File::open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("Expected a regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if private && meta.permissions().mode() & 0o077 != 0 {
            return Err("Session offer must be private".into());
        }
    }
    file.take(LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("Cannot read KVMA file: {e}"))?;
    if data.is_empty() || data.len() as u64 > LIMIT {
        return Err("Expected a nonempty KVMA file up to 1 MiB".into());
    }
    Ok(data)
}

fn verify(cert: &[u8], fingerprint: Option<&str>) -> Result<(), String> {
    let pin = fingerprint
        .ok_or("Missing QUIC certificate fingerprint")?
        .trim()
        .to_ascii_lowercase();
    let pin = pin
        .strip_prefix("sha256:")
        .unwrap_or(&pin)
        .replace([':', '-'], "");
    if cert.first() != Some(&0x30) || pin != fingerprint_hex(cert) {
        return Err("Expected matching trusted DER certificate".into());
    }
    Ok(())
}

fn fingerprint_hex(cert: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, cert)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn connect(offer: &SessionOffer, cert: &[u8]) -> Result<ClientDriver<Direct>, String> {
    let (desc, addr) = offer
        .transports
        .iter()
        .filter(|d| d.mode == TransportMode::Quic)
        .find_map(|d| {
            let s = d.endpoint.as_deref()?.trim().trim_end_matches('/');
            Some((d, s.strip_prefix("quic://").unwrap_or(s).parse().ok()?))
        })
        .ok_or("Expected a direct QUIC IP:port endpoint")?;
    verify(cert, desc.certificate_fingerprint.as_deref())?;
    let map = channel_map_for(desc).map_err(|e| e.code)?;
    let transport = QuicClient::connect(addr, "localhost", cert, map)
        .await
        .map_err(|e| e.code)?;
    ClientDriver::connect(Direct(transport), offer)
        .await
        .map_err(|e| e.code)
}

fn ready(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Ready | SessionState::Streaming | SessionState::Degraded
    )
}

fn authorize(session: &Session, offer: &SessionOffer, control: bool) -> Result<(), String> {
    // The session manager retains the consent request after approval. State
    // and subsequent consent events determine whether the session is usable.
    if session.id != offer.session_id
        || !ready(session.state)
        || session.error.is_some()
        || !session.permissions.contains(Permission::View)
        || (control && !session.permissions.contains(Permission::Control))
    {
        return Err(
            "KVMA requires a ready, consented session with the requested permissions".into(),
        );
    }
    Ok(())
}

pub fn run(args: &[String], window: &mut Window) -> Result<(), String> {
    let mut args = args.iter().map(String::as_str);
    let (mut offer, mut cert, mut control) = (None, None, false);
    while let Some(arg) = args.next() {
        match arg {
            "--offer" if offer.is_none() => offer = args.next(),
            "--cert" if cert.is_none() => cert = args.next(),
            "--control" if !control => control = true,
            _ => return Err(USAGE.into()),
        }
    }
    let (Some(offer), Some(cert)) = (offer, cert) else {
        return Err(USAGE.into());
    };
    let offer: SessionOffer =
        serde_json::from_slice(&load(offer, true)?).map_err(|_| "Invalid session offer")?;
    let cert = load(cert, false)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let mut tick = interval(Duration::from_millis(16));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let opening = timeout(Duration::from_secs(20),connect(&offer,&cert));
        tokio::pin!(opening);
        let mut client = loop {
            tokio::select! {
                result = &mut opening => break result.map_err(|_|"KVMA connection timed out")??,
                _ = tick.tick() => if matches!(window.poll()?, Some(Key::Back | Key::Quit)) { return Ok(()); }
            }
        };
        let mut sent = false;
        let result = stream(&mut client,window,control,&mut sent).await;
        // Driver::close sends ReleaseAll even for a viewer with a control grant.
        let cleanup = timeout(IO_TIMEOUT,async {
            if client.is_closed() {return Ok(());}
            if sent {return client.close().await;}
            let _ = client.send_control(ControlMessage::Bye {reason:EndReason::ClientDisconnected}).await;
            client.transport().close_with_reason(CloseReason::Normal).await
        }).await;
        result?;
        cleanup.map_err(|_|"KVMA shutdown timed out")?.map_err(|e|e.code)
    })
}

fn key_code(key: Key) -> Option<u32> {
    Some(match key {
        Key::Left => 0x50,
        Key::Right => 0x4f,
        Key::Up => 0x52,
        Key::Down => 0x51,
        Key::Ok => 0x28,
        Key::Next
        | Key::Previous
        | Key::Back
        | Key::Quit
        | Key::Touch(..)
        | Key::PageUp
        | Key::PageDown => return None,
    })
}

fn decoder() -> std::io::Result<tokio::process::Child> {
    Command::new("ffmpeg").args(["-nostdin","-loglevel","error","-threads","1","-filter_threads","1",
        "-probesize","32","-analyzeduration","1","-flags","low_delay","-f","h264","-i","pipe:0",
        "-an","-vf","scale=1280:720:force_original_aspect_ratio=decrease,pad=1280:720:(ow-iw)/2:(oh-ih)/2:black",
        "-vsync","0","-pix_fmt","bgra","-threads","1","-f","rawvideo","pipe:1"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()
}

fn track(client: &ClientDriver<Direct>, control: bool) -> Result<ChannelId, String> {
    let session = client.session().ok_or("Missing KVMA acknowledgement")?;
    authorize(session, client.offer(), control)?;
    ozma_client_core::channels_for_kind(client.channel_map(), ChannelKind::Video)
        .into_iter()
        .find(|id| {
            let track = client
                .channel_map()
                .get(*id)
                .and_then(|d| d.track_id.as_ref());
            session.spec.tracks.is_empty()
                || session.spec.tracks.iter().any(|t| {
                    (Some(&t.track_id) == track
                        || (track.is_none() && session.spec.tracks.len() == 1))
                        && t.format.as_ref().is_none_or(|f| f.codec == Codec::H264)
                })
        })
        .ok_or_else(|| "Missing H.264 video channel".into())
}

async fn stream(
    client: &mut ClientDriver<Direct>,
    window: &mut Window,
    control: bool,
    sent: &mut bool,
) -> Result<(), String> {
    let channel = track(client, control)?;
    let mut child = decoder().map_err(|e| format!("Cannot launch FFmpeg: {e}"))?;
    let result = pump(client, window, control, sent, channel, &mut child).await;
    // Reap before the short-lived runtime goes away. kill_on_drop is a fallback.
    let _ = timeout(IO_TIMEOUT, child.kill()).await;
    result
}

async fn pump(
    client: &mut ClientDriver<Direct>,
    window: &mut Window,
    control: bool,
    sent: &mut bool,
    channel: ChannelId,
    child: &mut tokio::process::Child,
) -> Result<(), String> {
    let mut input = child.stdin.take().ok_or("Missing FFmpeg stdin")?;
    let mut output = child.stdout.take().ok_or("Missing FFmpeg stdout")?;
    let mut raw = vec![0; PIXELS * 4];
    let mut pixels = vec![0; PIXELS];
    let mut filled = 0;
    let mut pending = Bytes::new();
    let mut queued = std::collections::VecDeque::<Bytes>::new();
    let mut need_key = true;
    let mut presented: Option<Instant> = None;
    let mut tick = interval(Duration::from_millis(16));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // Single read/write operations are cancellation-safe. Neither pipe may
    // block reception of consent changes or local exit while the other fills.
    loop {
        tokio::select! {
            _ = tick.tick() => {
                match window.poll()? {
                    Some(Key::Back | Key::Quit) => return Ok(()),
                    Some(key) if control && presented.is_some_and(|t|t.elapsed()<Duration::from_secs(3)) => {
                        if let Some(code) = key_code(key) {
                            *sent = true;
                            for down in [true,false] {
                                let event = InputEvent::Key {code,down,modifiers: Default::default()};
                                timeout(IO_TIMEOUT,client.send_input(&event)).await.map_err(|_|"KVMA input timed out")?.map_err(|e|e.code)?;
                            }
                        }
                    }
                    _ => {}
                }
                tick.reset();
            }
            n = input.write(&pending), if !pending.is_empty() => {
                let n = n.map_err(|e|format!("FFmpeg write: {e}"))?;
                if n==0 {return Err("FFmpeg stopped reading".into());}
                pending = pending.slice(n..);
                if pending.is_empty() {pending = queued.pop_front().unwrap_or_default();}
            }
            n = output.read(&mut raw[filled..]) => {
                let n = n.map_err(|e|format!("FFmpeg read: {e}"))?;
                if n==0 {return Err("FFmpeg stopped decoding".into());}
                filled += n;
                if filled==raw.len() {
                    for (pixel,bgra) in pixels.iter_mut().zip(raw.as_chunks::<4>().0) {
                        *pixel = u32::from_le_bytes(*bgra) | 0xff00_0000;
                    }
                    window.present(&pixels)?;
                    presented = Some(Instant::now());
                    filled = 0;
                }
            }
            event = client.recv() => match event {
                ClientEvent::Media(packet) if packet.is_video() && packet.channel==channel => {
                    if packet.payload.is_empty() || (need_key && !packet.keyframe) {continue;}
                    if queued.len() == 2 {
                        queued.clear();
                        need_key=true;
                        if !packet.keyframe {continue;}
                    }
                    if pending.is_empty() { pending = packet.payload; } else { queued.push_back(packet.payload); }
                    need_key=false;
                }
                ClientEvent::Control(ControlMessage::HelloAck{..}) => {
                    if track(client,control)? != channel {return Err("Video channel changed".into());}
                }
                ClientEvent::Control(ControlMessage::Event{event}) => {
                    if event.session_id()!=&client.offer().session_id {return Err("Unexpected session id".into());}
                    match event {
                        SessionEvent::ConsentRequested{..} | SessionEvent::ConsentDecided{approved:false,..} => return Err("KVMA consent required".into()),
                        SessionEvent::StateChanged{state,..} if !ready(state) => return Err("KVMA session no longer ready".into()),
                        SessionEvent::Ended{..} | SessionEvent::TrackStopped{..} => return Ok(()),
                        SessionEvent::Error{error,..} => return Err(error.code),
                        _ => {}
                    }
                }
                ClientEvent::Closed(_) | ClientEvent::Control(ControlMessage::Bye{..}) => return Ok(()),
                ClientEvent::Error(error) => return Err(error.code),
                _ => {}
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use ozma_protocol::{PermissionSet, SessionSpec};
    use ozma_transport::{
        offer::{SessionOfferBuilder, TransportDescriptorBuilder},
        QuicServer,
    };

    #[tokio::test]
    async fn pinned_loopback_viewer() {
        let server = QuicServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let cert = server.certificate_der();
        assert!(verify(cert, None).is_err());
        assert!(verify(cert, Some(&"00".repeat(32))).is_err());
        let offer = SessionOfferBuilder::new("test")
            .token("synthetic")
            .expires_at(u64::MAX)
            .transport(
                TransportDescriptorBuilder::quic(server.local_addr().unwrap().to_string())
                    .certificate_fingerprint(fingerprint_hex(cert))
                    .build(),
            )
            .build()
            .unwrap();
        let spec = SessionSpec {
            client_id: "test".into(),
            principal: "viewer".into(),
            tracks: vec![],
            audio: Default::default(),
            input: Default::default(),
            privacy: Default::default(),
            transport: Default::default(),
            quality: None,
            ttl_seconds: 60,
        };
        let mut session = Session::new(
            "test",
            spec,
            PermissionSet::from_iter([Permission::View]),
            1,
        );
        session.state = SessionState::PendingConsent;
        assert!(authorize(&session, &offer, false).is_err());
        session.state = SessionState::Streaming;
        assert!(authorize(&session, &offer, true).is_err());
        let peer = async {
            let mut peer = server.accept().await.unwrap();
            assert!(matches!(
                peer.recv().await,
                TransportEvent::Payload {
                    channel: ChannelId::CONTROL,
                    ..
                }
            ));
            let ack = ControlMessage::HelloAck {
                session,
                wire_format: ozma_protocol::WireFormat::Json,
                protocol: None,
                display: None,
            };
            peer.send(ChannelId::CONTROL, serde_json::to_vec(&ack).unwrap().into())
                .await
                .unwrap();
            peer
        };
        timeout(Duration::from_secs(5), async {
            let (driver, _peer) = tokio::join!(connect(&offer, cert), peer);
            let driver = driver.unwrap();
            assert_eq!(track(&driver, false).unwrap(), ChannelId::VIDEO);
            assert!(track(&driver, true).is_err());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg with libx264 and lavfi"]
    async fn synthetic_h264() {
        let sample = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=red:s=160x90",
                "-frames:v",
                "8",
                "-c:v",
                "libx264",
                "-tune",
                "zerolatency",
                "-f",
                "h264",
                "pipe:1",
            ])
            .output()
            .await
            .unwrap();
        assert!(sample.status.success());
        let mut child = decoder().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut frame = vec![0; PIXELS * 4];
        timeout(Duration::from_secs(5), async {
            stdin.write_all(&sample.stdout).await.unwrap();
            stdout.read_exact(&mut frame).await.unwrap();
        })
        .await
        .unwrap();
        assert!(frame[0] < 10 && frame[1] < 10 && frame[2] > 240 && frame[3] == 255);
        child.kill().await.unwrap();
    }
}
