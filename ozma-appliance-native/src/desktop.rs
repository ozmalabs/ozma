use crate::Key;
use minifb::{Key as K, KeyRepeat};

pub struct Window(minifb::Window, bool);
impl Window {
    pub fn open() -> Result<Self, String> {
        minifb::Window::new("Ozma · Display", 1280, 720, Default::default())
            .map(|window| Self(window, false))
            .map_err(|e| e.to_string())
    }
    pub fn present(&mut self, pixels: &[u32]) -> Result<(), String> {
        self.0
            .update_with_buffer(pixels, 1280, 720)
            .map_err(|e| e.to_string())
    }
    pub fn poll(&mut self) -> Result<Option<Key>, String> {
        if !self.0.is_open() {
            return Ok(Some(Key::Quit));
        }
        let pressed = self.0.get_keys_pressed(KeyRepeat::No);
        self.0.update();
        let down = self.0.get_mouse_down(minifb::MouseButton::Left);
        if down && !self.1 {
            self.1 = true;
            if let Some((x, y)) = self.0.get_mouse_pos(minifb::MouseMode::Discard) {
                return Ok(Some(Key::Touch(x as usize, y as usize)));
            }
        }
        self.1 = down;
        Ok(pressed.iter().find_map(|k| {
            Some(match k {
                K::Escape | K::Backspace => Key::Back,
                K::Enter | K::Space => Key::Ok,
                K::Left => Key::Left,
                K::Right => Key::Right,
                K::Up => Key::Up,
                K::Down => Key::Down,
                _ => return None,
            })
        }))
    }
}
