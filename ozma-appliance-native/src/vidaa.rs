//! Lane 4 standalone app. ABI and deployment assumptions: see VIDAA.md.
use crate::Key;
mod egl;
use std::{
    ffi::{c_char, c_void, CStr},
    fs::{File, OpenOptions},
    io::{self, Read},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    time::{Duration, Instant},
};

const WIDTH: usize = 1920;
const HEIGHT: usize = 1080;
const ARGB: u32 = 0x00418c04;
type Ptr = *mut c_void;
type Status = u32;

fn check(op: &str, status: Status) -> Result<(), String> {
    if status == 0 {
        Ok(())
    } else {
        Err(format!("DirectFB {op}: {status:#x}"))
    }
}

// The ARM interfaces contain inline method pointers (not a pointer to a table).
// Use only the documented slots and require an explicit C signature at each call.
macro_rules! method {
    ($obj:expr, $slot:literal, $($ty:ty),*) => {{
        let addr = $obj.cast::<Ptr>().add($slot).read();
        std::mem::transmute::<Ptr, unsafe extern "C" fn(Ptr, $($ty),*) -> Status>(addr)
    }};
}

struct Interface(Ptr);
impl Interface {
    fn acquire(name: &str, call: impl FnOnce(*mut Ptr) -> Status) -> Result<Self, String> {
        let mut p = null_mut();
        check(name, call(&mut p))?;
        if p.is_null() {
            return Err(format!("{name}: null interface"));
        }
        Ok(Self(p))
    }
}
impl Drop for Interface {
    fn drop(&mut self) {
        unsafe {
            method!(self.0, 4,)(self.0);
        }
    }
}

struct NativeWindow {
    handle: Interface,
    destroyed: bool,
}
impl Drop for NativeWindow {
    fn drop(&mut self) {
        if !self.destroyed {
            let w = self.handle.0;
            unsafe {
                method!(w, 22, u8)(w, 0);
                method!(w, 9,)(w);
            }
        }
    }
}

struct Library(Ptr);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            libc::dlclose(self.0);
        }
    }
}
impl Library {
    unsafe fn symbol(&self, name: &CStr) -> Result<Ptr, String> {
        let p = libc::dlsym(self.0, name.as_ptr());
        if p.is_null() {
            return Err(format!("missing DirectFB symbol {name:?}"));
        }
        Ok(p)
    }

    unsafe fn connect(&self) -> Result<Interface, String> {
        let init: unsafe extern "C" fn(*mut i32, *mut *mut *mut c_char) -> Status =
            std::mem::transmute(self.symbol(c"DirectFBInit")?);
        let option: unsafe extern "C" fn(*const c_char, *const c_char) -> Status =
            std::mem::transmute(self.symbol(c"DirectFBSetOption")?);
        let create: unsafe extern "C" fn(*mut Ptr) -> Status =
            std::mem::transmute(self.symbol(c"DirectFBCreate")?);
        let mut name = *b"ozma\0";
        let mut args = [name.as_mut_ptr().cast(), null_mut()];
        check("Init", init(&mut 1, &mut args.as_mut_ptr()))?;
        check("session", option(c"session".as_ptr(), c"0".as_ptr()))?;
        for key in [c"force-slave", c"no-init-layer", c"no-sighandler"] {
            check(key.to_str().unwrap(), option(key.as_ptr(), null()))?;
        }
        Interface::acquire("Create", |out| create(out))
    }
}

static STOP: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
extern "C" fn stop(_: i32) {
    STOP.store(true, Relaxed);
}

