#![cfg(target_os = "linux")]
// SPDX-License-Identifier: AGPL-3.0-only
//! Round-trip tests for the real audio adapters with in-memory PCM devices.
//!
//! No ALSA or PipeWire device is opened. The fakes implement the same
//! `Uac2PcmWriter`/`Uac2PcmReader` contracts as the production ALSA handles,
//! so the adapter wrapper, the bridge ring, packetisation, counters, and
//! stop/flush paths are all exercised.

use std::sync::{Arc, Mutex};

use ozma_audio::{
    AlsaUac2Config, AlsaUac2Sink, AlsaUac2Source, Uac2PcmReader, Uac2PcmWriter,
    Uac2PcmWriterFactory,
};
use ozma_usb::{
    FakeUac2Endpoint, Uac2Bridge, Uac2BridgeConfig, Uac2BridgeInputs, Uac2Endpoint, Uac2PcmFormat,
    Uac2SampleSize, Uac2StreamPlan, UsbError,
};

#[derive(Debug, Default)]
struct WriterState {
    written: Vec<u8>,
    flushes: usize,
    max_bytes: Option<usize>,
    failing: bool,
}

#[derive(Debug, Clone, Default)]
struct RecordingWriter {
    state: Arc<Mutex<WriterState>>,
}

impl RecordingWriter {
    fn with_max(max_bytes: usize) -> Self {
        let writer = Self::default();
        writer.state.lock().unwrap().max_bytes = Some(max_bytes);
        writer
    }

    fn failing() -> Self {
        let writer = Self::default();
        writer.state.lock().unwrap().failing = true;
        writer
    }

    fn written(&self) -> Vec<u8> {
        self.state.lock().unwrap().written.clone()
    }

    fn flushes(&self) -> usize {
        self.state.lock().unwrap().flushes
    }
}

impl Uac2PcmWriter for RecordingWriter {
    fn write(&mut self, pcm: &[u8]) -> Result<usize, UsbError> {
        let mut state = self.state.lock().unwrap();
        if state.failing {
            return Err(UsbError::Uac2Endpoint {
                address: ozma_usb::UAC2_PLAYBACK_ENDPOINT,
                operation: "write",
                reason: "fake playback device removed".to_owned(),
            });
        }
        let accepted = state
            .max_bytes
            .map(|max| max.min(pcm.len()))
            .unwrap_or(pcm.len());
        state.written.extend_from_slice(&pcm[..accepted]);
        Ok(accepted)
    }

    fn flush(&mut self) -> Result<(), UsbError> {
        self.state.lock().unwrap().flushes += 1;
        Ok(())
    }

    fn label(&self) -> &str {
        "recording-writer"
    }
}

#[derive(Debug, Clone)]
struct RecordingReader {
    state: Arc<Mutex<ReaderState>>,
}

#[derive(Debug, Default)]
struct ReaderState {
    data: Vec<u8>,
    offset: usize,
    max_bytes: Option<usize>,
    flushes: usize,
}

impl RecordingReader {
    fn new(data: Vec<u8>) -> Self {
        let reader = Self {
            state: Arc::new(Mutex::new(ReaderState::default())),
        };
        reader.state.lock().unwrap().data = data;
        reader
    }

    fn with_max(self, max_bytes: usize) -> Self {
        self.state.lock().unwrap().max_bytes = Some(max_bytes);
        self
    }
}

impl Uac2PcmReader for RecordingReader {
    fn read(&mut self, pcm: &mut [u8]) -> Result<usize, UsbError> {
        let mut state = self.state.lock().unwrap();
        let available = (state.data.len() - state.offset).min(pcm.len());
        let read = state
            .max_bytes
            .map(|max| max.min(available))
            .unwrap_or(available);
        pcm[..read].copy_from_slice(&state.data[state.offset..state.offset + read]);
        state.offset += read;
        Ok(read)
    }

    fn flush(&mut self) -> Result<(), UsbError> {
        self.state.lock().unwrap().flushes += 1;
        Ok(())
    }

    fn label(&self) -> &str {
        "recording-reader"
    }
}

fn format(channels: u8) -> Uac2PcmFormat {
    Uac2PcmFormat {
        sample_rate: 48_000,
        channels,
        sample_size: Uac2SampleSize::S16,
    }
}

