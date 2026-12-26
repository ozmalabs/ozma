// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Linux fbdev and non-exclusive evdev. See FRAMEBUFFER.md.
use crate::Key;
use std::{
    env,
    fs::{File, OpenOptions},
    io::{self, Read},
    mem::size_of,
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::PathBuf,
};

const W: usize = 1280;
const H: usize = 720;

// linux/fb.h. Keep native unsigned long alignment on both ARM32 and LP64.
#[repr(C)]
#[derive(Default)]
struct Fixed {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    len: u32,
    kind: u32,
    aux: u32,
    visual: u32,
    steps: [u16; 3],
    stride: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

#[repr(C)]
#[derive(Default)]
struct Variable {
    w: u32,
    h: u32,
    vw: u32,
    vh: u32,
    x: u32,
    y: u32,
    bits: u32,
    gray: u32,
    // red, green, blue, transparency: (offset, length, msb_right)
    channels: [[u32; 3]; 4],
    nonstd: u32,
    timing: [u32; 13],
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

#[derive(Debug, PartialEq)]
struct Screen {
    w: usize,
    h: usize,
    start: u64,
    stride: u64,
    bytes: usize,
    bgr: bool,
    alpha: bool,
    rotation: u16,
}

impl Screen {
    fn query(file: &File, rotation: u16) -> Result<Self, String> {
        let mut f = Fixed::default();
        let mut v = Variable::default();
        // SAFETY: FBIOGET_FSCREENINFO and FBIOGET_VSCREENINFO write the
        // corresponding native C structures; the descriptor stays open.
        unsafe {
            if libc::ioctl(file.as_raw_fd(), 0x4602, &mut f) < 0
                || libc::ioctl(file.as_raw_fd(), 0x4600, &mut v) < 0
            {
                return Err(format!("fbdev screen info: {}", io::Error::last_os_error()));
            }
        }
        Self::new(f, v, rotation)
    }

    fn new(f: Fixed, v: Variable, rotation: u16) -> Result<Self, String> {
        if !matches!(rotation, 0 | 90 | 180 | 270) || v.rotate != 0 {
            return Err("Require unrotated fbdev mode and OZMA_FB_ROTATION=0,90,180 or 270".into());
        }
        if f.kind != 0 || f.visual != 2 || v.gray != 0 || v.nonstd != 0 {
            return Err("Expected packed truecolor fbdev".into());
        }
        let [r, g, b, a] = v.channels;
        let (hi, mid, lo) = match v.bits {
            16 => ([11, 5, 0], [5, 6, 0], [0, 5, 0]),
            32 => ([16, 8, 0], [8, 8, 0], [0, 8, 0]),
            _ => return Err("Expected 16 or 32 bpp".into()),
        };
        if g != mid
            || !((r == hi && b == lo) || (b == hi && r == lo))
            || (a[1] != 0 && !(v.bits == 32 && a == [24, 8, 0]))
        {
            return Err("Unsupported fbdev bitfields".into());
        }
        let bytes = u64::from(v.bits / 8);
        let stride = u64::from(f.stride);
        let right = u64::from(v.x) + u64::from(v.w);
        let bottom = u64::from(v.y) + u64::from(v.h);
        if v.w == 0
            || v.h == 0
            || v.w > 8192
            || v.h > 8192
            || right > u64::from(v.vw)
            || bottom > u64::from(v.vh)
            || right * bytes > stride
            || (bottom - 1) * stride + right * bytes > u64::from(f.len)
        {
            return Err("Invalid or oversized fbdev viewport, stride or memory length".into());
        }
        Ok(Self {
            w: v.w as usize,
            h: v.h as usize,
            start: u64::from(v.y) * stride + u64::from(v.x) * bytes,
            stride,
            bytes: bytes as usize,
            bgr: r == lo,
            alpha: a[1] != 0,
            rotation,
        })
    }

    // Both sampling and hit testing use this inverse clockwise transform.
    fn logical(&self, x: usize, y: usize) -> (usize, usize) {
        let (x, y, w, h) = match self.rotation {
            90 => (y, self.w - 1 - x, self.h, self.w),
            180 => (self.w - 1 - x, self.h - 1 - y, self.w, self.h),
            270 => (self.h - 1 - y, x, self.h, self.w),
            _ => (x, y, self.w, self.h),
        };
        ((2 * x + 1) * W / (2 * w), (2 * y + 1) * H / (2 * h))
    }