struct Signals(Vec<(i32, libc::sigaction)>);
impl Signals {
    fn install() -> Result<Self, String> {
        if ACTIVE.swap(true, Relaxed) {
            return Err("VIDAA window already active".into());
        }
        let mut saved = Self(Vec::new());
        STOP.store(false, Relaxed);
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = stop as *const () as usize;
            libc::sigemptyset(&mut action.sa_mask);
            for sig in [libc::SIGTERM, libc::SIGINT] {
                let mut old = std::mem::zeroed();
                if libc::sigaction(sig, &action, &mut old) != 0 {
                    return Err(io::Error::last_os_error().to_string());
                }
                saved.0.push((sig, old));
            }
        }
        Ok(saved)
    }
}
impl Drop for Signals {
    fn drop(&mut self) {
        for (sig, old) in &self.0 {
            unsafe {
                libc::sigaction(*sig, old, null_mut());
            }
        }
        ACTIVE.store(false, Relaxed);
    }
}

// Field order releases child interfaces before their parents and dlclose.
pub struct Window {
    gpu: Option<egl::Presenter>,
    require_gpu: bool,
    events: Interface,
    surface: Interface,
    window: NativeWindow,
    _layer: Interface,
    _dfb: Interface,
    _lib: Library,
    _signals: Signals,
    visible: bool,
    profile: bool,
    remote: Remote,
}

impl Window {
    pub fn open() -> Result<Self, String> {
        if !cfg!(all(
            target_arch = "arm",
            target_os = "linux",
            target_endian = "little",
            target_pointer_width = "32"
        )) {
            return Err("VIDAA requires ARMv7 little-endian Linux".into());
        }
        let signals = Signals::install()?;
        let mut remote = Remote::default();
        remote.scan();
        if remote.devices.is_empty() {
            return Err("no readable evdev remote with arrows and OK".into());
        }
        unsafe {
            let handle = libc::dlopen(
                c"/basic/lib/directfb/libdirectfb-1.4.so.0".as_ptr(),
                libc::RTLD_NOW | libc::RTLD_LOCAL,
            );
            if handle.is_null() {
                return Err("cannot load libdirectfb-1.4.so.0 or a dependency".into());
            }
            let lib = Library(handle);
            let dfb = lib.connect()?;
            let layer = Interface::acquire("GetDisplayLayer", |out| {
                method!(dfb.0, 14, u32, *mut Ptr)(dfb.0, 1, out)
            })?;
            // 60-byte window description: geometry at origin, format, ghost until drawn.
            let mut desc = [0u32; 15];
            desc[0] = 0x13e;
            desc[2] = WIDTH as u32;
            desc[3] = HEIGHT as u32;
            desc[4] = ARGB;
            desc[9] = 0x1000;
            let handle = Interface::acquire("CreateWindow", |out| {
                method!(layer.0, 33, *const u32, *mut Ptr)(layer.0, desc.as_ptr(), out)
            })?;
            let window = NativeWindow {
                handle,
                destroyed: false,
            };
            let w = window.handle.0;
            check_opacity(w, 0)?;
            let surface = Interface::acquire("GetSurface", |out| method!(w, 10, *mut Ptr)(w, out))?;
            let s = surface.0;
            let (mut width, mut height, mut format) = (0, 0, 0);
            check(
                "GetSize",
                method!(s, 7, *mut i32, *mut i32)(s, &mut width, &mut height),
            )?;
            check("GetPixelFormat", method!(s, 9, *mut u32)(s, &mut format))?;
            if (width, height, format) != (1920, 1080, ARGB) {
                return Err(format!(
                    "unexpected surface {width}x{height}, format {format:#x}"
                ));
            }
            let events =
                Interface::acquire("CreateEventBuffer", |out| method!(w, 12, *mut Ptr)(w, out))?;
            check("SetOptions", method!(w, 17, u32)(w, 0))?;
            let mode = std::env::var("OZMA_PRESENTER").unwrap_or_else(|_| "auto".into());
            let gpu = match mode.as_str() {
                "cpu" => None,
                "egl" => Some(egl::Presenter::open(s)?),
                "auto" => egl::Presenter::open(s)
                    .map_err(|e| eprintln!("EGL unavailable: {e}; using DirectFB"))
                    .ok(),
                _ => return Err("OZMA_PRESENTER must be cpu, egl or auto".into()),
            };
            Ok(Self {
                gpu,
                require_gpu: mode == "egl",
                events,
                surface,
                window,
                _layer: layer,
                _dfb: dfb,
                _lib: lib,
                _signals: signals,
                visible: false,
                profile: std::env::var_os("OZMA_DFB_STATS").is_some(),
                remote,
            })
        }
    }

