// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Local regional forwarding exercise. Only synthetic media and pinned loopback peers.
use super::send_video_frame;
use ozma_client::VideoAssembler;
use ozma_decode::{DecodeMeta, H264Decoder, VideoDecoder};
use ozma_encode::H264SoftwareEncoder;
use ozma_media::{
    composition::Surface, video_plan::Format, EncodedFrame, Encoder, Frame, FrameFormat,
};
use ozma_protocol::{Codec, MediaFormat};
use ozma_transport::{
    quic::{QuicClient, QuicServer, QuicTransport},
    ChannelId, ChannelMap, SessionTransport, TransportEvent,
};
use ozma_video::{
    conference::{mix_minus, Block, Gallery, Grants},
    distribution::{Failures, Link, Registry, Report, Request},
    publications as live, retention as dvr,
};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

struct Hop {
    tx: QuicTransport,
    rx: QuicTransport,
    _listener: QuicServer,
    assembler: VideoAssembler,
}
impl Hop {
    async fn open() -> Self {
        let server = QuicServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let client = async {
            let tx = QuicClient::connect(
                server.local_addr().unwrap(),
                "localhost",
                server.certificate_der(),
                ChannelMap::default_session(),
            )
            .await
            .unwrap();
            // Establish the fixture's control stream once before any subscription.
            tx.send(ChannelId::CONTROL, vec![1].into()).await.unwrap();
            tx
        };
        let (tx, rx) = tokio::join!(client, server.accept());
        let mut rx = rx.unwrap();
        assert!(matches!(
            rx.recv().await,
            TransportEvent::Payload {
                channel: ChannelId::CONTROL,
                ..
            }
        ));
        Self {
            tx,
            rx,
            _listener: server,
            assembler: VideoAssembler::new(1 << 20, 4),
        }
    }
    async fn forward(&mut self, f: &EncodedFrame, allowed: impl Fn() -> bool) -> EncodedFrame {
        send_video_frame(&self.tx, f, allowed).await.unwrap();
        loop {
            let TransportEvent::Datagram {
                channel: ChannelId::VIDEO,
                payload,
            } = self.rx.recv().await
            else {
                panic!("video expected")
            };
            if let Some(packet) = self.assembler.push(&payload).unwrap() {
                assert_eq!(packet.sequence, f.sequence());
                assert_eq!(packet.keyframe, f.is_keyframe());
                return EncodedFrame::new(
                    f.format().clone(),
                    f.pts_micros(),
                    packet.sequence,
                    packet.keyframe,
                    packet.data,
                )
                .unwrap();
            }
        }
    }
}

#[tokio::test]
async fn regional_forward_replay_and_switch() {
    tokio::time::timeout(Duration::from_secs(15), exercise())
        .await
        .unwrap();
}

