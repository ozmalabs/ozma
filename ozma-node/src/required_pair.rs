// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! One video output, two mandatory pinned sources. No cached or substitute tiles.

use ozma_media::{CaptureSource, Frame, FrameFormat, MediaError, PixelFormat};
use ozma_protocol::ApiError;
use std::time::Duration;

type Source = Box<dyn CaptureSource>;

struct Pair {
    left: Source,
    right: Source,
    inputs: [FrameFormat; 2],
    output: FrameFormat,
    ended: bool,
}

pub(crate) fn open(left: Source, right: Source) -> Result<Source, ApiError> {
    let inputs = [left.format(), right.format()];
    if left.id() == right.id()
        || inputs.iter().any(|f| {
            !matches!(
                f.pixel_format,
                PixelFormat::Rgb24
                    | PixelFormat::Bgra
                    | PixelFormat::Yuyv
                    | PixelFormat::Nv12
                    | PixelFormat::Mjpeg
            ) || !(1..=4096).contains(&f.width)
                || !(1..=2160).contains(&f.height)
        })
    {
        return Err(ApiError::invalid(
            "Pair requires distinct bounded RGB, YUV or MJPEG sources",
        ));
    }
    let width = inputs[0].width + inputs[1].width;
    let height = inputs[0].height.max(inputs[1].height);
    if width > 4096 {
        return Err(ApiError::invalid("Combined capture exceeds 4096 pixels"));
    }
    let output = FrameFormat::rgb24(width.next_multiple_of(2), height.next_multiple_of(2));
    Ok(Box::new(Pair {
        left,
        right,
        inputs,
        output,
        ended: false,
    }))
}

impl Pair {
    async fn read(&mut self) -> Result<Frame, MediaError> {
        let (left, right) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::try_join!(self.left.next_frame(), self.right.next_frame())
        })
        .await
        .map_err(|_| MediaError::Capture {
            id: self.id().into(),
            message: "Required frame timed out".into(),
        })??;
        let stride = self.output.width as usize * 3;
        let mut data = vec![0; stride * self.output.height as usize];
        let mut offset = 0;
        for (input, frame) in self.inputs.iter().zip([&left, &right]) {
            let valid_size = match input.pixel_format {
                PixelFormat::Mjpeg => frame.len() <= 32 * 1024 * 1024,
                format => format.nominal_len(input.width, input.height) == Some(frame.len()),
            };
            if frame.format() != *input || !valid_size {
                return Err(MediaError::InvalidFormat(
                    "Required capture changed layout".into(),
                ));
            }
            let row = input.width as usize * 3;
            let converted;
            let rgb = if input.pixel_format == PixelFormat::Rgb24 {
                frame.data()
            } else {
                converted = ozma_encode::to_rgb24(*input, frame.data())
                    .map_err(|error| MediaError::InvalidFormat(error.to_string()))?;
                &converted
            };
            for (src, dst) in rgb.chunks_exact(row).zip(data.chunks_exact_mut(stride)) {
                dst[offset..offset + row].copy_from_slice(src);
            }
            offset += row;
        }
        Frame::with_data(
            self.output,
            left.pts_micros().max(right.pts_micros()),
            left.sequence(),
            left.is_keyframe() && right.is_keyframe(),
            data,
        )
    }
}

#[async_trait::async_trait]
impl CaptureSource for Pair {
    fn id(&self) -> &str {
        "required-pair"
    }
    fn format(&self) -> FrameFormat {
        self.output
    }
    async fn next_frame(&mut self) -> Result<Frame, MediaError> {
        if self.ended {
            return Err(MediaError::EndOfStream);
        }
        let result = self.read().await;
        if result.is_err() {
            let _ = self.stop().await;
        }
        result
    }
    async fn stop(&mut self) -> Result<(), MediaError> {
        if self.ended {
            return Ok(());
        }
        self.ended = true;
        let (a, b) = tokio::join!(self.left.stop(), self.right.stop());
        a.and(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    struct Tile(&'static str, FrameFormat, Option<Vec<u8>>, Arc<AtomicUsize>);

    #[async_trait::async_trait]
    impl CaptureSource for Tile {
        fn id(&self) -> &str {
            self.0
        }
        fn format(&self) -> FrameFormat {
            self.1
        }
        async fn next_frame(&mut self) -> Result<Frame, MediaError> {
            Frame::with_data(
                self.1,
                1,
                1,
                true,
                self.2.take().ok_or(MediaError::EndOfStream)?,
            )
        }
        async fn stop(&mut self) -> Result<(), MediaError> {
            self.3.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn camera_mjpeg_converts_to_rgb_beside_the_window() {
        let stops = Arc::new(AtomicUsize::new(0));
        let camera = ozma_encode::encode_jpeg_rgb(&[230; 12], 2, 2, 95).unwrap();
        let a = Tile(
            "window",
            FrameFormat::rgb24(2, 2),
            Some(vec![20; 12]),
            stops.clone(),
        );
        let b = Tile(
            "camera",
            FrameFormat::new(PixelFormat::Mjpeg, 2, 2),
            Some(camera),
            stops,
        );
        let mut pair = open(Box::new(a), Box::new(b)).unwrap();
        let picture = pair.next_frame().await.unwrap();
        for row in picture.data().chunks_exact(12) {
            assert_eq!(&row[..6], &[20; 6]);
            assert!(row[6..].iter().all(|c| *c > 220));
        }
    }

    #[tokio::test]
    async fn combined_pixels_are_separate_and_padding_is_black() {
        let stops = Arc::new(AtomicUsize::new(0));
        let a = Tile(
            "window",
            FrameFormat::rgb24(1, 2),
            Some(vec![255, 0, 0, 0, 255, 0]),
            stops.clone(),
        );
        let b = Tile(
            "camera",
            FrameFormat::new(PixelFormat::Bgra, 1, 1),
            Some(vec![255, 0, 0, 255]),
            stops.clone(),
        );
        let mut pair = open(Box::new(a), Box::new(b)).unwrap();
        assert_eq!(
            pair.next_frame().await.unwrap().data(),
            &[255, 0, 0, 0, 0, 255, 0, 255, 0, 0, 0, 0]
        );
        assert!(pair.next_frame().await.is_err());
        pair.stop().await.unwrap();
        assert_eq!(stops.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn either_missing_or_malformed_tile_stops_both_before_publication() {
        for invalid in [None, Some(vec![0])] {
            for reverse in [false, true] {
                let stops = Arc::new(AtomicUsize::new(0));
                let a = Box::new(Tile(
                    "first",
                    FrameFormat::rgb24(2, 2),
                    Some(vec![127; 12]),
                    stops.clone(),
                ));
                let b = Box::new(Tile(
                    "second",
                    FrameFormat::rgb24(2, 2),
                    invalid.clone(),
                    stops.clone(),
                ));
                let mut pair = if reverse { open(b, a) } else { open(a, b) }.unwrap();
                assert!(pair.next_frame().await.is_err());
                assert!(matches!(
                    pair.next_frame().await,
                    Err(MediaError::EndOfStream)
                ));
                assert_eq!(stops.load(Ordering::SeqCst), 2);
            }
        }
    }
}