    fn render(&self, pixels: &[u32], y: usize, row: &mut [u8]) {
        for (x, dst) in row.chunks_exact_mut(self.bytes).enumerate() {
            let (u, v) = self.logical(x, y);
            let [a, mut r, g, mut b] = pixels[v * W + u].to_be_bytes();
            if self.bgr {
                std::mem::swap(&mut r, &mut b);
            }
            if self.bytes == 2 {
                let rgb = (u16::from(r >> 3) << 11) | (u16::from(g >> 2) << 5) | u16::from(b >> 3);
                dst.copy_from_slice(&rgb.to_ne_bytes());
            } else {
                let rgb = u32::from_be_bytes([if self.alpha { a } else { 0 }, r, g, b]);
                dst.copy_from_slice(&rgb.to_ne_bytes());
            }
        }
    }

    fn offset(&self, y: usize) -> u64 {
        self.start + y as u64 * self.stride
    }
}

fn device(path: PathBuf, display: bool) -> Result<File, String> {
    if !path.is_absolute() {
        return Err("Device paths must be absolute".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .write(display)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let stat = file.metadata().map_err(|e| e.to_string())?;
    if !stat.file_type().is_char_device()
        || libc::major(stat.rdev()) != if display { 29 } else { 13 }
    {
        return Err(format!("Unexpected device: {}", path.display()));
    }
    Ok(file)
}

struct Axis {
    min: i32,
    max: i32,
    value: i32,
}
impl Axis {
    fn query(file: &File, code: u32) -> Result<Self, String> {
        // SAFETY: EVIOCGABS embeds the size of this integer-only result.
        let mut info: libc::input_absinfo = unsafe { std::mem::zeroed() };
        let req = libc::_IOR::<libc::input_absinfo>(b'E' as u32, 0x40 + code);
        if unsafe { libc::ioctl(file.as_raw_fd(), req, &mut info) } < 0 {
            return Err(format!("EVIOCGABS({code}): {}", io::Error::last_os_error()));
        }
        if info.maximum <= info.minimum {
            return Err("Invalid touchscreen axis range".into());
        }
        Ok(Self {
            min: info.minimum,
            max: info.maximum,
            value: info.value,
        })
    }
    fn physical(&self, extent: usize) -> usize {
        let span = i64::from(self.max) - i64::from(self.min);
        let pos = i64::from(self.value.clamp(self.min, self.max)) - i64::from(self.min);
        ((pos * (extent - 1) as i64 + span / 2) / span) as usize
    }
}

struct Touch {
    x: Axis,
    y: Axis,
    pending: bool,
}
impl Touch {
    fn event(&mut self, kind: u16, code: u16, value: i32, screen: &Screen) -> Option<Key> {
        match (kind, code) {
            (3, 0) => self.x.value = value,        // ABS_X
            (3, 1) => self.y.value = value,        // ABS_Y
            (1, 330) => self.pending = value == 1, // BTN_TOUCH
            (0, 0) if std::mem::take(&mut self.pending) => {
                let (x, y) = screen.logical(self.x.physical(screen.w), self.y.physical(screen.h));
                return Some(Key::Touch(x, y));
            }
            _ => (),
        }
        None
    }
}

fn keypad(code: u16, value: i32) -> Option<Key> {
    let key = match code {
        105 => Key::Left,
        106 => Key::Right,
        103 => Key::Up,
        108 => Key::Down,
        28 | 96 | 352 | 353 => Key::Ok,
        1 | 14 | 158 => Key::Back,
        16 | 174 => Key::Quit,
        _ => return None,
    };
    (value == 1 || (value == 2 && matches!(key, Key::Left | Key::Right | Key::Up | Key::Down)))
        .then_some(key)
}

struct Input {
    file: File,
    touch: Option<Touch>,
    keys: bool,
}
impl Input {
    fn open(path: PathBuf, touch: bool, keys: bool) -> Result<Self, String> {
        let file = device(path, false)?;
        // EVIOCGBIT returns native unsigned long words.
        let mut bits = [0 as libc::c_ulong; 96 / size_of::<libc::c_ulong>()];
        // SAFETY: EVIOCGBIT(EV_KEY) writes at most the encoded buffer size.
        let req = libc::_IOR::<[u8; 96]>(b'E' as u32, 0x21);
        if unsafe { libc::ioctl(file.as_raw_fd(), req, bits.as_mut_ptr()) } < 0 {
            return Err(format!(
                "evdev key capabilities: {}",
                io::Error::last_os_error()
            ));
        }
        let word = libc::c_ulong::BITS as usize;
        let has = |code: usize| bits[code / word] & (1 << (code % word)) != 0;
        if keys && !(0..768).any(|i| has(i) && keypad(i as u16, 1).is_some()) {
            return Err("No supported keypad keys".into());
        }
        let touch = if touch {
            if !has(330) {
                return Err("Touch requires BTN_TOUCH".into());
            }
            Some(Touch {
                x: Axis::query(&file, 0)?,
                y: Axis::query(&file, 1)?,
                pending: false,
            })
        } else {
            None
        };
        Ok(Self { file, touch, keys })
    }

    fn poll(&mut self, screen: &Screen) -> Result<Option<Key>, String> {
        // Bound work per poll even for a continuously moving finger.
        let mut buf = [0u8; size_of::<libc::input_event>()];
        for _ in 0..128 {
            match self.file.read(&mut buf) {
                Ok(n) if n == buf.len() => (),
                Ok(_) => return Err("Short evdev event or disconnect".into()),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("evdev read: {e}")),
            }
            // SAFETY: one complete native input_event, all integer fields.
            let ev = unsafe { buf.as_ptr().cast::<libc::input_event>().read_unaligned() };
            if (ev.type_, ev.code) == (0, 3) {
                return Err("evdev SYN_DROPPED; reopen input".into());
            }
            if let Some(touch) = &mut self.touch {
                if let Some(key) = touch.event(ev.type_, ev.code, ev.value, screen) {
                    return Ok(Some(key));
                }
            }
            if self.keys && ev.type_ == 1 {
                if let Some(key) = keypad(ev.code, ev.value) {
                    return Ok(Some(key));
                }
            }
        }
        Ok(None)
    }
}

pub struct Window {
    file: File,
    screen: Screen,
    inputs: Vec<Input>,
    original: Vec<u8>,
    row: Vec<u8>,
    dirty: bool,
}
impl Window {
    pub fn open() -> Result<Self, String> {
        let path = env::var_os("OZMA_FB_DEVICE").ok_or("Set OZMA_FB_DEVICE")?;
        let rotation = env::var_os("OZMA_FB_ROTATION")
            .unwrap_or_else(|| "0".into())
            .to_str()
            .and_then(|s| s.parse().ok())
            .ok_or("Invalid OZMA_FB_ROTATION")?;
        let touch = env::var_os("OZMA_TOUCH_DEVICE");
        let keys = env::var_os("OZMA_KEYPAD_DEVICE");
        if touch.is_none() && keys.is_none() {
            return Err("Set OZMA_TOUCH_DEVICE or OZMA_KEYPAD_DEVICE".into());
        }
        let file = device(path.into(), true)?;
        let screen = Screen::query(&file, rotation)?;
        let mut inputs = Vec::new();
        if let Some(ref t) = touch {
            inputs.push(Input::open(t.into(), true, touch == keys)?);
        }
        if keys != touch {
            if let Some(k) = keys {
                inputs.push(Input::open(k.into(), false, true)?);
            }
        }
        let width = screen.w * screen.bytes;
        let mut original = Vec::new();
        original
            .try_reserve_exact(width * screen.h)
            .map_err(|e| e.to_string())?;
        original.resize(width * screen.h, 0);
        for (y, row) in original.chunks_exact_mut(width).enumerate() {
            file.read_exact_at(row, screen.offset(y))
                .map_err(|e| format!("fbdev snapshot: {e}"))?;
        }
        Ok(Self {
            file,
            screen,
            inputs,
            original,
            row: vec![0; width],
            dirty: false,
        })
    }

    pub fn present(&mut self, pixels: &[u32]) -> Result<(), String> {
        if pixels.len() != W * H {
            return Err("Expected 1280x720 ARGB frame".into());
        }
        if Screen::query(&self.file, self.screen.rotation)? != self.screen {
            return Err("fbdev mode changed".into());
        }
        self.dirty = true;
        for y in 0..self.screen.h {
            self.screen.render(pixels, y, &mut self.row);
            self.file
                .write_all_at(&self.row, self.screen.offset(y))
                .map_err(|e| format!("fbdev write: {e}"))?;
        }
        Ok(())
    }

    pub fn poll(&mut self) -> Result<Option<Key>, String> {
        for i in 0..self.inputs.len() {
            if let Some(key) = self.inputs[i].poll(&self.screen)? {
                self.inputs.rotate_left(i + 1);
                return Ok(Some(key));
            }
        }
        Ok(None)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if self.dirty
            && Screen::query(&self.file, self.screen.rotation).as_ref() == Ok(&self.screen)
        {
            for (y, row) in self.original.chunks_exact(self.row.len()).enumerate() {
                if let Err(e) = self.file.write_all_at(row, self.screen.offset(y)) {
                    eprintln!("fbdev restore: {e}");
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode() -> (Fixed, Variable) {
        (
            Fixed {
                len: 60,
                visual: 2,
                stride: 20,
                ..Default::default()
            },
            Variable {
                w: 2,
                h: 2,
                vw: 4,
                vh: 3,
                x: 1,
                y: 1,
                bits: 32,
                channels: [[16, 8, 0], [8, 8, 0], [0, 8, 0], [24, 8, 0]],
                ..Default::default()
            },
        )
    }

    #[test]
    fn native_abi_and_panned_padded_rows() {
        assert_eq!(size_of::<Variable>(), 160);
        assert_eq!(
            size_of::<Fixed>(),
            if size_of::<libc::c_ulong>() == 8 {
                80
            } else {
                68
            }
        );
        let (f, v) = mode();
        let s = Screen::new(f, v, 0).unwrap();
        assert_eq!((s.offset(0), s.offset(1)), (24, 44));
        let mut storage = [0xaa; 60];
        let pixels = vec![0x80123456; W * H];
        for y in 0..2 {
            let start = s.offset(y) as usize;
            s.render(&pixels, y, &mut storage[start..start + 8]);
        }
        assert_eq!(&storage[24..28], &0x80123456u32.to_ne_bytes());
        assert_eq!(&storage[32..44], &[0xaa; 12]);
        assert_eq!(&storage[52..], &[0xaa; 8]);
    }

    #[test]
    fn reject_bad_modes_before_writing() {
        let (mut f, v) = mode();
        f.len = 51;
        assert!(Screen::new(f, v, 0).is_err());
        let (mut f, v) = mode();
        f.stride = 11;
        assert!(Screen::new(f, v, 0).is_err());
        let (f, mut v) = mode();
        v.x = u32::MAX;
        assert!(Screen::new(f, v, 0).is_err());
        let (f, mut v) = mode();
        v.channels[2] = v.channels[0];
        assert!(Screen::new(f, v, 0).is_err());
        let (f, v) = mode();
        assert!(Screen::new(f, v, 45).is_err());
    }

    #[test]
    fn rgb_and_bgr_565_and_xbgr8888() {
        let pixels = vec![0xffff8000; W * H];
        for (swap, expected) in [(false, 0xfc00u16), (true, 0x041f)] {
            let (f, mut v) = mode();
            v.bits = 16;
            v.channels = [[11, 5, 0], [5, 6, 0], [0, 5, 0], [0; 3]];
            if swap {
                v.channels.swap(0, 2);
            }
            let mut row = [0; 4];
            Screen::new(f, v, 0).unwrap().render(&pixels, 0, &mut row);
            assert_eq!(&row[..2], &expected.to_ne_bytes());
        }
        let (f, mut v) = mode();
        v.channels.swap(0, 2);
        v.channels[3] = [0; 3];
        let mut row = [0; 8];
        Screen::new(f, v, 0).unwrap().render(&pixels, 0, &mut row);
        assert_eq!(&row[..4], &0x000080ffu32.to_ne_bytes());
    }

    #[test]
    fn touch_and_render_agree_at_each_rotation() {
        for (angle, corner) in [
            (0, (0, 0)),
            (90, (0, H - 1)),
            (180, (W - 1, H - 1)),
            (270, (W - 1, 0)),
        ] {
            let (f, v) = mode();
            let mut s = Screen::new(f, v, angle).unwrap();
            (s.w, s.h) = if angle % 180 == 0 { (W, H) } else { (H, W) };
            let axis = || Axis {
                min: -100,
                max: 300,
                value: 300,
            };
            let mut t = Touch {
                x: axis(),
                y: axis(),
                pending: false,
            };
            assert_eq!(t.event(1, 330, 1, &s), None);
            assert_eq!(t.event(3, 0, -110, &s), None);
            assert_eq!(t.event(3, 1, -100, &s), None);
            assert_eq!(t.event(0, 0, 0, &s), Some(Key::Touch(corner.0, corner.1)));
            assert_eq!(t.event(3, 1, 300, &s), None);
            assert_eq!(t.event(0, 0, 0, &s), None);
            let mut pixels = vec![0; W * H];
            pixels[corner.1 * W + corner.0] = 0xff123456;
            let mut row = vec![0; s.w * 4];
            s.render(&pixels, 0, &mut row);
            assert_eq!(&row[..4], &0xff123456u32.to_ne_bytes());
            assert_eq!(
                s.logical(s.w - 1, s.h - 1),
                (W - 1 - corner.0, H - 1 - corner.1)
            );
        }
    }

    #[test]
    fn only_arrows_repeat() {
        assert_eq!(keypad(105, 2), Some(Key::Left));
        assert_eq!(keypad(28, 2), None);
        assert_eq!(keypad(352, 1), Some(Key::Ok));
        assert_eq!(keypad(158, 1), Some(Key::Back));
        assert_eq!(keypad(174, 1), Some(Key::Quit));
        assert_eq!(keypad(174, 0), None);
        assert_eq!(keypad(330, 1), None);
    }
}
