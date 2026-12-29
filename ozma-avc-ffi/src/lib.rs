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
