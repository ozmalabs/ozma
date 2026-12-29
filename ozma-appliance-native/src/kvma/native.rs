// SPDX-License-Identifier: AGPL-3.0-only
use crate::{Key, Window};
use ozma_client::{ClientEvent, NativeSessionClient, VideoAssembler};
use ozma_decode::{AudioDecoder, DecodeMeta, DecodedVideoFrame, H264Decoder, VideoDecoder};
use ozma_playback::AudioSink;
use ozma_protocol::{
    ChannelKind, InputEvent, Permission, PermissionSet, SessionEvent, SessionOffer, SessionState,
};
use std::{fs::File, io::Read, time::Duration};
use tokio::time::{interval, timeout, MissedTickBehavior};

const USAGE: &str = "--kvma --offer FILE --cert FILE [--control [--pointer]] [--audio]";
const W: usize = 1280;
const H: usize = 720;
const BLACK: u32 = 0xff000000;

struct Options<'a> {
    offer: &'a str,
    cert: &'a str,
    control: bool,
    pointer: bool,
    audio: bool,
}

impl<'a> Options<'a> {
    fn parse(args: &'a [String]) -> Result<Self, String> {
        let mut args = args.iter().map(String::as_str);
        let (mut offer, mut cert) = (None, None);
        let (mut control, mut audio) = (false, false);
        let mut pointer = false;
        while let Some(flag) = args.next() {
            match flag {
                "--offer" if offer.is_none() => offer = args.next(),
                "--cert" if cert.is_none() => cert = args.next(),
                "--control" if !control => control = true,
                "--pointer" if !pointer => pointer = true,
                "--audio" if !audio => audio = true,
                _ => return Err(USAGE.into()),
            }
        }
        if pointer && !control {
            return Err(USAGE.into());
        }
        Ok(Self {
            offer: offer.ok_or(USAGE)?,
            cert: cert.ok_or(USAGE)?,
            control,
            pointer,
            audio,
        })
    }

    fn authorize(&self, state: SessionState, grants: &PermissionSet) -> Result<(), String> {
        if !matches!(
            state,
            SessionState::Ready | SessionState::Streaming | SessionState::Degraded
        ) || !grants.contains(Permission::View)
            || (self.control && !grants.contains(Permission::Control))
            || (self.audio && !grants.contains(Permission::Audio))
        {
            return Err(
                "KVMA requires a ready, consented session with the requested permissions".into(),
            );
        }
        Ok(())
    }
}

pub fn run(args: &[String], window: &mut Window) -> Result<(), String> {
    let options = Options::parse(args)?;
    const LIMIT: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    let offer_file =
        File::open(options.offer).map_err(|e| format!("Cannot open session offer: {e}"))?;
    let meta = offer_file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("Session offer must be a regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err("Session offer must be private".into());
        }
    }
    offer_file
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Cannot read session offer: {e}"))?;
    if bytes.len() as u64 > LIMIT {
        return Err("Session offer exceeds 1 MiB".into());
    }
    let offer: SessionOffer =
        serde_json::from_slice(&bytes).map_err(|_| "Invalid session offer")?;
    let cert =
        ozma_client::load_certificate(options.cert).map_err(|_| "Invalid node certificate")?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let mut tick = interval(Duration::from_millis(16));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let config=ozma_client::NativeClientConfig{scene_cache_bytes:Some(16*1024*1024),..Default::default()};
        let connect = timeout(Duration::from_secs(20), NativeSessionClient::connect_with_config(&offer, cert,config));
        tokio::pin!(connect);
        let mut client = loop {
            tokio::select! {
                result = &mut connect => break result.map_err(|_| "KVMA connection timed out")?
                    .map_err(|e| format!("KVMA connection failed: {}", e.code))?,
                _ = tick.tick() => if matches!(window.poll()?, Some(Key::Back | Key::Quit)) { return Ok(()); }
            }
        };
        let mut sent_input = false;
        let result = stream(&mut client, &options, window, &mut tick, &mut sent_input).await;
        // close() emits ReleaseAll for any control-capable grant, even in viewer mode.
        let cleanup = timeout(Duration::from_secs(2), async {
            if sent_input {
                client.close().await
            } else {
                client.disconnect().await
            }
        }).await;
        result?;
        cleanup.map_err(|_| "KVMA shutdown timed out")?.map_err(|e| e.code)
    })
}

