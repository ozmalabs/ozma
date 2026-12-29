// SPDX-License-Identifier: AGPL-3.0-only
#![cfg(feature = "native")]
use std::{ffi::c_void, ptr::NonNull};
unsafe extern "C" {
    fn oz_avc_open() -> *mut c_void;
    fn oz_avc_free(d: *mut c_void);
    fn oz_avc_decode(
        d: *mut c_void,
        data: *const u8,
        len: i32,
        tag: i64,
        w: *mut i32,
        h: *mut i32,
    ) -> i32;
    fn oz_avc_copy(d: *mut c_void, plane: i32, dst: *mut u8, len: usize) -> i32;
    fn oz_nvenc_open(
        index: u8,
        width: u32,
        height: u32,
        fps: u32,
        kbps: u32,
        out: *mut *mut c_void,
    ) -> i32;
    fn oz_nvenc_encode(
        encoder: *mut c_void,
        src: *const u8,
        len: usize,
        force: i32,
        out: *mut *const u8,
    ) -> i32;
    fn oz_nvenc_free(encoder: *mut c_void);
}

/// Persistent H.264 encoder owned by the thread that opened it.
pub struct Nvenc(NonNull<c_void>);

impl Nvenc {
    pub fn open(index: u8, width: u32, height: u32, fps: u32, kbps: u32) -> Result<Self, i32> {
        let mut encoder = std::ptr::null_mut();
        // SAFETY: C validates the parameters and transfers ownership only on success.
        let rc = unsafe { oz_nvenc_open(index, width, height, fps, kbps, &mut encoder) };
        if rc < 0 {
            return Err(rc);
        }
        NonNull::new(encoder).map(Self).ok_or(-1)
    }

    /// Encode tightly packed I420 as one Annex B access unit. `force` requests an IDR.
    pub fn encode(&mut self, i420: &[u8], force: bool) -> Result<Vec<u8>, i32> {
        let mut data = std::ptr::null();
        // SAFETY: C checks the exact input length and copies into its own frame.
        let size = unsafe {
            oz_nvenc_encode(
                self.0.as_ptr(),
                i420.as_ptr(),
                i420.len(),
                force.into(),
                &mut data,
            )
        };
        if size <= 0 {
            return Err(size);
        }
        // SAFETY: C returned a non-null, bounded packet owned by this encoder.
        // Copy it while the exclusive borrow prevents packet reuse or destruction.
        Ok(unsafe { std::slice::from_raw_parts(data, size as usize) }.to_vec())
    }
}

impl Drop for Nvenc {
    fn drop(&mut self) {
        // SAFETY: this is the sole owner of the live encoder.
        unsafe { oz_nvenc_free(self.0.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::Nvenc;

    #[test]
    #[ignore = "requires a designated NVIDIA encoder at ordinal 0"]
    fn consecutive_refreshes_are_independently_decodable() {
        let mut encoder = Nvenc::open(0, 640, 480, 60, 2000).unwrap();
        let mut pixels = vec![128; 640 * 480 * 3 / 2];
        assert!(encoder.encode(&pixels[..pixels.len() - 1], true).is_err());
        for i in 0..12 {
            let luma = if i % 2 == 0 { 32 } else { 210 };
            pixels[..640 * 480].fill(luma);
            let unit = encoder.encode(&pixels, true).unwrap();
            let mut decoder = super::Decoder::open().unwrap();
            let picture = decoder.decode(&unit, i).unwrap();
            assert_eq!((picture.width, picture.height), (640, 480));
            assert!(picture.planes[0][320].abs_diff(luma) <= 4);
        }
    }

    #[test]
    fn rejects_invalid_profiles_before_opening_device() {
        for (width, height, fps, rate) in [
            (0, 1080, 60, 2000),
            (1920, 1079, 60, 2000),
            (1922, 1080, 60, 2000),
            (1920, 1080, 0, 2000),
            (1920, 1080, 61, 2000),
            (1920, 1080, 60, 100001),
        ] {
            assert!(Nvenc::open(0, width, height, fps, rate).is_err());
        }
    }
}

pub struct Decoder(NonNull<c_void>);
// SAFETY: the software context has no thread affinity and is exclusively owned.
unsafe impl Send for Decoder {}
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub planes: [Vec<u8>; 3],
}
impl Decoder {
    pub fn open() -> Option<Self> {
        // SAFETY: a successful call transfers sole ownership to Decoder.
        NonNull::new(unsafe { oz_avc_open() }).map(Self)
    }
    pub fn decode(&mut self, bytes: &[u8], tag: i64) -> Option<Picture> {
        if bytes.is_empty() || bytes.len() > 8 * 1024 * 1024 {
            return None;
        }
        let (mut w, mut h) = (0, 0);
        // SAFETY: the context is live and exclusive; C copies this bounded slice
        // into a padded packet and writes to two distinct stack integers.
        if unsafe {
            oz_avc_decode(
                self.0.as_ptr(),
                bytes.as_ptr(),
                bytes.len() as i32,
                tag,
                &mut w,
                &mut h,
            )
        } != 0
        {
            return None;
        }
        let n = (w * h) as usize;
        let mut planes = [vec![0; n], vec![0; n / 4], vec![0; n / 4]];
        for (i, p) in planes.iter_mut().enumerate() {
            // SAFETY: C checks the exact plane length and retains no output pointers.
            if unsafe { oz_avc_copy(self.0.as_ptr(), i as i32, p.as_mut_ptr(), p.len()) } != 0 {
                return None;
            }
        }
        Some(Picture {
            width: w as u32,
            height: h as u32,
            planes,
        })
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: one free for the owned non-null context.
        unsafe { oz_avc_free(self.0.as_ptr()) }
    }
}