    pub fn present_pq(&mut self, bytes: &[u8]) -> Result<bool, String> {
        if self.window.destroyed {
            return Err("window destroyed".into());
        }
        if let Some(gpu) = self.gpu.as_mut() {
            match gpu.present_pq(bytes) {
                Ok(()) => {
                    self.show()?;
                    return Ok(true);
                }
                Err(e) if self.require_gpu => return Err(e),
                Err(e) => {
                    eprintln!("EGL PQ failed: {e}; restoring CPU preview");
                    self.gpu = None;
                }
            }
        }
        Ok(false)
    }

    pub fn present(&mut self, pixels: &[u32]) -> Result<(), String> {
        self.present_region(pixels, (0, 0, 1280, 720))
    }
    /// Only for a stable local Home card, with the idle border in the texture.
    pub fn pulse(&mut self, model: &crate::Model, strength: u8) -> Result<bool, String> {
        let Some(gpu) = self.gpu.as_mut() else {
            return Ok(false);
        };
        if self.window.destroyed || model.page() != Some("home") {
            return Ok(false);
        }
        let Some(c) = model.focus.and_then(|i| model.cards.get(i)) else {
            return Ok(false);
        };
        let a = c.area;
        let pad = model.panels.pad(a);
        if a.w <= 2 * pad + 8 || a.h <= 2 * pad + 8 {
            return Ok(false);
        }
        let rect = (a.x + pad, a.y + pad, a.w - 2 * pad, a.h - 2 * pad);
        let color = crate::view::focus_color(c.theme.accent, c.theme.foreground, strength);
        match gpu.pulse(rect, model.panels.border_radius, model.panels.radius, color) {
            Err(error) if !self.require_gpu => {
                eprintln!("GPU focus failed: {error}; restoring DirectFB");
                self.gpu = None;
                Ok(false)
            }
            result => result,
        }
    }
    pub fn present_region(
        &mut self,
        pixels: &[u32],
        region: (usize, usize, usize, usize),
    ) -> Result<(), String> {
        self.present_regions(pixels, std::slice::from_ref(&region))
    }
    pub fn present_regions(
        &mut self,
        pixels: &[u32],
        regions: &[(usize, usize, usize, usize)],
    ) -> Result<(), String> {
        if pixels.len() != 1280 * 720 {
            return Err("expected 1280x720 ARGB frame".into());
        }
        if self.window.destroyed {
            return Err("window destroyed".into());
        }
        if let Some(gpu) = self.gpu.as_mut() {
            let result = match regions {
                [single] => gpu.present(pixels, *single),
                _ => gpu.present_regions(pixels, regions),
            };
            match result {
                Ok(()) => return self.show(),
                Err(e) if self.require_gpu => return Err(e),
                Err(e) => {
                    eprintln!("EGL failed: {e}; restoring DirectFB");
                    self.gpu = None;
                }
            }
        }
        let s = self.surface.0;
        let start = Instant::now();
        // Back-buffer age is unknown and partial DirectFB flips did not improve p95.
        unsafe {
            let (mut data, mut pitch) = (null_mut(), 0);
            check(
                "Lock",
                method!(s, 16, u32, *mut Ptr, *mut i32)(s, 2, &mut data, &mut pitch),
            )?;
            let lock = Instant::now();
            let result = upload(data, pitch, pixels);
            check("Unlock", method!(s, 18,)(s))?;
            result?;
            let copied = Instant::now();
            check("Flip", method!(s, 19, *const c_void, u32)(s, null(), 5))?;
            if self.profile {
                eprintln!(
                    "DFB {} {} {}",
                    (lock - start).as_micros(),
                    (copied - lock).as_micros(),
                    copied.elapsed().as_micros()
                );
            }
        }
        self.show()
    }
    fn show(&mut self) -> Result<(), String> {
        unsafe {
            if !self.visible {
                let w = self.window.handle.0;
                check("SetOpacity", method!(w, 22, u8)(w, 255))?;
                check_opacity(w, 255)?;
                // APM may retain focus on the launcher. Input does not require this.
                let focus = method!(w, 39,)(w);
                if self.profile || focus != 0 {
                    eprintln!("DirectFB opacity=255 request_focus={focus:#x}");
                }
                self.visible = true;
            }
        }
        Ok(())
    }