#[test]
fn playback_round_trip_writes_the_same_frames_to_the_sink() {
    let format = format(2);
    let writer = RecordingWriter::default();
    let written = writer.clone();
    let sink = AlsaUac2Sink::with_io(format, Box::new(writer));
    let sink_handle = sink.handle();

    let endpoint = FakeUac2Endpoint::out(1024).unwrap();
    let endpoint_handle = endpoint.handle();
    let pcm: Vec<u8> = (0..format.frame_bytes() * 8)
        .map(|index| (index % 251) as u8)
        .collect();
    endpoint_handle.queue_host_packet(pcm.clone()).unwrap();

    let config = Uac2BridgeConfig::new("audio").with_playback(Uac2StreamPlan {
        format,
        endpoint: Uac2Endpoint::playback(1024).unwrap(),
    });
    let mut bridge = Uac2Bridge::new(
        config,
        Uac2BridgeInputs {
            playback_endpoint: Some(Box::new(endpoint)),
            playback_sink: Some(Box::new(sink)),
            ..Uac2BridgeInputs::default()
        },
    )
    .unwrap();

    bridge.start().unwrap();
    let transfer = bridge.poll_playback().unwrap();
    assert_eq!(transfer.bytes, pcm.len());
    assert!(bridge.is_running());
    assert_eq!(bridge.report().status.as_str(), "running");
    assert_eq!(written.written(), pcm);
    assert_eq!(sink_handle.stats().frames_written, 8);
    assert_eq!(bridge.counters().sink_bytes, pcm.len() as u64);
    assert!(bridge.has_moved_data());

    bridge.stop().unwrap();
    assert_eq!(written.flushes(), 1);
    assert_eq!(bridge.report().status.as_str(), "stopped");
}

#[test]
fn playback_backpressure_keeps_pcm_in_the_ring_and_counts_it() {
    let format = format(2);
    let writer = RecordingWriter::with_max(0);
    let sink = AlsaUac2Sink::with_io(format, Box::new(writer));
    let endpoint = FakeUac2Endpoint::out(1024).unwrap();
    let handle = endpoint.handle();
    handle
        .queue_host_packet(vec![7u8; format.frame_bytes() * 4])
        .unwrap();

    let config = Uac2BridgeConfig::new("audio").with_playback(Uac2StreamPlan {
        format,
        endpoint: Uac2Endpoint::playback(1024).unwrap(),
    });
    let mut bridge = Uac2Bridge::new(
        config,
        Uac2BridgeInputs {
            playback_endpoint: Some(Box::new(endpoint)),
            playback_sink: Some(Box::new(sink)),
            ..Uac2BridgeInputs::default()
        },
    )
    .unwrap();
    bridge.start().unwrap();
    bridge.poll_playback().unwrap();
    assert!(bridge.counters().sink_backpressure >= 1);
    assert_eq!(bridge.counters().sink_bytes, 0);
    // A blocked sink is not a fake live audio success: the bridge can still be
    // "running" only because a USB packet was read; sink counters stay zero.
    assert_eq!(bridge.counters().sink_frames, 0);
}

#[test]
fn capture_round_trip_packetises_the_source_frames() {
    let usb_format = format(2);
    let pcm: Vec<u8> = (0..usb_format.frame_bytes() * 40)
        .map(|index| (index % 239) as u8)
        .collect();
    let reader = RecordingReader::new(pcm.clone());
    let source = AlsaUac2Source::with_io(usb_format, Box::new(reader));
    let source_handle = source.handle();

    let endpoint = FakeUac2Endpoint::in_endpoint(1024).unwrap();
    let handle = endpoint.handle();
    let config = Uac2BridgeConfig::new("audio").with_capture(Uac2StreamPlan {
        format: usb_format,
        endpoint: Uac2Endpoint::capture(1024).unwrap(),
    });
    let mut bridge = Uac2Bridge::new(
        config,
        Uac2BridgeInputs {
            capture_endpoint: Some(Box::new(endpoint)),
            capture_source: Some(Box::new(source)),
            ..Uac2BridgeInputs::default()
        },
    )
    .unwrap();

    bridge.start().unwrap();
    let mut produced = Vec::new();
    while produced.len() < pcm.len() {
        let transfer = bridge.poll_capture().unwrap();
        assert!(transfer.bytes <= 1024);
        for packet in handle.take_written_packets() {
            produced.extend_from_slice(&packet);
        }
    }
    assert_eq!(&produced[..pcm.len()], pcm.as_slice());
    assert_eq!(source_handle.stats().frames_read, 40);
    assert!(bridge.counters().capture_frames_out >= 40);
    assert_eq!(bridge.report().status.as_str(), "running");

    bridge.stop().unwrap();
    assert_eq!(source_handle.stats().flushes, 1);
}