async fn exercise() {
    let mut reg = Registry::default();
    let request = Request {
        source: 1,
        grant: 7,
        now_ms: 100,
        max_age_ms: 100,
        bps: 1_000_000,
        end_to_end: false,
    };
    for (site, targets) in [
        (1, vec![2, 3]),
        (2, vec![4, 5]),
        (3, vec![4, 5]),
        (4, vec![]),
        (5, vec![]),
    ] {
        assert!(reg.update(Report {
            site,
            grant: 7,
            revision: 1,
            observed_ms: 90,
            expires_ms: 200,
            ingress_bps: request.bps,
            egress_bps: 2 * request.bps,
            publish: site == 1,
            relay: site == 2 || site == 3,
            view: site >= 4,
            opaque_forward: false,
            links: targets
                .into_iter()
                .map(|to| Link {
                    to,
                    cost: if to == 3 { 4 } else { 1 },
                    free_bps: request.bps,
                    encrypted: true
                })
                .collect()
        }));
    }
    let mut tree = reg.plan(request, &[4, 5]);
    let mut hops = BTreeMap::new();
    for edge in [(1, 2), (1, 3), (2, 4), (2, 5), (3, 4), (3, 5)] {
        hops.insert(edge, Hop::open().await);
    }
    let scope = dvr::Scope {
        tenant: 7,
        publication: 1,
        rendition: 0,
        publisher_epoch: 1,
    };
    let mut cache = dvr::Recording::new(
        scope,
        dvr::Limits {
            frames: 16,
            payload_bytes: 1 << 20,
            window_us: 1_000_000,
        },
        2_000_000,
    )
    .unwrap();
    let rendition = live::Rendition {
        id: 0,
        codec: Format::Avc,
        config: 1,
    };
    let mut publication = live::Publication::new(
        live::Limits {
            viewers: 2,
            units_per_rendition: 16,
            bytes_per_rendition: 1 << 20,
        },
        &[rendition],
    )
    .unwrap();
    let mut decoders = BTreeMap::new();
    for viewer in [4, 5] {
        publication
            .subscribe(live::Grant {
                viewer,
                rendition,
                ceiling: Default::default(),
                first: 0,
            })
            .unwrap();
        decoders.insert(viewer, H264Decoder::new().unwrap());
    }
    let mut encoder = H264SoftwareEncoder::new(
        FrameFormat::rgb24(160, 96),
        MediaFormat::new(Codec::H264, 160, 96, 30, 1000),
    )
    .unwrap();
    let mut results = Vec::new();
    let mut upstream = 0;
    let mut failed = Failures::default();
    for seq in 0..12u64 {
        let request = Request {
            now_ms: 100 + seq,
            ..request
        };
        if seq == 6 {
            failed.sites.insert(2);
            assert!(!reg.permits(request, &tree, 4, &failed));
            tree = reg.failover(request, &[4, 5], &failed);
            encoder.request_keyframe().await.unwrap();
        }
        let relay = if seq < 6 { 2 } else { 3 };
        assert_eq!(
            tree.parent,
            BTreeMap::from([(relay, 1), (4, relay), (5, relay)])
        );
        let now = seq * 33333;
        let mut rgb = vec![41; 160 * 96 * 3];
        for y in 0..32 {
            let x = (y * 160 + seq as usize * 5) * 3;
            rgb[x..x + 96].fill(215);
        }
        let source = Frame::with_data(FrameFormat::rgb24(160, 96), now, seq, false, rgb).unwrap();
        let encoded = encoder.encode(source).await.unwrap();
        if seq == 0 || seq == 6 {
            assert!(encoded.is_keyframe());
        }
        let arrived = hops
            .get_mut(&(1, relay))
            .unwrap()
            .forward(&encoded, || {
                tree.parent[&relay] == 1 && reg.permits(request, &tree, 4, &failed)
            })
            .await;
        assert_eq!(arrived, encoded);
        upstream += 1;
        let parent = if arrived.is_keyframe() {
            None
        } else {
            Some(seq - 1)
        };
        cache.push(scope, now, &arrived, parent).unwrap();
        publication
            .publish(
                rendition,
                live::Unit {
                    sequence: seq,
                    layer: Default::default(),
                    references: parent.into_iter().collect(),
                    payload: Arc::from(arrived.data()),
                },
            )
            .unwrap();
        for viewer in [4, 5] {
            let live::Poll::Ready { unit, receipt, .. } = publication.poll(viewer).unwrap() else {
                panic!("missing unit")
            };
            if viewer == 5 && seq == 11 {
                assert!(publication.revoke(viewer));
                assert!(!publication.current(&receipt));
                assert!(
                    send_video_frame(&hops[&(relay, viewer)].tx, &arrived, || publication
                        .current(&receipt))
                    .await
                    .is_err()
                );
                continue;
            }
            let outgoing = EncodedFrame::new(
                arrived.format().clone(),
                now,
                unit.sequence,
                unit.references.is_empty(),
                unit.payload.to_vec(),
            )
            .unwrap();
            let received = hops
                .get_mut(&(relay, viewer))
                .unwrap()
                .forward(&outgoing, || {
                    publication.current(&receipt) && reg.permits(request, &tree, viewer, &failed)
                })
                .await;
            let picture = decoders
                .get_mut(&viewer)
                .unwrap()
                .decode(
                    received.data(),
                    DecodeMeta::new(now, seq, received.is_keyframe()),
                )
                .await
                .unwrap()
                .unwrap();
            publication.finish(&receipt, true).unwrap();
            if viewer == 4 {
                results.push(picture);
            } else {
                assert!(picture == results[seq as usize]);
            }
        }
    }
    assert_eq!(upstream, 12);
    let mut cursor = cache.rewind(scope, 400000, 7 * 33333).unwrap();
    let mut replay = H264Decoder::new().unwrap();
    let mut replayed = 0;
    while let dvr::Playback::Frame(f) = cache.next(scope, 400000, &mut cursor).unwrap() {
        let pic = replay
            .decode(
                f.data(),
                DecodeMeta::new(f.pts_micros(), f.sequence(), f.is_keyframe()),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(pic == results[f.sequence() as usize]);
        replayed += 1;
    }
    assert_eq!(replayed, 6);
    cache.revoke();
    assert_eq!(cache.usage().payload_bytes, 0);
    assert!(cache.next(scope, 400000, &mut cursor).is_err());
    let grants = Grants {
        recipient: 4,
        compose: [1].into(),
        mix: [1].into(),
    };
    let audio = BTreeMap::from([
        (
            1,
            Block {
                start: 0,
                samples: &[3, 4],
            },
        ),
        (
            4,
            Block {
                start: 0,
                samples: &[9, 9],
            },
        ),
    ]);
    let mix = mix_minus(&grants, &audio, 0, 2, 0).unwrap();
    assert_eq!(mix.samples, [3, 4]);
    let frames = BTreeMap::from([(
        1,
        Surface::new(160, 96, results.last().unwrap().to_rgba()).unwrap(),
    )]);
    let mut gallery = Gallery::new(1 << 20);
    let speaker = [mix.speaker.unwrap()];
    assert_eq!(
        gallery
            .render(&grants, &[&speaker], &frames)
            .unwrap()
            .surface
            .dimensions(),
        (160, 96)
    );
}
