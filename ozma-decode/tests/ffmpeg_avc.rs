// SPDX-License-Identifier: AGPL-3.0-only
#![cfg(feature = "ffmpeg-avc")]
use ozma_decode::{DecodeError, DecodeMeta, FfmpegAvc, H264Decoder, VideoDecoder};
use ozma_encode::H264SoftwareEncoder;
use ozma_media::{Encoder, Frame, FrameFormat};
use ozma_protocol::{Codec, MediaFormat};

#[tokio::test]
async fn identical_planes_metadata_and_private_recovery() {
    let input = FrameFormat::rgb24(318, 242);
    let mut encoder =
        H264SoftwareEncoder::new(input, MediaFormat::new(Codec::H264, 318, 242, 30, 2000)).unwrap();
    let mut reference = H264Decoder::new().unwrap();
    let mut decoder = FfmpegAvc::new().unwrap();
    let mut recovering = FfmpegAvc::new().unwrap();
    assert_eq!(decoder.dimensions(), None);
    for seq in 0..16u64 {
        if seq == 8 {
            encoder.request_keyframe().await.unwrap();
        }
        let mut data = vec![32; 318 * 242 * 3];
        for y in 12..64 {
            let start = (y * 318 + seq as usize * 4) * 3;
            for p in data[start..start + 96].as_chunks_mut::<3>().0 {
                p.copy_from_slice(&[220, 37, 88]);
            }
        }
        let frame = Frame::with_data(input, seq * 33333, seq, false, data).unwrap();
        let unit = encoder.encode(frame).await.unwrap();
        let meta = DecodeMeta::new(seq * 33333, seq + 70, unit.is_keyframe());
        let expected = reference.decode(unit.data(), meta).await.unwrap().unwrap();
        if seq == 0 {
            let split = unit
                .data()
                .windows(4)
                .position(|b| b[..3] == [0, 0, 1] && b[3] & 31 == 5)
                .unwrap();
            let mut split_decoder = FfmpegAvc::new().unwrap();
            assert!(split_decoder
                .decode(&unit.data()[..split], meta)
                .await
                .unwrap()
                .is_none());
            assert!(split_decoder.flush().await.unwrap().is_empty());
            assert!(
                split_decoder
                    .decode(&unit.data()[split..], meta)
                    .await
                    .unwrap()
                    .unwrap()
                    == expected
            );
        }
        let got = decoder.decode(unit.data(), meta).await.unwrap().unwrap();
        assert!(got == expected);
        if seq == 4 {
            assert!(recovering.decode(&[0, 0, 1, 0x65], meta).await.is_err());
        }
        if (4..8).contains(&seq) {
            assert!(!unit.is_keyframe());
            assert!(recovering.decode(unit.data(), meta).await.is_err());
        } else {
            assert!(recovering.decode(unit.data(), meta).await.unwrap().unwrap() == expected);
        }
    }
    assert_eq!(decoder.dimensions(), Some((318, 242)));
    assert_eq!(decoder.stats().frames(), 16);
    assert_eq!(recovering.stats().errors, 5);
    assert!(decoder.flush().await.unwrap().is_empty());
    decoder.stop().await.unwrap();
    decoder.stop().await.unwrap();
    assert!(matches!(
        decoder.decode(&[], DecodeMeta::new(0, 0, false)).await,
        Err(DecodeError::Closed { .. })
    ));
}