fn input(key: Key, enabled: bool, pointer: bool) -> Vec<InputEvent> {
    if !enabled {
        return vec![];
    }
    if pointer {
        let (dx, dy) = match key {
            Key::Left => (-16, 0),
            Key::Right => (16, 0),
            Key::Up => (0, -16),
            Key::Down => (0, 16),
            Key::Ok => {
                return [true, false]
                    .map(|down| InputEvent::Button {
                        button: ozma_protocol::PointerButton::Left,
                        down,
                    })
                    .into()
            }
            Key::Next
            | Key::Previous
            | Key::Back
            | Key::Quit
            | Key::Touch(..)
            | Key::PageUp
            | Key::PageDown => return vec![],
        };
        return vec![InputEvent::PointerRelative { dx, dy }];
    }
    let code = match key {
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
        | Key::PageDown => return vec![],
    };
    [true, false]
        .map(|down| InputEvent::Key {
            code,
            down,
            modifiers: Default::default(),
        })
        .into()
}

async fn stream(
    client: &mut NativeSessionClient,
    options: &Options<'_>,
    window: &mut Window,
    tick: &mut tokio::time::Interval,
    sent_input: &mut bool,
) -> Result<(), String> {
    let mut state = client.state().ok_or("Missing session acknowledgement")?;
    options.authorize(state, &client.permissions())?;
    let mut video = Video::new()?;
    let mut audio = if options.audio {
        Some(Audio::open()?)
    } else {
        None
    };
    let mut presented: Option<std::time::Instant> = None;
    loop {
        options.authorize(state, &client.permissions())?;
        tokio::select! {
            biased;
            _ = tick.tick() => {
                match window.poll()? {
                    Some(Key::Back | Key::Quit) => return Ok(()),
                    Some(key) => {
                        let fresh = presented.is_some_and(|t| t.elapsed() < Duration::from_secs(3));
                        for event in input(key, options.control && fresh, options.pointer) {
                            *sent_input = true;
                            timeout(Duration::from_secs(2), client.send_input(&event)).await
                                .map_err(|_| "KVMA input timed out")?.map_err(|e| e.code)?;
                        }
                    },
                    None => {}
                }
                // A window backend may throttle poll() for a full refresh interval.
                tick.reset();
            }
            event = client.recv_event() => match event.map_err(|e| e.code)? {
                ClientEvent::Media(packet) if packet.kind == ChannelKind::Video => {
                    if let Some(pixels) = video.push(&packet.payload).await? {
                        present(window,pixels,client.scene())?;
                        presented = Some(std::time::Instant::now());
                    }
                }
                ClientEvent::ScenePresented{..} => present(window,&video.pixels,client.scene())?,
                ClientEvent::Media(packet) if packet.kind == ChannelKind::Audio => {
                    if let Some(audio) = &mut audio { audio.push(&packet.payload)?; }
                }
                ClientEvent::SessionUpdated(session) => state = session.state,
                ClientEvent::Session(SessionEvent::StateChanged { state: next, .. }) => state = next,
                ClientEvent::Session(SessionEvent::ConsentRequested { .. } | SessionEvent::ConsentDecided { approved: false, .. }) => return Err("Session consent required".into()),
                ClientEvent::Error { error } | ClientEvent::Session(SessionEvent::Error { error, .. }) => return Err(error.code),
                ClientEvent::Bye { .. } | ClientEvent::Closed { .. } | ClientEvent::Session(SessionEvent::Ended { .. } | SessionEvent::TrackStopped { .. }) => return Ok(()),
                _ => {}
            }
        }
    }
}

