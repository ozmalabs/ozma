// SPDX-License-Identifier: AGPL-3.0-only
//! Local synthetic AVC and byte-exact I420 oracle for receiver qualification.
use ozma_decode::{DecodeMeta, H264Decoder, VideoDecoder};
use ozma_encode::H264SoftwareEncoder;
use ozma_media::{Encoder, Frame, FrameFormat};
use ozma_protocol::{Codec, MediaFormat};
use std::{
    fs::File,
    io::{BufWriter, Write},
    time::Instant,
};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<_> = std::env::args().collect();
    let mut out = BufWriter::new(File::create_new(&args[1]).unwrap());
    let runs: u32 = args[2].parse().unwrap();
    let format = FrameFormat::rgb24(1920, 1080);
    let mut encoder =
        H264SoftwareEncoder::new(format, MediaFormat::new(Codec::H264, 1920, 1080, 30, 2000))
            .unwrap();
    let mut packets = Vec::new();
    for seq in 0..24u64 {
        let mut rgb = vec![0; 1920 * 1080 * 3];
        for (i, pixel) in rgb.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let (x, y) = (i % 1920, i / 1920);
            let left = seq as usize * 55;
            let color = if (left..left + 480).contains(&x) && (180..800).contains(&y) {
                [213, 39, (x / 8) as u8]
            } else if (y % 40) < 5 && x % 90 < 75 {
                [20, 137, 210]
            } else {
                [(x / 8) as u8, (y / 5) as u8, 140]
            };
            pixel.copy_from_slice(&color);
        }
        if seq == 12 {
            encoder.request_keyframe().await.unwrap();
        }
        let frame = Frame::with_data(format, seq * 33333, seq, false, rgb).unwrap();
        let packet = encoder.encode(frame).await.unwrap();
        assert!(seq != 0 && seq != 12 || packet.is_keyframe());
        packets.push(packet);
    }
    let mut oracle = Vec::new();
    println!("provider,run,seq,key,open_us,decode_us");
    for run in 0..runs {
        let start = Instant::now();
        let mut decoder = H264Decoder::new().unwrap();
        let open = start.elapsed().as_micros();
        for (i, packet) in packets.iter().enumerate() {
            let meta =
                DecodeMeta::new(packet.pts_micros(), packet.sequence(), packet.is_keyframe());
            let start = Instant::now();
            let frame = decoder.decode(packet.data(), meta).await.unwrap().unwrap();
            let elapsed = start.elapsed().as_micros();
            if run == 0 {
                out.write_all(&(packet.data().len() as u32).to_be_bytes())
                    .unwrap();
                out.write_all(&[u8::from(packet.is_keyframe())]).unwrap();
                out.write_all(packet.data()).unwrap();
                for plane in [&frame.yuv.y, &frame.yuv.u, &frame.yuv.v] {
                    out.write_all(plane).unwrap();
                }
                oracle.push(frame.yuv);
            } else {
                assert!(frame.yuv == oracle[i]);
            }
            println!(
                "openh264,{run},{i},{},{open},{elapsed}",
                u8::from(packet.is_keyframe())
            );
        }
    }
    out.flush().unwrap();
}
