// SPDX-License-Identifier: AGPL-3.0-only
use ozma_rtp::{DepacketizerConfig, H264Depacketizer, H264Packetizer, PacketizerConfig};
use std::io::{self, Read, Write};

#[allow(dead_code)]
#[path = "../../../ozma-webrtc/src/sdp.rs"]
mod sdp;

fn main() {
    let mut offer = String::new();
    io::stdin().read_to_string(&mut offer).unwrap();
    let Some(pt @ 96..=127) = sdp::offered_payload_type(&offer, "video", "H264") else {
        std::process::exit(2);
    };
    let Some(file) = std::env::args().nth(1) else {
        println!("{pt}");
        return;
    };
    // Input is exactly one Annex B IDR access unit.
    let mut tx = H264Packetizer::with_config(
        42,
        PacketizerConfig {
            payload_type: pt,
            ..Default::default()
        },
    )
    .unwrap();
    let mut rx = H264Depacketizer::with_config(DepacketizerConfig {
        payload_type: Some(pt),
        ..Default::default()
    });
    let packets = tx
        .packetize(&std::fs::read(file).unwrap(), 90000, true)
        .unwrap();
    assert!(packets.iter().any(|p| p[12] & 31 == 28));
    for (i, packet) in packets.iter().enumerate() {
        assert_eq!(packet[1] & 127, pt);
        let unit = rx.push(packet).unwrap();
        assert_eq!(unit.is_some(), i + 1 == packets.len());
        if let Some(unit) = unit {
            assert!(unit.keyframe);
            assert_eq!(unit.timestamp, 90000);
            io::stdout().write_all(&unit.data).unwrap();
        }
    }
}
