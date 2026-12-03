// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Strict, bounded VBAN PCM receive path into PipeWire.
//!
//! The initial receiver accepts only 48 kHz, stereo, 256-sample PCM16 audio
//! frames. It is disabled unless the caller explicitly starts it. Non-loopback
//! binds require an exact source-IP allowlist because VBAN has no authentication.

use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};
use std::process::Stdio;

use ozma_proto::vban::{data_format, sub_proto, VbanAudioFrame};
use thiserror::Error;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::net::UdpSocket;
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Maximum accepted UDP datagram size. The supported profile is 1,052 bytes.
pub const MAX_VBAN_DATAGRAM_BYTES: usize = 1500;
/// Payload size for 256 samples, two channels, signed 16-bit PCM.
pub const VBAN_PCM16_STEREO_PAYLOAD_BYTES: usize = 1024;
const VBAN_SAMPLE_RATE_HZ: u32 = 48_000;
const VBAN_CHANNELS: u16 = 2;
const VBAN_SAMPLES_PER_FRAME: u16 = 256;

/// Explicit network and PipeWire settings for one VBAN source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VbanReceiverConfig {
    /// Local UDP endpoint. Loopback is the safe default for callers.
    pub bind_addr: SocketAddr,
    /// Exact allowed sender IPs. Required for non-loopback binds.
    pub allowed_sources: BTreeSet<IpAddr>,
    /// PipeWire playback stream name, 1–16 ASCII letters, digits, `_`, or `-`.
    pub stream_name: String,
    /// Optional exact PipeWire sink node to receive decoded samples. `None`
    /// preserves the standalone default-sink behavior.
    pub target_sink: Option<String>,
}

impl VbanReceiverConfig {
    /// Validate the network exposure and PipeWire source name.
    pub fn validate(&self) -> Result<(), VbanReceiverError> {
        if !self.bind_addr.ip().is_loopback() && self.allowed_sources.is_empty() {
            return Err(VbanReceiverError::SourceAllowlistRequired);
        }
        if self.allowed_sources.iter().any(|source| {
            source.is_unspecified()
                || source.is_multicast()
                || source.is_ipv4() != self.bind_addr.ip().is_ipv4()
        }) {
            return Err(VbanReceiverError::InvalidSourceAllowlist);
        }
        if self.stream_name.is_empty()
            || self.stream_name.len() > 16
            || !self
                .stream_name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        {
            return Err(VbanReceiverError::InvalidStreamName);
        }
        if self.target_sink.as_deref().is_some_and(|sink| {
            sink.is_empty()
                || sink.len() > 128
                || !sink
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        }) {
            return Err(VbanReceiverError::InvalidTargetSink);
        }
        Ok(())
    }
}

/// Receiver startup, network, validation, or PipeWire process failure.
#[derive(Debug, Error)]
pub enum VbanReceiverError {
    #[error("a non-loopback VBAN bind requires at least one exact allowed source IP")]
    SourceAllowlistRequired,
    #[error("allowed VBAN source IPs must be unicast addresses matching the bind address family")]
    InvalidSourceAllowlist,
    #[error("PipeWire stream name must be 1..=16 ASCII letters, digits, `_`, or `-`")]
    InvalidStreamName,
    #[error("VBAN target sink must be 1..=128 ASCII letters, digits, `.`, `_`, or `-`")]
    InvalidTargetSink,
    #[error("dedicated VBAN target sink {0:?} is not present in the PipeWire graph")]
    TargetSinkUnavailable(String),
    #[error("VBAN receiver is available only on Linux")]
    UnsupportedPlatform,
    #[error("VBAN UDP socket failed: {0}")]
    Socket(#[source] std::io::Error),
    #[error("could not start pw-cat: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("VBAN receive task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
    #[error("VBAN receive I/O failed: {0}")]
    Io(#[source] std::io::Error),
}

/// A running VBAN receiver. `shutdown` closes the socket and stdin, then
/// terminates and reaps the `pw-cat` child before returning.
pub struct VbanReceiver {
    local_addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), VbanReceiverError>>>,
}

impl VbanReceiver {
    /// Bind the UDP socket and start a named floating PipeWire playback stream.
    ///
    /// The socket is bound before `pw-cat` starts, so bind failures cannot
    /// leave an orphan player process behind. This is Linux-only.
    #[cfg(target_os = "linux")]
    pub async fn start(config: VbanReceiverConfig) -> Result<Self, VbanReceiverError> {
        config.validate()?;
        if let Some(target) = config.target_sink.as_deref() {
            ensure_pipewire_sink(target).await?;
        }
        let socket = UdpSocket::bind(config.bind_addr)
            .await
            .map_err(VbanReceiverError::Socket)?;
        let local_addr = socket.local_addr().map_err(VbanReceiverError::Socket)?;

        let target = config.target_sink.as_deref().unwrap_or("0");
        let properties = format!("application.name={}", config.stream_name);
        let mut child = Command::new("pw-cat")
            .args([
                "--playback",
                "--raw",
                "--properties",
                properties.as_str(),
                "--target",
                target,
                "--format",
                "s16",
                "--rate",
                "48000",
                "--channels",
                "2",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(VbanReceiverError::Spawn)?;
        let stdin = child.stdin.take().ok_or_else(|| {
            VbanReceiverError::Io(std::io::Error::other("pw-cat stdin was not piped"))
        })?;
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            run_worker(socket, config.allowed_sources, stdin, stopped, &mut child).await
        });
        Ok(Self {
            local_addr,
            stop: Some(stop),
            task: Some(task),
        })
    }