#[test]
fn capture_partial_reads_are_padded_and_counted() {
    let usb_format = format(2);
    let pcm = vec![0x22u8; usb_format.frame_bytes() * 5];
    let reader = RecordingReader::new(pcm.clone()).with_max(usb_format.frame_bytes() * 2);
    let source = AlsaUac2Source::with_io(usb_format, Box::new(reader));
    let endpoint = FakeUac2Endpoint::in_endpoint(1024).unwrap();
    let handle = endpoint.handle();

    let config = Uac2BridgeConfig::new("audio").with_capture(Uac2StreamPlan {
        format: usb_format,
        endpoint: Uac2Endpoint::capture(1024).unwrap(),
    });
    let mut bridge = Uac2Bridge::new(
        config,
        Uac2BridgeInputs {
            capture_endpoint: Some(Box::new(endpoint)),
            capture_source: Some(Box::new(source)),
            ..Uac2BridgeInputs::default()
        },
    )
    .unwrap();
    bridge.start().unwrap();
    let mut padded = false;
    for _ in 0..16 {
        let transfer = bridge.poll_capture().unwrap();
        if transfer.short {
            padded = true;
            break;
        }
    }
    assert!(padded, "expected a short capture interval");
    assert!(bridge.counters().capture_short_packets >= 1);
    assert!(bridge.counters().capture_padded_bytes >= 1);
    // Padded frames are real packet payloads, never a silent success claim.
    assert!(!handle.written_packets().is_empty());
}

#[test]
fn playback_device_error_is_typed_and_counted_by_the_bridge() {
    let format = format(2);
    let sink = AlsaUac2Sink::with_io(format, Box::new(RecordingWriter::failing()));
    let endpoint = FakeUac2Endpoint::out(1024).unwrap();
    endpoint
        .handle()
        .queue_host_packet(vec![9u8; format.frame_bytes() * 2])
        .unwrap();
    let config = Uac2BridgeConfig::new("audio").with_playback(Uac2StreamPlan {
        format,
        endpoint: Uac2Endpoint::playback(1024).unwrap(),
    });
    let mut bridge = Uac2Bridge::new(
        config,
        Uac2BridgeInputs {
            playback_endpoint: Some(Box::new(endpoint)),
            playback_sink: Some(Box::new(sink)),
            ..Uac2BridgeInputs::default()
        },
    )
    .unwrap();
    bridge.start().unwrap();
    let error = bridge.poll_playback().unwrap_err();
    assert!(matches!(error, UsbError::Uac2Endpoint { .. }));
    assert_eq!(bridge.counters().errors, 1);
    assert_eq!(bridge.counters().sink_bytes, 0);
}

#[test]
fn open_failure_keeps_a_typed_error_and_no_sink() {
    struct MissingFactory;
    impl Uac2PcmWriterFactory for MissingFactory {
        fn open(&self, config: &AlsaUac2Config) -> Result<Box<dyn Uac2PcmWriter>, UsbError> {
            Err(UsbError::Uac2Endpoint {
                address: ozma_usb::UAC2_PLAYBACK_ENDPOINT,
                operation: "open",
                reason: format!("device {} is missing", config.device),
            })
        }
    }
    let error = AlsaUac2Sink::open_with(AlsaUac2Config::for_device("missing"), &MissingFactory)
        .unwrap_err();
    assert!(matches!(error, UsbError::Uac2Endpoint { .. }));
}

#[test]
fn bridge_never_claims_running_without_pcm_movement() {
    let format = format(2);
    let sink = AlsaUac2Sink::with_io(format, Box::new(RecordingWriter::default()));
    let endpoint = FakeUac2Endpoint::out(1024).unwrap();
    let config = Uac2BridgeConfig::new("audio").with_playback(Uac2StreamPlan {
        format,
        endpoint: Uac2Endpoint::playback(1024).unwrap(),
    });
    let mut bridge = Uac2Bridge::new(
        config,
        Uac2BridgeInputs {
            playback_endpoint: Some(Box::new(endpoint)),
            playback_sink: Some(Box::new(sink)),
            ..Uac2BridgeInputs::default()
        },
    )
    .unwrap();
    bridge.start().unwrap();
    let transfer = bridge.poll_playback().unwrap();
    assert_eq!(transfer.bytes, 0);
    assert_eq!(bridge.report().status.as_str(), "configured");
    assert!(!bridge.report().is_live());
}

