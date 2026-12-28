use super::{composition::ART, highlight_color, Area, W};
use serde_json::Value;
use std::sync::Arc;

const MAX_FILE: usize = 256 * 1024;

// Per-canvas working set, bounded to four PNGs (640x360 RGB maximum each).
// Only artwork already received for the active display is eligible for reuse.
#[derive(Default)]
pub(super) struct Cache(Vec<Arc<Source>>);

impl Cache {
    fn get(&mut self, encoded: &str) -> Arc<Source> {
        let source = if let Some(i) = self.0.iter().position(|s| &*s.encoded == encoded) {
            self.0.remove(i)
        } else {
            if self.0.len() == 4 {
                self.0.remove(0);
            }
            Arc::new(Source {
                encoded: encoded.into(),
                image: decode(encoded),
            })
        };
        self.0.push(source.clone());
        source
    }
}

#[test]
fn reuse_across_focus_and_evict_lru() {
    let mut c = Cache::default();
    let a = c.get("bad-a");
    let b = c.get("bad-b");
    c.get("bad-c");
    c.get("bad-d");
    assert!(Arc::ptr_eq(&a, &c.get("bad-a")));
    c.get("bad-e");
    assert!(!Arc::ptr_eq(&b, &c.get("bad-b")));
    assert_eq!(c.0.len(), 4);
}

struct Source {
    encoded: Box<str>,
    image: Option<Image>,
}

pub(crate) struct Image {
    width: usize,
    height: usize,
    rgb: Vec<u8>,
}

pub(super) struct Art {
    source: Arc<Source>,
    accent: Option<u32>,
    aspect: (usize, usize),
}

impl PartialEq for Art {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.source, &other.source)
            && self.accent == other.accent
            && self.aspect == other.aspect
    }
}

impl Art {
    pub(super) fn decoded(&self) -> bool {
        self.source.image.is_some()
    }

    pub(super) fn new(v: &Value, cache: &mut Cache) -> Option<Self> {
        let encoded = v["artwork"]
            .as_str()?
            .strip_prefix("data:image/png;base64,")?;
        if encoded.is_empty() || encoded.len() > MAX_FILE.div_ceil(3) * 4 {
            return None;
        }
        let aspect = match v["role"].as_str()? {
            "backdrop" => (ART.w, ART.h),
            "cover" => (1, 1),
            "poster" => (2, 3),
            "thumbnail" => (16, 9),
            _ => return None,
        };
        let accent = v["accent"]
            .as_str()
            .and_then(|s| s.strip_prefix('#'))
            .filter(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|s| u32::from_str_radix(s, 16).ok());
        let source = cache.get(encoded);
        Some(Self {
            source,
            accent,
            aspect,
        })
    }

    // Center-crop into a role-specific frame. Coordinates stay relative to
    // the full artwork even when only a strip is being repainted.
    pub(super) fn paint(&self, pixels: &mut [u32], clip: Area, bg: u32, accent: u32) -> bool {
        let Some(im) = &self.source.image else {
            return false;
        };
        let accent = self.accent.unwrap_or(accent);
        let h = ART.h - 6;
        let w = h * self.aspect.0 / self.aspect.1;
        let left = ART.x + (ART.w - w) / 2;
        let top = ART.y + 3;
        for x in ART.x.max(clip.x)..(ART.x + ART.w).min(clip.x + clip.w) {
            let edge = (x - ART.x).min(ART.x + ART.w - 1 - x);
            let tint = highlight_color(bg, accent, (edge * 40 / (ART.w / 2)) as u8);
            for y in ART.y.max(clip.y)..(ART.y + ART.h).min(clip.y + clip.h) {
                let color = if (left..left + w).contains(&x) && (top..top + h).contains(&y) {
                    im.sample(x - left, y - top, w, h)
                } else if (left - 3..left + w + 3).contains(&x) {
                    accent
                } else {
                    tint
                };
                pixels[y * W + x] = 0xff000000 | color;
            }
        }
        true
    }
}

fn decode(encoded: &str) -> Option<Image> {
    decode_png(&base64(encoded)?)
}

impl Image {
    pub(super) fn sample(&self, x: usize, y: usize, w: usize, h: usize) -> u32 {
        let sw = self.width.min((self.height * w / h).max(1));
        let sh = self.height.min((self.width * h / w).max(1));
        let u = (self.width - sw) / 2 + x * sw / w;
        let v = (self.height - sh) / 2 + y * sh / h;
        let i = (v * self.width + u) * 3;
        u32::from_be_bytes([0, self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]])
    }
}

pub(crate) fn decode_png(bytes: &[u8]) -> Option<Image> {
    if bytes.len() > MAX_FILE {
        return None;
    }
    let mut decoder = png::Decoder::new_with_limits(bytes, png::Limits { bytes: 1 << 20 });
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.ignore_checksums(false);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    let (width, height) = info.size();
    if !(1..=640).contains(&width)
        || !(1..=360).contains(&height)
        || info.color_type != png::ColorType::Rgb
        || info.bit_depth != png::BitDepth::Eight
        || info.interlaced
        || info.trns.is_some()
        || info.animation_control.is_some()
    {
        return None;
    }
    let mut rgb = vec![0; (width * height * 3) as usize];
    reader.next_frame(&mut rgb).ok()?;
    reader.finish().ok()?;
    Some(Image {
        width: width as usize,
        height: height as usize,
        rgb,
    })
}

// Standard padded Base64 only. Check the exact size before allocation.
fn base64(s: &str) -> Option<Vec<u8>> {
    let data = s.trim_end_matches('=');
    let padding = s.len() - data.len();
    if s.len() % 4 != 0 || padding > 2 || s.len() > MAX_FILE.div_ceil(3) * 4 {
        return None;
    }
    let len = s.len() / 4 * 3 - padding;
    if len > MAX_FILE {
        return None;
    }
    let mut out = Vec::with_capacity(len);
    let (mut bits, mut count) = (0u16, 0);
    for b in data.bytes() {
        let digit = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | u16::from(digit);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    (bits == 0).then_some(out)
}

#[cfg(test)]
#[test]
fn feature_media_limits() {
    assert!(base64(&"A".repeat(MAX_FILE.div_ceil(3) * 4)).is_none());
    for bad in ["A===", "AA=A", "AA", "AB==", "!!!!"] {
        assert!(base64(bad).is_none());
    }
    // RGB8 fixtures: 641x1 and 1x361 respectively.
    for bad in [
        "iVBORw0KGgoAAAANSUhEUgAAAoEAAAABCAIAAAAuHuMeAAAAGUlEQVR4nGP4z8AwikbRKBpFo2gUjSL6IwBr/36eVWM41QAAAABJRU5ErkJggg==",
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAFpCAIAAADSp9VdAAAAF0lEQVR4nGP4z8DAMIpH8SgexaN4UGIA0JJnp66Y+VoAAAAASUVORK5CYII=",
    ] { assert!(decode(bad).is_none()); }
}