    /// Return an error on non-Linux systems without binding or spawning.
    #[cfg(not(target_os = "linux"))]
    pub async fn start(_config: VbanReceiverConfig) -> Result<Self, VbanReceiverError> {
        Err(VbanReceiverError::UnsupportedPlatform)
    }

    /// The actual local address, useful when a zero port was requested.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Whether the receive worker has already exited. A finished worker may
    /// have failed to deliver audio and should no longer be advertised as live.
    pub fn is_finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Stop receiving and wait for socket, stdin, and child cleanup.
    pub async fn shutdown(mut self) -> Result<(), VbanReceiverError> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.take() {
            task.await??;
        }
        Ok(())
    }
}

impl Drop for VbanReceiver {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        // The task owns a kill_on_drop child. Aborting drops its socket, stdin,
        // and child handles; normal shutdown should use `shutdown` to reap it.
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[cfg(target_os = "linux")]
async fn ensure_pipewire_sink(target: &str) -> Result<(), VbanReceiverError> {
    let output = Command::new("pw-cli")
        .args(["ls", "Node"])
        .output()
        .await
        .map_err(VbanReceiverError::Spawn)?;
    if !output.status.success() {
        return Err(VbanReceiverError::TargetSinkUnavailable(target.to_owned()));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    if pipewire_output_has_named_sink(&text, target) {
        Ok(())
    } else {
        Err(VbanReceiverError::TargetSinkUnavailable(target.to_owned()))
    }
}

fn pipewire_output_has_named_sink(output: &str, target: &str) -> bool {
    let marker = format!("node.name = \"{target}\"");
    output.lines().any(|line| line.trim() == marker)
}

/// Validate a datagram and return only its PCM payload.
pub fn validate_vban_datagram(datagram: &[u8]) -> Option<&[u8]> {
    if datagram.len() > MAX_VBAN_DATAGRAM_BYTES {
        return None;
    }
    let frame = VbanAudioFrame::from_bytes(datagram)?;
    let header = frame.header;
    if header.sub_protocol() != sub_proto::AUDIO
        || header.sample_rate_hz() != Some(VBAN_SAMPLE_RATE_HZ)
        || header.channels() != VBAN_CHANNELS
        || header.samples_per_frame() != VBAN_SAMPLES_PER_FRAME
        || header.data_format() != data_format::INT16
        || header.data_format_codec >> 3 != 0
        || frame.expected_payload_size() != Some(VBAN_PCM16_STEREO_PAYLOAD_BYTES)
        || frame.payload.len() != VBAN_PCM16_STEREO_PAYLOAD_BYTES
    {
        return None;
    }
    Some(&datagram[ozma_proto::vban::HEADER_SIZE..])
}

async fn run_worker<W: AsyncWrite + Unpin>(
    socket: UdpSocket,
    allowed_sources: BTreeSet<IpAddr>,
    mut writer: W,
    mut stopped: oneshot::Receiver<()>,
    child: &mut Child,
) -> Result<(), VbanReceiverError> {
    let result = receive_packets(&socket, &allowed_sources, &mut writer, &mut stopped).await;

    // EOF lets pw-cat flush its final buffers; terminate as a bounded fallback
    // if it does not exit on its own.
    drop(writer);
    if child.try_wait().map_err(VbanReceiverError::Io)?.is_none() {
        tokio::select! {
            status = child.wait() => { status.map_err(VbanReceiverError::Io)?; }
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {
                child.kill().await.map_err(VbanReceiverError::Io)?;
                child.wait().await.map_err(VbanReceiverError::Io)?;
            }
        }
    }
    result
}

async fn receive_packets<W: AsyncWrite + Unpin>(
    socket: &UdpSocket,
    allowed_sources: &BTreeSet<IpAddr>,
    writer: &mut W,
    stopped: &mut oneshot::Receiver<()>,
) -> Result<(), VbanReceiverError> {
    let mut datagram = [0u8; MAX_VBAN_DATAGRAM_BYTES + 1];
    loop {
        tokio::select! {
            _ = &mut *stopped => return Ok(()),
            received = socket.recv_from(&mut datagram) => {
                let (length, source) = match received {
                    Ok(received) => received,
                    Err(error) => return Err(VbanReceiverError::Socket(error)),
                };
                if !allowed_sources.is_empty() && !allowed_sources.contains(&source.ip()) {
                    continue;
                }
                let Some(payload) = validate_vban_datagram(&datagram[..length]) else {
                    continue;
                };
                match tokio::time::timeout(
                    std::time::Duration::from_millis(250),
                    writer.write_all(payload),
                )
                .await
                {
                    Ok(result) => result.map_err(VbanReceiverError::Io)?,
                    Err(_) => {
                        return Err(VbanReceiverError::Io(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "pw-cat did not accept a VBAN PCM frame within 250 ms",
                        )))
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_proto::vban::{VbanHeader, HEADER_SIZE, SAMPLE_RATES};
    use tokio::io::AsyncReadExt;

    fn packet() -> Vec<u8> {
        let mut packet = Vec::with_capacity(HEADER_SIZE + VBAN_PCM16_STEREO_PAYLOAD_BYTES);
        let mut header = VbanHeader::new_audio(
            SAMPLE_RATES
                .iter()
                .position(|rate| *rate == 48_000)
                .unwrap() as u8,
            1,
            2,
            data_format::INT16,
            "test",
            3,
        );
        header.samples_per_frame_minus1 = 255;
        packet.extend_from_slice(&header.to_bytes());
        packet.extend((0..VBAN_PCM16_STEREO_PAYLOAD_BYTES).map(|byte| byte as u8));
        packet
    }

    #[test]
    fn accepts_only_the_supported_vban_profile() {
        let packet = packet();
        assert_eq!(validate_vban_datagram(&packet).unwrap().len(), 1024);

        for mutate in [
            (4, 0x20 | 3), // serial subprotocol
            (4, 2),        // 24 kHz
            (5, 254),      // 255 samples
            (6, 0),        // mono
            (7, 0),        // unsigned PCM8
            (7, 0x08 | 1), // non-PCM codec
        ] {
            let mut invalid = packet.clone();
            invalid[mutate.0] = mutate.1;
            assert!(validate_vban_datagram(&invalid).is_none());
        }

        assert!(validate_vban_datagram(&packet[..packet.len() - 1]).is_none());
        assert!(validate_vban_datagram(&[packet.as_slice(), &[0]].concat()).is_none());
        assert!(validate_vban_datagram(&vec![0; MAX_VBAN_DATAGRAM_BYTES + 1]).is_none());
    }

    #[test]
    fn config_requires_exact_source_allowlist_for_remote_bind() {
        let mut config = VbanReceiverConfig {
            bind_addr: "0.0.0.0:6980".parse().unwrap(),
            allowed_sources: BTreeSet::new(),
            stream_name: "doorbell-rx".into(),
            target_sink: None,
        };
        assert!(matches!(
            config.validate(),
            Err(VbanReceiverError::SourceAllowlistRequired)
        ));
        config.allowed_sources.insert("192.0.2.4".parse().unwrap());
        assert!(config.validate().is_ok());
        config.bind_addr = "127.0.0.1:6980".parse().unwrap();
        config.allowed_sources.clear();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn validates_stream_name_as_pipewire_token() {
        let valid = ["vban", "doorbell-rx", "VBAN_1", "a", "-x"];
        for stream_name in valid {
            let config = VbanReceiverConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                allowed_sources: BTreeSet::new(),
                stream_name: stream_name.into(),
                target_sink: None,
            };
            assert!(config.validate().is_ok(), "{stream_name}");
        }
        for stream_name in ["", "has space", "nonascii-é", "12345678901234567"] {
            let config = VbanReceiverConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                allowed_sources: BTreeSet::new(),
                stream_name: stream_name.into(),
                target_sink: None,
            };
            assert!(matches!(
                config.validate(),
                Err(VbanReceiverError::InvalidStreamName)
            ));
        }
    }

    #[test]
    fn target_sink_names_are_validated_and_pipewire_listing_matches_exact_name() {
        let mut config = VbanReceiverConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            allowed_sources: BTreeSet::new(),
            stream_name: "vban-mic".into(),
            target_sink: Some("ozma-mic-vm-a".into()),
        };
        assert!(config.validate().is_ok());
        assert!(pipewire_output_has_named_sink(
            "id 5\n  node.name = \"ozma-mic-vm-a\"\n",
            "ozma-mic-vm-a"
        ));
        assert!(!pipewire_output_has_named_sink(
            "id 5\n  node.name = \"ozma-mic-vm-ab\"\n",
            "ozma-mic-vm-a"
        ));
        config.target_sink = Some("bad sink".into());
        assert!(matches!(
            config.validate(),
            Err(VbanReceiverError::InvalidTargetSink)
        ));
    }

    #[tokio::test]
    async fn worker_filters_sender_and_writes_only_valid_payload() {
        let receiver = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let destination = receiver.local_addr().unwrap();
        let allowed_ip: IpAddr = "127.0.0.1".parse().unwrap();
        let allowed = BTreeSet::from([allowed_ip]);
        let (mut reader, mut writer) = tokio::io::duplex(VBAN_PCM16_STEREO_PAYLOAD_BYTES * 2);
        let (stop_tx, stop_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut stopped = stop_rx;
            receive_packets(&receiver, &allowed, &mut writer, &mut stopped)
                .await
                .unwrap();
        });

        let frame = packet();
        let rejected_sender = UdpSocket::bind("127.0.0.2:0").await.unwrap();
        rejected_sender.send_to(&frame, destination).await.unwrap();
        let mut payload = vec![0; VBAN_PCM16_STEREO_PAYLOAD_BYTES];
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(40),
            reader.read_exact(&mut payload)
        )
        .await
        .is_err());

        let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        sender.send_to(&frame, destination).await.unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            reader.read_exact(&mut payload),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(payload, frame[HEADER_SIZE..]);

        let _ = stop_tx.send(());
        task.await.unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires a live PipeWire session; proves sink-monitor delivery, not guest capture"]
    async fn live_vban_frames_reach_the_exact_managed_sink_monitor() {
        use ozma_proto::vban::{SAMPLE_RATES, VbanHeader};
        use tokio::process::Command;

        let sink = format!("ozma-vban-test-{}", std::process::id());
        let module = Command::new("pactl")
            .args([
                "load-module",
                "module-null-sink",
                &format!("sink_name={sink}"),
                "rate=48000",
                "channels=2",
            ])
            .output()
            .await
            .expect("pactl available");
        assert!(module.status.success(), "could not create test sink");
        let module_id = String::from_utf8_lossy(&module.stdout).trim().to_owned();
        struct ModuleGuard(String);
        impl Drop for ModuleGuard {
            fn drop(&mut self) {
                let _ = std::process::Command::new("pactl")
                    .args(["unload-module", &self.0])
                    .status();
            }
        }
        let _module_guard = ModuleGuard(module_id);

        let outcome = async {
            let monitor = format!("{sink}.monitor");
            let mut recorder = Command::new("pw-cat")
                .args([
                    "--record",
                    "--target",
                    &monitor,
                    "--format",
                    "s16",
                    "--rate",
                    "48000",
                    "--channels",
                    "2",
                    "-",
                ])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .expect("pw-cat available");
            let mut capture = recorder.stdout.take().expect("recording stdout");
            let receiver = VbanReceiver::start(VbanReceiverConfig {
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                allowed_sources: BTreeSet::new(),
                stream_name: "ozma-mic-test".to_owned(),
                target_sink: Some(sink.clone()),
            })
            .await
            .expect("receiver starts on the exact sink");
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let sample_rate = SAMPLE_RATES
                .iter()
                .position(|rate| *rate == 48_000)
                .unwrap() as u8;
            for counter in 0..3u32 {
                let mut header = VbanHeader::new_audio(
                    sample_rate,
                    1,
                    2,
                    data_format::INT16,
                    "live-test",
                    counter,
                );
                header.samples_per_frame_minus1 = 255;
                let mut frame = header.to_bytes().to_vec();
                frame.extend(std::iter::repeat_n(0x55, VBAN_PCM16_STEREO_PAYLOAD_BYTES));
                socket.send_to(&frame, receiver.local_addr()).await.unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let mut samples = vec![0u8; VBAN_PCM16_STEREO_PAYLOAD_BYTES];
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                capture.read_exact(&mut samples),
            )
            .await
            .expect("monitor produced samples")
            .expect("monitor read succeeds");
            assert!(samples.iter().any(|sample| *sample != 0));
            receiver.shutdown().await.expect("receiver shuts down");
            let _ = recorder.kill().await;
            Ok::<(), Box<dyn std::error::Error>>(())
        }
        .await;

        outcome.expect("live PipeWire sink monitor proof");
    }
}
