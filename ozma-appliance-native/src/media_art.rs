use super::{composition::ART, highlight_color, Area, Model, W};
use serde_json::Value;
use std::sync::{mpsc, Arc};

const MAX_FILE: usize = 256 * 1024;

// Per-canvas working set, bounded to four PNGs (640x360 RGB maximum each).
// Only artwork already received for the active display is eligible for reuse.
#[derive(Default)]
pub(super) struct Cache {
    entries: Vec<Arc<Source>>,
    generation: Option<u64>,
    worker: Option<Worker>,
    wanted: Option<Arc<str>>,
}

// Only one decode may be outstanding (including an unread result). Focus
// changes overwrite Cache::wanted instead of building up a work queue.
struct Worker {
    jobs: mpsc::SyncSender<Arc<str>>,
    results: mpsc::Receiver<Source>,
    busy: bool,
}

impl Worker {
    fn start() -> Option<Self> {
        let (jobs, requests) = mpsc::sync_channel::<Arc<str>>(1);
        let (done, results) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("artwork".into())
            .spawn(move || {
                for encoded in requests {
                    if done.send(Source::new(encoded)).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            jobs,
            results,
            busy: false,
        })
    }
}

impl Cache {
    pub(super) fn enable_async(&mut self) {
        if self.worker.is_none() {
            self.worker = Worker::start();
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.worker.as_ref().is_some_and(|worker| worker.busy)
    }

    pub(super) fn set_generation(&mut self, generation: Option<u64>) {
        if self.generation != generation {
            self.generation = generation;
            self.entries.clear();
            self.wanted = None;
        }
    }

    fn submit(&mut self) {
        if let (Some(worker), Some(key)) = (&mut self.worker, &self.wanted) {
            if !worker.busy {
                worker.busy = worker.jobs.try_send(key.clone()).is_ok();
                if !worker.busy {
                    // A failed worker falls back to synchronous lookup.
                    self.worker = None;
                }
            }
        }
    }

    pub(super) fn poll(&mut self) -> bool {
        let Some(worker) = &mut self.worker else {
            return false;
        };
        let source = match worker.results.try_recv() {
            Ok(source) => source,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.worker = None;
                return self.wanted.take().is_some();
            }
        };
        worker.busy = false;
        // Allocation identity is a request token: even identical bytes after
        // a display reset cannot match a previous generation's completion.
        if self
            .wanted
            .as_ref()
            .is_some_and(|key| Arc::ptr_eq(key, &source.encoded))
        {
            self.wanted = None;
            let repaint = source.image.is_some();
            self.insert(source);
            return repaint;
        }
        self.submit();
        self.worker.is_none() && self.wanted.take().is_some()
    }

    fn insert(&mut self, source: Source) -> Arc<Source> {
        if self.entries.len() == 4 {
            self.entries.remove(0);
        }
        let source = Arc::new(source);
        self.entries.push(source.clone());
        source
    }

