use super::{Area, Canvas, W};
use std::{
    collections::HashMap,
    fs::File,
    io::Read,
    path::{Component, Path},
};

#[derive(Default)]
pub struct Images(HashMap<String, Option<Image>>);
struct Image {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

fn load(root: &Path, name: &str) -> Option<Image> {
    let path = Path::new(name);
    if name.is_empty()
        || name.len() > 128
        || name.contains([':', '\\'])
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return None;
    }
    let mut file = root.join(path);
    if file.extension().is_none() {
        file.set_extension("png");
    }
    let file = file.canonicalize().ok()?;
    if !file.starts_with(root.canonicalize().ok()?) || file.extension()? != "png" || !file.is_file()
    {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(file)
        .ok()?
        .take(1_048_577)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 1_048_576 {
        return None;
    }
    let mut decoder =
        png::Decoder::new_with_limits(bytes.as_slice(), png::Limits { bytes: 4 << 20 });
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = reader.info().size();
    if !(1..=1024).contains(&width) || !(1..=1024).contains(&height) || width * height > 262144 {
        return None;
    }
    let mut data = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut data).ok()?;
    if (frame.width, frame.height) != (width, height) {
        return None;
    }
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for pixel in data[..frame.buffer_size()].chunks_exact(frame.color_type.samples()) {
        rgba.extend_from_slice(&match *pixel {
            [gray] => [gray, gray, gray, 255],
            [gray, a] => [gray, gray, gray, a],
            [r, g, b] => [r, g, b, 255],
            [r, g, b, a] => [r, g, b, a],
            _ => return None,
        });
    }
    Some(Image {
        width: width as usize,
        height: height as usize,
        rgba,
    })
}

impl Canvas {
    pub(super) fn image(&mut self, name: &str, a: Area) -> bool {
        let Some(dir) = std::env::var_os("OZMA_WIDGET_ASSET_DIR") else {
            return false;
        };
        let name = name.strip_prefix("asset://").unwrap_or(name);
        let cache = &mut self.images.0;
        if cache.len() >= 16 && !cache.contains_key(name) {
            return false;
        }
        let Some(im) = cache
            .entry(name.into())
            .or_insert_with(|| load(Path::new(&dir), name))
        else {
            return false;
        };
        let scale = (a.w as f32 / im.width as f32).min(a.h as f32 / im.height as f32);
        let w = ((im.width as f32 * scale) as usize).clamp(1, a.w);
        let h = ((im.height as f32 * scale) as usize).clamp(1, a.h);
        for y in 0..h {
            for x in 0..w {
                let i = 4 * ((y * im.height / h) * im.width + x * im.width / w);
                let p = &im.rgba[i..i + 4];
                let dest =
                    &mut self.pixels[(a.y + (a.h - h) / 2 + y) * W + a.x + (a.w - w) / 2 + x];
                let alpha = p[3] as u32;
                let mix = |c: u8, shift: u32| {
                    ((c as u32 * alpha + ((*dest >> shift) & 255) * (255 - alpha)) / 255) << shift
                };
                *dest = 0xff000000 | mix(p[0], 16) | mix(p[1], 8) | mix(p[2], 0);
            }
        }
        true
    }
}

#[cfg(test)]
#[test]
fn local_images_only() {
    let root = Path::new("examples");
    assert!(load(root, "signal").is_some());
    for name in [
        "../examples/signal.png",
        "/etc/passwd",
        "https://example.org/x.png",
        "studio.json",
    ] {
        assert!(load(root, name).is_none());
    }
}