#[tokio::test]
async fn uac2_ring_bidirectional_pcm_frame_roundtrip_via_functionfs_bridge() {
    use ozma_audio::{AudioError, AudioFrame, AudioSource, Uac2AudioRing, Uac2RingOverflowPolicy};
    use ozma_usb::{
        FunctionFsEndpoint, FunctionFsUac2Endpoint, LoopbackEndpoint, Uac2Config, Uac2SampleSize,
    };

    let uac2 = Uac2Config::headset(2, 2, 48_000, 16);
    let bridge_config = Uac2BridgeConfig::from_uac2("audio", &uac2).unwrap();
    let format = Uac2PcmFormat {
        sample_rate: 48_000,
        channels: 2,
        sample_size: Uac2SampleSize::S16,
    };

    let playback_ring =
        Uac2AudioRing::new(format, 4096, Uac2RingOverflowPolicy::DropOldest).unwrap();
    let capture_ring =
        Uac2AudioRing::new(format, 4096, Uac2RingOverflowPolicy::DropOldest).unwrap();

    // Host -> device (USB OUT -> playback_ring -> AudioFrame / AudioSource)
    let mut out_loopback = LoopbackEndpoint::new(FunctionFsEndpoint::isochronous_out(1, 256, 1));
    let expected_host_samples: Vec<i16> = vec![100, -100, 200, -200, 300, -300, 400, -400];
    let host_pcm: Vec<u8> = expected_host_samples
        .iter()
        .flat_map(|s| s.to_le_bytes())
        .collect();
    out_loopback.push_host_data(&host_pcm).unwrap();
    let out_ep = FunctionFsUac2Endpoint::new(Box::new(out_loopback)).unwrap();

    // Device -> host (AudioFrame -> capture_ring -> USB IN)
    let in_ep = FunctionFsUac2Endpoint::new(Box::new(LoopbackEndpoint::new(
        FunctionFsEndpoint::isochronous_in(2, 256, 1),
    )))
    .unwrap();
    let device_samples: Vec<i16> = (0..12).map(|i| (i + 1) * 500).collect(); // 6 stereo frames
    let device_frame = AudioFrame::new(0, 0, 48_000, 2, device_samples.clone()).unwrap();
    capture_ring.push_frame(&device_frame).unwrap();

    let inputs = Uac2BridgeInputs::default()
        .with_playback(
            Box::new(out_ep),
            Box::new(playback_ring.clone().into_sink()),
        )
        .with_capture(
            Box::new(in_ep),
            Box::new(capture_ring.clone().into_source()),
        );
    let mut bridge = Uac2Bridge::new(bridge_config, inputs).unwrap();
    bridge.start().unwrap();

    let outcome = bridge.pump().unwrap();
    assert_eq!(outcome.playback.unwrap().bytes, host_pcm.len());
    assert_eq!(outcome.capture.unwrap().bytes, 6 * format.frame_bytes());
    assert_eq!(bridge.report().status.as_str(), "running");

    // Verify async AudioSource consumes the exact AudioFrame from playback_ring.
    let mut audio_source = playback_ring
        .clone()
        .into_audio_source("uac2-out", 4)
        .unwrap();
    let popped = audio_source.next_frame().await.unwrap();
    assert_eq!(popped.sample_rate, 48_000);
    assert_eq!(popped.channels, 2);
    assert_eq!(popped.samples, expected_host_samples);
    assert_eq!(popped.sequence, 0);
    assert_eq!(popped.pts_micros, 0);
    audio_source.stop().await.unwrap();
    assert_eq!(
        audio_source.next_frame().await.unwrap_err(),
        AudioError::EndOfStream
    );

    // Verify capture_ring drained all 6 frames toward USB IN.
    assert_eq!(capture_ring.available_bytes(), 0);
    assert_eq!(capture_ring.stats().frames_pushed, 6);
    assert_eq!(capture_ring.stats().frames_popped, 6);
}