    fn get(&mut self, encoded: &str) -> Option<Arc<Source>> {
        if let Some(i) = self.entries.iter().position(|s| &*s.encoded == encoded) {
            self.wanted = None;
            let source = self.entries.remove(i);
            self.entries.push(source.clone());
            return Some(source);
        }
        if self.worker.is_some() {
            if self.wanted.as_deref() != Some(encoded) {
                self.wanted = Some(encoded.into());
            }
            self.submit();
            if self.worker.is_some() {
                return None;
            }
            self.wanted = None;
        }
        Some(self.insert(Source::new(encoded.into())))
    }
}

#[test]
fn reuse_across_focus_and_evict_lru() {
    let mut c = Cache::default();
    let a = c.get("bad-a").unwrap();
    let b = c.get("bad-b").unwrap();
    c.get("bad-c");
    c.get("bad-d");
    assert!(Arc::ptr_eq(&a, &c.get("bad-a").unwrap()));
    c.get("bad-e");
    assert!(!Arc::ptr_eq(&b, &c.get("bad-b").unwrap()));
    assert_eq!(c.entries.len(), 4);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const RED: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAADUlEQVR4nGP4z8AARAAI/gH/xp559wAAAABJRU5ErkJggg==";

    fn drain(cache: &mut Cache) -> usize {
        let timeout = Instant::now() + Duration::from_secs(3);
        let mut repaints = 0;
        while cache.pending() {
            assert!(Instant::now() < timeout);
            repaints += usize::from(cache.poll());
            std::thread::yield_now();
        }
        assert!(!cache.poll());
        repaints
    }

    #[test]
    fn latest_request_wins_and_failures_are_cached() {
        let mut cache = Cache::default();
        cache.enable_async();
        for i in 0..100 {
            assert!(cache.get(&i.to_string()).is_none());
        }
        assert!(cache.get(RED).is_none());
        assert!(cache.get(RED).is_none());
        assert_eq!(drain(&mut cache), 1);
        assert_eq!(cache.entries.len(), 1);
        assert!(cache.get(RED).unwrap().image.is_some());
        assert!(cache.get("bad").is_none());
        assert_eq!(drain(&mut cache), 0);
        assert!(cache.get("bad").unwrap().image.is_none());
        assert!(!cache.pending());
    }

    #[test]
    fn reset_rejects_identical_in_flight_art_and_hidden_cancels() {
        let mut cache = Cache::default();
        cache.enable_async();
        cache.set_generation(Some(1));
        assert!(cache.get(RED).is_none());
        let old = cache.wanted.clone().unwrap();
        cache.set_generation(Some(2));
        assert!(cache.get(RED).is_none());
        assert_eq!(drain(&mut cache), 1);
        assert!(!Arc::ptr_eq(&old, &cache.get(RED).unwrap().encoded));
        cache.set_generation(None);
        assert!(cache.entries.is_empty());
        assert!(cache.get(RED).is_none());
        assert!(Art::new(None, &mut cache, None).is_none());
        assert_eq!(drain(&mut cache), 0);
        assert!(cache.entries.is_empty());
    }
}

struct Source {
    encoded: Arc<str>,
    image: Option<Image>,
}

impl Source {
    fn new(encoded: Arc<str>) -> Self {
        Self {
            image: decode(&encoded),
            encoded,
        }
    }
}

pub(crate) struct Image {
    width: usize,
    height: usize,
    rgb: Vec<u8>,
}

pub(crate) struct Feature {
    index: usize,
    source: Arc<Source>,
}

impl Feature {
    pub(crate) fn matches(&self, m: &Model) -> bool {
        m.focus == Some(self.index) && m.feature_asset() == Some(self.source.encoded.as_ref())
    }
}

impl Model {
    pub fn feature_asset(&self) -> Option<&str> {
        if self.motif() == Some(crate::layout::Motif::Hidden) {
            return None;
        }
        let media = self.focused_media()?;
        if media.get("artwork").is_some()
            || !matches!(
                media["role"].as_str(),
                Some("poster" | "cover" | "backdrop" | "thumbnail")
            )
        {
            return None;
        }
        let asset = media["asset"].as_str()?;
        (asset.len() == 64
            && asset
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .then_some(asset)
    }

    /// Supply only bytes resolved by the trusted host for the current asset.
    #[allow(dead_code)]
    pub fn set_feature_png(&mut self, asset: &str, bytes: &[u8]) -> bool {
        self.install_feature(asset, decode_png(bytes))
    }

    pub(crate) fn install_feature(&mut self, asset: &str, image: Option<Image>) -> bool {
        self.feature_image = None;
        if self.feature_asset() != Some(asset) {
            return false;
        }
        let Some(image) = image else {
            return false;
        };
        self.feature_image = Some(Feature {
            index: self.focus.unwrap(),
            source: Arc::new(Source {
                encoded: asset.into(),
                image: Some(image),
            }),
        });
        true
    }
}

pub(super) struct Art {
    hosted: bool,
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

    pub(super) fn new(
        media: Option<&Value>,
        cache: &mut Cache,
        feature: Option<&Feature>,
    ) -> Option<Self> {
        let request = cache.wanted.take();
        let v = media?;
        let hosted = v.get("asset").is_some();
        let aspect = match v["role"]
            .as_str()
            .unwrap_or(if hosted { "backdrop" } else { "" })
        {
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
        let source = if hosted {
            feature?.source.clone()
        } else {
            let encoded = v["artwork"]
                .as_str()?
                .strip_prefix("data:image/png;base64,")?;
            if encoded.is_empty() || encoded.len() > MAX_FILE.div_ceil(3) * 4 {
                return None;
            }
            cache.wanted = request;
            cache.get(encoded)?
        };
        Some(Self {
            hosted,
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
                let color = if self.hosted {
                    // Feather the panorama into the page, keeping the centre at full contrast.
                    let u = x - ART.x;
                    let v = y - ART.y;
                    let feather = |distance: usize, width: usize| {
                        let t = (distance * 255 / width).min(255);
                        t * t * (765 - 2 * t) / (255 * 255)
                    };
                    let fade = (feather(edge, 96) * feather(v.min(ART.h - 1 - v), 34) / 255) as u8;
                    let panorama = im.sample(u, v, ART.w, ART.h);
                    if self.aspect == (ART.w, ART.h) {
                        highlight_color(bg, panorama, fade)
                    } else if (left..left + w).contains(&x) && (top..top + h).contains(&y) {
                        im.sample(x - left, y - top, w, h)
                    } else {
                        highlight_color(bg, highlight_color(tint, panorama, 46), fade)
                    }
                } else if (left..left + w).contains(&x) && (top..top + h).contains(&y) {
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
