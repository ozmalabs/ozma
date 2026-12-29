use crate::Key;
use minifb::Key as K;
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use std::{ffi::c_void, os::fd::RawFd, sync::mpsc, time::Duration};

#[link(name = "X11")]
extern "C" {
    fn XConnectionNumber(display: *mut c_void) -> i32;
    fn XPending(display: *mut c_void) -> i32;
}

struct Keys(mpsc::SyncSender<Key>, [bool; 2]);
impl minifb::InputCallback for Keys {
    fn add_char(&mut self, _: u32) {}
    fn set_key_state(&mut self, key: K, down: bool) {
        if matches!(key, K::LeftShift | K::RightShift) {
            self.1[usize::from(key == K::RightShift)] = down;
            return;
        }
        if !down {
            return;
        }
        let key = match key {
            K::Tab if self.1.contains(&true) => Key::Previous,
            K::Tab => Key::Next,
            K::Escape | K::Backspace => Key::Back,
            K::Enter | K::Space => Key::Ok,
            K::Left => Key::Left,
            K::Right => Key::Right,
            K::Up => Key::Up,
            K::Down => Key::Down,
            K::PageUp => Key::PageUp,
            K::PageDown => Key::PageDown,
            _ => return,
        };
        let _ = self.0.try_send(key);
    }
}

pub struct Window(minifb::Window, bool, mpsc::Receiver<Key>);
impl Window {
    pub fn open() -> Result<Self, String> {
        let mut window = minifb::Window::new("Ozma · Display", 1280, 720, Default::default())
            .map_err(|e| e.to_string())?;
        window.set_target_fps(0);
        let (tx, rx) = mpsc::sync_channel(32);
        window.set_input_callback(Box::new(Keys(tx, [false; 2])));
        Ok(Self(window, false, rx))
    }
    pub fn present(&mut self, pixels: &[u32]) -> Result<(), String> {
        self.0
            .update_with_buffer(pixels, 1280, 720)
            .map_err(|e| e.to_string())
    }
    pub fn present_region(
        &mut self,
        pixels: &[u32],
        _: (usize, usize, usize, usize),
    ) -> Result<(), String> {
        self.present(pixels)
    }
    pub fn wait_input(&self, timeout: Duration, wake_fd: RawFd) -> Result<(), String> {
        let handle = self.0.display_handle().map_err(|e| e.to_string())?;
        let RawDisplayHandle::Xlib(x) = handle.as_raw() else {
            return Err("Expected Xlib display".into());
        };
        let d = x.display.ok_or("Missing X11 display")?.as_ptr();
        // The borrowed display is owned by this thread's live minifb window.
        let fd = unsafe {
            if XPending(d) > 0 {
                return Ok(());
            }
            XConnectionNumber(d)
        };
        let mut fds = [fd, wake_fd].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        if unsafe {
            libc::poll(
                fds.as_mut_ptr(),
                2,
                timeout.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32,
            )
        } < 0
        {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e.to_string());
            }
        }
        Ok(())
    }
    pub fn poll(&mut self) -> Result<Option<Key>, String> {
        self.0.update();
        if !self.0.is_open() {
            return Ok(Some(Key::Quit));
        }
        let down = self.0.get_mouse_down(minifb::MouseButton::Left);
        if down && !self.1 {
            self.1 = true;
            if let Some((x, y)) = self.0.get_mouse_pos(minifb::MouseMode::Discard) {
                return Ok(Some(Key::Touch(x as usize, y as usize)));
            }
        }
        self.1 = down;
        Ok(self.2.try_recv().ok())
    }
}
