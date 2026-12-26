use crate::Key;
use minifb::{Key as K, KeyRepeat};

pub struct Window(minifb::Window);
impl Window {
    pub fn open() -> Result<Self, String> {
        minifb::Window::new("Ozma · Room timer", 1280, 720, Default::default())
            .map(Self)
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