fn present(
    window: &mut Window,
    pixels: &[u32],
    scene: Option<&ozma_protocol::scene::SceneReceiver>,
) -> Result<(), String> {
    let Some(scene) = scene.filter(|s| !s.presented().images.is_empty()) else {
        return window.present(pixels);
    };
    let mut rgba: Vec<[u8; 4]> = pixels
        .iter()
        .map(|p| p.rotate_left(8).to_be_bytes())
        .collect();
    ozma_client::scene_render::composite_over_video(
        scene,
        W as u32,
        H as u32,
        rgba.as_flattened_mut(),
    )
    .map_err(|e| e.to_string())?;
    let mut frame = vec![BLACK; W * H];
    crate::media::rgba_to_argb(rgba.as_flattened(), &mut frame)?;
    window.present(&frame)
}

struct Audio {
    decoder: AudioDecoder,
    sink: Box<dyn AudioSink>,
    sequence: u64,
}

impl Audio {
    #[cfg(target_os = "linux")]
    fn open() -> Result<Self, String> {
        let sink =
            ozma_playback::AlsaAudioSink::connect(Default::default()).map_err(|e| e.to_string())?;
        Ok(Self {
            decoder: AudioDecoder::new().map_err(|e| e.to_string())?,
            sink: Box::new(sink),
            sequence: 0,
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn open() -> Result<Self, String> {
        Err("KVMA audio requires Linux ALSA".into())
    }

    fn push(&mut self, packet: &[u8]) -> Result<(), String> {
        let block = self
            .decoder
            .decode_bytes(packet, self.sequence * 20_000, self.sequence)
            .map_err(|e| e.to_string())?;
        self.sequence += 1;
        self.sink.play(&block).map_err(|e| e.to_string())
    }
}

struct Video {
    assembler: VideoAssembler,
    decoder: H264Decoder,
    pixels: Vec<u32>,
    track: Option<u8>,
}

impl Video {
    fn new() -> Result<Self, String> {
        Ok(Self {
            assembler: VideoAssembler::default(),
            decoder: H264Decoder::new().map_err(|e| e.to_string())?,
            pixels: vec![BLACK; W * H],
            track: None,
        })
    }

    async fn push(&mut self, packet: &[u8]) -> Result<Option<&[u32]>, String> {
        let Some(frame) = self
            .assembler
            .push_or_complete(packet)
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        if *self.track.get_or_insert(frame.track_id) != frame.track_id {
            return Ok(None);
        }
        let meta = DecodeMeta::new(0, frame.sequence, frame.keyframe);
        let decoded = match self
            .decoder
            .decode(&frame.data, meta)
            .await
            .map_err(|e| e.to_string())?
        {
            Some(frame) => frame,
            None => match self.decoder.flush().await.map_err(|e| e.to_string())?.pop() {
                Some(frame) => frame,
                None => return Ok(None),
            },
        };
        fit(&decoded, &mut self.pixels)?;
        Ok(Some(&self.pixels))
    }
}

fn fit(frame: &DecodedVideoFrame, pixels: &mut [u32]) -> Result<(), String> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return Err("Unsupported video dimensions".into());
    }
    let rgb = frame.to_rgb();
    if rgb.len() != w * h * 3 {
        return Err("Invalid decoded frame".into());
    }
    let dw = W.min(H * w / h).max(1);
    let dh = H.min(W * h / w).max(1);
    pixels.fill(BLACK);
    for y in 0..dh {
        let row = (y * h / dh) * w;
        let start = ((H - dh) / 2 + y) * W + (W - dw) / 2;
        for (x, pixel) in pixels[start..start + dw].iter_mut().enumerate() {
            let i = 3 * (row + x * w / dw);
            *pixel = u32::from_be_bytes([255, rgb[i], rgb[i + 1], rgb[i + 2]]);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_grants_and_explicit_control() {
        let mut args = ["--offer", "offer.json", "--cert", "node.der"]
            .map(String::from)
            .to_vec();
        let grants = PermissionSet::from_iter([Permission::View]);
        let viewer = Options::parse(&args).unwrap();
        assert!(!viewer.control && !viewer.audio);
        assert!(viewer.authorize(SessionState::Streaming, &grants).is_ok());
        assert!(viewer
            .authorize(SessionState::PendingConsent, &grants)
            .is_err());
        assert!(viewer
            .authorize(SessionState::Ready, &PermissionSet::empty())
            .is_err());
        args.push("--pointer".into());
        assert!(Options::parse(&args).is_err());
        args.push("--control".into());
        assert!(Options::parse(&args)
            .unwrap()
            .authorize(SessionState::Streaming, &grants)
            .is_err());
        args.push("--audio".into());
        let grants = PermissionSet::from_iter([Permission::View, Permission::Control]);
        assert!(Options::parse(&args)
            .unwrap()
            .authorize(SessionState::Streaming, &grants)
            .is_err());
    }

    #[test]
    fn local_keys_and_fake_input() {
        assert!(input(Key::Ok, false, false).is_empty());
        assert!(input(Key::Back, true, false).is_empty());
        assert!(input(Key::Quit, true, true).is_empty());
        assert_eq!(
            input(Key::Ok, true, false),
            [true, false].map(|down| InputEvent::Key {
                code: 0x28,
                down,
                modifiers: Default::default()
            })
        );
        assert_eq!(
            input(Key::Up, true, true),
            [InputEvent::PointerRelative { dx: 0, dy: -16 }]
        );
        assert_eq!(
            input(Key::Ok, true, true),
            [true, false].map(|down| InputEvent::Button {
                button: ozma_protocol::PointerButton::Left,
                down
            })
        );
    }

    #[test]
    fn opus_silence_to_null_sink() {
        let mut sink = ozma_playback::NullAudioSink::new();
        sink.open().unwrap();
        let mut audio = Audio {
            decoder: AudioDecoder::new().unwrap(),
            sink: Box::new(sink),
            sequence: 0,
        };
        audio.push(&[0xf8, 0xff, 0xfe]).unwrap();
        assert_eq!(audio.sequence, 1);
    }

    #[tokio::test]
    async fn reordered_h264_to_memory() {
        use ozma_protocol::media::VideoFragmentHeader;
        // One synthetic 32x32 red frame, libx264 zerolatency, SEI removed.
        let red = [
            0, 0, 0, 1, 103, 100, 0, 10, 172, 178, 18, 216, 8, 128, 0, 0, 3, 0, 128, 0, 0, 25, 71,
            137, 19, 36, 0, 0, 0, 1, 104, 235, 195, 203, 34, 192, 0, 0, 1, 101, 136, 132, 4, 191,
            254, 232, 201, 252, 203, 43, 47, 227, 212, 55, 179, 70, 41, 179, 73, 167, 27, 176, 112,
            47, 225,
        ];
        let mut video = Video::new().unwrap();
        let tail = VideoFragmentHeader::new(true, 0, 7, 1, 2).encode_into(&red[32..]);
        let head = VideoFragmentHeader::new(true, 0, 7, 0, 2).encode_into(&red[..32]);
        assert!(video.push(&tail).await.unwrap().is_none());
        let pixels = video.push(&head).await.unwrap().unwrap();
        assert_eq!(pixels.len(), W * H);
        assert_eq!(pixels[279], BLACK);
        assert_eq!(pixels[1000], BLACK);
        for x in [280, 640, 999] {
            let [a, r, g, b] = pixels[x].to_be_bytes();
            assert!(a == 255 && r > 220 && g < 30 && b < 30);
        }
    }
}
