// SPDX-License-Identifier: AGPL-3.0-only
//! One authenticated OVT1 stream per receiver. Replace it on grant or epoch change.
use wasm_bindgen::prelude::*;

// Share the wire parser and its validation rules without linking native media.
#[allow(dead_code)]
#[path = "../../ozma-video/src/temporal.rs"]
mod codec;

#[wasm_bindgen]
pub struct TemporalReceiver {
    width: u16,
    height: u16,
    epoch: u64,
    revision: u64,
    sequence: u64,
    pixels: Vec<u8>,
}

#[wasm_bindgen]
impl TemporalReceiver {
    #[wasm_bindgen(constructor)]
    pub fn new(width: u16, height: u16, epoch: u64, revision: u64) -> Result<Self, String> {
        if !(1..=8192).contains(&width)
            || !(1..=8192).contains(&height)
            || usize::from(width) * usize::from(height) * 4 > 64 * 1024 * 1024
        {
            return Err("invalid RGBA8 dimensions".into());
        }
        Ok(Self {
            width,
            height,
            epoch,
            revision,
            sequence: 0,
            pixels: Vec::new(),
        })
    }

    /// A complete authenticated refresh can skip missing frames.
    pub fn seed(&mut self, sequence: u64, rgba: &[u8]) -> Result<(), String> {
        if sequence <= self.sequence {
            return Err("stale reference".into());
        }
        if rgba.len() != usize::from(self.width) * usize::from(self.height) * 4 {
            return Err("invalid reference length".into());
        }
        self.pixels.clear();
        self.pixels.extend_from_slice(rgba);
        self.sequence = sequence;
        Ok(())
    }

    /// Authenticate the packet and check the current grant before calling.
    pub fn apply(&mut self, next: u64, packet: &[u8]) -> Result<Vec<u8>, String> {
        let reference = codec::Reference {
            width: self.width,
            height: self.height,
            epoch: self.epoch,
            revision: self.revision,
            sequence: self.sequence,
            rgba: &self.pixels,
        };
        let authority = codec::Authority {
            epoch: self.epoch,
            revision: self.revision,
            allowed: true,
            confirmed: Some(self.sequence),
            next,
        };
        let frame = codec::decode(reference, authority, packet)
            .map_err(|error| format!("OVT1: {error:?}"))?;
        self.pixels.copy_from_slice(&frame);
        self.sequence = next;
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_and_sequence_limits() {
        for (w, h) in [(0, 1), (1, 8193), (8192, 2049)] {
            assert!(TemporalReceiver::new(w, h, 1, 1).is_err());
        }
        let mut rx = TemporalReceiver::new(1, 1, 1, 1).unwrap();
        assert!(rx.seed(0, &[0; 4]).is_err());
        rx.seed(1, &[0; 4]).unwrap();
        rx.seed(u64::MAX, &[1; 4]).unwrap();
        assert!(rx.seed(1, &[0; 4]).is_err());
        assert!(rx.apply(0, &[]).is_err());
        assert_eq!(rx.sequence, u64::MAX);
        assert_eq!(rx.pixels, [1; 4]);
    }

    #[test]
    fn native_motion_packet_is_transactional() {
        let base: Vec<u8> = (0..132).collect();
        let mut target = base.clone();
        target.copy_within(4.., 0);
        let epoch = (1 << 63) + 3;
        let reference = codec::Reference {
            width: 33,
            height: 1,
            epoch,
            revision: 7,
            sequence: 1,
            rgba: &base,
        };
        let authority = codec::Authority {
            epoch,
            revision: 7,
            allowed: true,
            confirmed: Some(1),
            next: 2,
        };
        let packet = codec::encode(reference, authority, &target, usize::MAX)
            .unwrap()
            .unwrap();
        assert_eq!(&packet[57..], &[3, 1, 0, 0]);
        let mut rx = TemporalReceiver::new(33, 1, epoch, 7).unwrap();
        assert!(rx.apply(2, &packet).is_err());
        rx.seed(1, &base).unwrap();
        assert!(rx.seed(1, &target).is_err());
        assert!(rx.seed(2, &target[1..]).is_err());
        assert!(rx.apply(3, &packet).is_err());
        for i in 0..packet.len() {
            let mut bad = packet.clone();
            bad[i] ^= 1;
            assert!(rx.apply(2, &bad).is_err(), "byte {i}");
        }
        assert_eq!(rx.apply(2, &packet).unwrap(), target);
        assert!(rx.apply(2, &packet).is_err());
        assert_eq!(rx.pixels, target);
    }
}