    pub fn wait_input(&self, timeout: Duration, wake_fd: std::os::fd::RawFd) -> Result<(), String> {
        if STOP.load(Relaxed) || self.window.destroyed {
            return Ok(());
        }
        self.remote.wait_input(timeout, wake_fd)
    }

    pub fn poll(&mut self) -> Result<Option<Key>, String> {
        if STOP.load(Relaxed) || self.window.destroyed {
            return Ok(Some(Key::Quit));
        }
        let e = self.events.0;
        for _ in 0..64 {
            let mut event = [0u32; 21];
            let status = unsafe { method!(e, 8, *mut u32)(e, event.as_mut_ptr()) };
            if status == 0x192fa3b5 {
                break;
            } // DFB_BUFFEREMPTY
            check("GetEvent", status)?;
            if event[0] == 2 && matches!(event[1], 4 | 8 | 0x20) {
                self.window.destroyed = event[1] == 8;
                return Ok(Some(Key::Quit));
            }
        }
        let key = self.remote.poll();
        if self.profile {
            if let Some(key) = key {
                eprintln!("VIDAA remote key={key:?}");
            }
        }
        Ok(key)
    }
    pub fn input_age(&self) -> Option<Duration> {
        self.remote.input_age
    }
}

unsafe fn check_opacity(window: Ptr, expected: u8) -> Result<(), String> {
    let mut opacity = 0;
    check(
        "GetOpacity",
        method!(window, 24, *mut u8)(window, &mut opacity),
    )?;
    if opacity != expected {
        return Err(format!("Unexpected window opacity {opacity}"));
    }
    Ok(())
}

// Caller owns a write lock for HEIGHT rows and a validated 720p source.
unsafe fn upload(dst: Ptr, pitch: i32, pixels: &[u32]) -> Result<(), String> {
    if dst.is_null() || pitch < (WIDTH * 4) as i32 || pitch as usize > isize::MAX as usize / HEIGHT
    {
        return Err(format!("invalid locked surface (pitch {pitch})"));
    }
    let mut row = [0u32; WIDTH];
    for y in 0..720 {
        let src = &pixels[y * 1280..(y + 1) * 1280];
        for (pair, triple) in src
            .as_chunks::<2>()
            .0
            .iter()
            .zip(row.as_chunks_mut::<3>().0)
        {
            triple.copy_from_slice(&[pair[0], pair[0], pair[1]]);
        }
        for out in (3 * y).div_ceil(2)..(3 * (y + 1)).div_ceil(2) {
            std::ptr::copy_nonoverlapping(
                row.as_ptr().cast::<u8>(),
                dst.cast::<u8>().add(out * pitch as usize),
                WIDTH * 4,
            );
        }
    }
    Ok(())
}