#[test]
fn uac2_ring_validates_sample_rate_channels_and_frame_alignment() {
    use ozma_audio::{AudioError, AudioFrame, Uac2AudioRing, Uac2RingOverflowPolicy};
    use ozma_usb::Uac2SampleSize;

    let format = Uac2PcmFormat {
        sample_rate: 48_000,
        channels: 2,
        sample_size: Uac2SampleSize::S16,
    };

    let err = Uac2AudioRing::new(format, 2, Uac2RingOverflowPolicy::DropOldest).unwrap_err();
    assert!(matches!(err, UsbError::Uac2Overflow { .. }));

    let ring = Uac2AudioRing::new(format, 1024, Uac2RingOverflowPolicy::DropOldest).unwrap();

    let wrong_rate = AudioFrame::new(0, 0, 44_100, 2, vec![1, 2, 3, 4]).unwrap();
    assert!(matches!(
        ring.push_frame(&wrong_rate).unwrap_err(),
        AudioError::FormatMismatch { .. }
    ));

    let wrong_channels = AudioFrame::new(0, 0, 48_000, 1, vec![1, 2]).unwrap();
    assert!(matches!(
        ring.push_frame(&wrong_channels).unwrap_err(),
        AudioError::FormatMismatch { .. }
    ));

    assert!(matches!(
        ring.push_pcm(&[1, 2, 3]).unwrap_err(),
        UsbError::Uac2Format { .. }
    ));
    let mut unaligned = [0u8; 3];
    assert!(matches!(
        ring.pop_pcm(&mut unaligned).unwrap_err(),
        UsbError::Uac2Format { .. }
    ));
}

#[test]
fn uac2_ring_accounts_for_overrun_backpressure_and_underrun() {
    use ozma_audio::{Uac2AudioRing, Uac2RingOverflowPolicy};
    use ozma_usb::Uac2SampleSize;

    let format = Uac2PcmFormat {
        sample_rate: 48_000,
        channels: 2,
        sample_size: Uac2SampleSize::S16,
    };
    let frame_bytes = format.frame_bytes(); // 4 bytes

    // DropOldest policy: capacity = 2 frames (8 bytes), push 3 frames (12 bytes).
    let drop_ring =
        Uac2AudioRing::new(format, frame_bytes * 2, Uac2RingOverflowPolicy::DropOldest).unwrap();
    let mut empty_buf = vec![0u8; frame_bytes];
    assert_eq!(drop_ring.pop_pcm(&mut empty_buf).unwrap(), 0);
    assert_eq!(drop_ring.stats().underrun_events, 1);

    drop_ring.push_pcm(&[1, 1, 1, 1, 2, 2, 2, 2]).unwrap();
    drop_ring.push_pcm(&[3, 3, 3, 3]).unwrap();
    let stats = drop_ring.stats();
    assert_eq!(stats.overrun_events, 1);
    assert_eq!(stats.dropped_bytes, frame_bytes as u64);
    assert_eq!(stats.dropped_frames, 1);
    assert_eq!(drop_ring.available_frames(), 2);

    let mut two_frames = vec![0u8; frame_bytes * 2];
    assert_eq!(drop_ring.pop_pcm(&mut two_frames).unwrap(), frame_bytes * 2);
    assert_eq!(two_frames, vec![2, 2, 2, 2, 3, 3, 3, 3]);

    // Backpressure policy: capacity = 2 frames (8 bytes), write 3 frames -> accepts 2, returns 0 on next.
    let bp_ring = Uac2AudioRing::new(
        format,
        frame_bytes * 2,
        Uac2RingOverflowPolicy::Backpressure,
    )
    .unwrap();
    assert_eq!(bp_ring.push_pcm(&[1; 12]).unwrap(), 8);
    assert_eq!(bp_ring.push_pcm(&[2; 4]).unwrap(), 0);
    let bp_stats = bp_ring.stats();
    assert_eq!(bp_stats.overrun_events, 2);
    assert_eq!(bp_stats.dropped_bytes, 0);
    assert_eq!(bp_ring.available_frames(), 2);

    // Short read accounting when fewer frames are available than requested.
    let mut three_frames = vec![0u8; frame_bytes * 3];
    assert_eq!(bp_ring.pop_pcm(&mut three_frames).unwrap(), frame_bytes * 2);
    assert_eq!(bp_ring.stats().short_reads, 1);
}