fn key(code: u16, value: i32) -> Option<Key> {
    match (code, value) {
        (103, 1 | 2) => Some(Key::Up),
        (108, 1 | 2) => Some(Key::Down),
        (104, 1) => Some(Key::PageUp),
        (109, 1) => Some(Key::PageDown),
        (15, 1) => Some(Key::Next),
        (105, 1 | 2) => Some(Key::Left),
        (106, 1 | 2) => Some(Key::Right),
        (28 | 96 | 352 | 353, 1) => Some(Key::Ok),
        (1 | 14 | 158, 1) => Some(Key::Back),
        (102 | 172 | 174, 1) => Some(Key::Quit),
        _ => None,
    }
}

#[derive(Default)]
struct Remote {
    devices: Vec<(u32, File)>,
    scanned: Option<Instant>,
    last: Option<(u32, u16, Instant)>,
    monotonic: u32,
    input_age: Option<Duration>,
}
impl Remote {
    fn wait_input(&self, timeout: Duration, wake_fd: std::os::fd::RawFd) -> Result<(), String> {
        // Window events have no pollable descriptor in our ABI subset. Also
        // bound latency if another thread receives SIGTERM just before poll.
        let ms = timeout.as_nanos().div_ceil(1_000_000).min(50) as i32;
        let mut fds = [libc::pollfd {
            fd: wake_fd,
            events: libc::POLLIN,
            revents: 0,
        }; 33];
        let fds = &mut fds[..=self.devices.len()];
        for (fd, (_, file)) in fds[1..].iter_mut().zip(&self.devices) {
            fd.fd = file.as_raw_fd();
        }
        // SAFETY: fds is writable for exactly the supplied count. Leave
        // disconnect handling to Remote::poll and wake reads to the caller.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, ms) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(format!("input poll: {e}"));
            }
        } else if fds[0].revents & libc::POLLNVAL != 0 {
            return Err("invalid wake descriptor".into());
        }
        Ok(())
    }

    fn scan(&mut self) {
        self.scanned = Some(Instant::now());
        for id in 0..32 {
            if self.devices.iter().any(|(open, _)| *open == id) {
                continue;
            }
            let Ok(file) = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
                .open(format!("/dev/input/event{id}"))
            else {
                continue;
            };
            let mut bits = [0u8; 96];
            // EVIOCGBIT(EV_KEY, 96), Linux ARM EABI. Never request EVIOCGRAB.
            if unsafe { libc::ioctl(file.as_raw_fd(), 0x80604521, bits.as_mut_ptr()) } < 0 {
                continue;
            }
            let has = |n: usize| bits[n / 8] & (1 << (n % 8)) != 0;
            if has(103) && has(108) && [28, 96, 352, 353].into_iter().any(has) {
                // EVIOCSCLOCKID applies only to this file description. Never
                // subtract a wall-clock timestamp from a monotonic timestamp.
                let clock = libc::CLOCK_MONOTONIC;
                self.monotonic &= !(1 << id);
                if unsafe { libc::ioctl(file.as_raw_fd(), 0x400445a0, &clock) } == 0 {
                    self.monotonic |= 1 << id;
                }
                self.devices.push((id, file));
            }
        }
    }

    fn poll(&mut self) -> Option<Key> {
        self.input_age = None;
        if self
            .scanned
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
        {
            self.scan();
        }
        let mut result = None;
        self.devices.retain_mut(|(id, file)| {
            if result.is_some() {
                return true;
            }
            const SIZE: usize = std::mem::size_of::<libc::input_event>();
            let mut buf = [0u8; SIZE];
            for _ in 0..32 {
                match file.read(&mut buf) {
                    Ok(SIZE) => (),
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) =>
                    {
                        break
                    }
                    _ => return false, // disconnected; next scan will reopen
                }
                let b = &buf[SIZE - 8..];
                if u16::from_ne_bytes([b[0], b[1]]) != 1 {
                    continue;
                }
                let code = u16::from_ne_bytes([b[2], b[3]]);
                let value = i32::from_ne_bytes([b[4], b[5], b[6], b[7]]);
                let Some(k) = key(code, value) else {
                    continue;
                };
                if self.last.is_some_and(|(other, prev, when)| {
                    other != *id && prev == code && when.elapsed() < Duration::from_millis(80)
                }) {
                    continue;
                }
                self.last = Some((*id, code, Instant::now()));
                if self.monotonic & (1 << *id) != 0 {
                    // Linux input_event has native-word seconds and microseconds.
                    let mut ts = libc::timespec {
                        tv_sec: 0,
                        tv_nsec: 0,
                    };
                    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } == 0 {
                        let now = Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32);
                        self.input_age = event_age(&buf[..SIZE - 8], now);
                    }
                }
                result = Some(k);
                break;
            }
            true
        });
        result
    }
}

fn event_age(bytes: &[u8], now: Duration) -> Option<Duration> {
    let (s, us) = bytes.split_at_checked(size_of::<usize>())?;
    let s = usize::from_ne_bytes(s.try_into().ok()?) as u64;
    let us = usize::from_ne_bytes(us.try_into().ok()?) as u64;
    if us >= 1_000_000 {
        return None;
    }
    now.checked_sub(Duration::new(s, us as u32 * 1000))
}

#[cfg(test)]
mod tests {
    #[test]
    fn monotonic_timestamp_validation() {
        let bytes = [1usize.to_ne_bytes(), 990_000usize.to_ne_bytes()].concat();
        assert_eq!(
            event_age(&bytes, Duration::from_secs(2)),
            Some(Duration::from_millis(10))
        );
        assert_eq!(event_age(&bytes, Duration::from_secs(1)), None);
        assert_eq!(event_age(&[], Duration::ZERO), None);
    }
    use super::*;

    #[test]
    fn wait_leaves_wake_and_input_bytes_for_their_owners() {
        use std::io::Write;
        let (mut wake, mut sender) = std::io::pipe().unwrap();
        let (input, mut remote_sender) = std::io::pipe().unwrap();
        let mut remote = Remote::default();
        remote
            .devices
            .push((0, File::from(std::os::fd::OwnedFd::from(input))));
        let mut byte = [0];
        sender.write_all(&[1]).unwrap();
        remote.wait_input(Duration::MAX, wake.as_raw_fd()).unwrap();
        wake.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [1]);
        remote_sender.write_all(&[2]).unwrap();
        remote.wait_input(Duration::MAX, wake.as_raw_fd()).unwrap();
        remote.devices[0].1.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [2]);
        remote.wait_input(Duration::ZERO, wake.as_raw_fd()).unwrap();
        assert!(remote.wait_input(Duration::ZERO, i32::MAX).is_err());
    }

    #[test]
    fn navigation_only_repeats() {
        assert!(matches!(key(105, 2), Some(Key::Left)));
        assert!(matches!(key(352, 1), Some(Key::Ok)));
        assert!(matches!(key(158, 1), Some(Key::Back)));
        assert!(matches!(key(172, 1), Some(Key::Quit)));
        assert!(key(28, 2).is_none());
        assert!(key(105, 0).is_none());
        assert!(key(115, 1).is_none());
    }

    #[test]
    fn scale_preserves_padding_and_edges() {
        let src: Vec<u32> = (0..1280 * 720).map(|n| 0xff000000 | n).collect();
        let stride = WIDTH + 3;
        let mut dst = vec![0u32; stride * HEIGHT];
        unsafe {
            assert!(upload(dst.as_mut_ptr().cast(), 1, &src).is_err());
            upload(dst.as_mut_ptr().cast(), (stride * 4) as i32, &src).unwrap();
        }
        for (y, row) in dst.chunks_exact(stride).enumerate() {
            for x in [0, 1, 2, 3, 1918, 1919] {
                assert_eq!(row[x], src[y * 2 / 3 * 1280 + x * 2 / 3]);
            }
            assert_eq!(&row[WIDTH..], &[0; 3]);
        }
    }
}
