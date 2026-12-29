// SPDX-License-Identifier: AGPL-3.0-only
//! Two synthetic sources. Each socket is bound to its own session, epoch and
//! revision. A cumulative missing-tile bitmap travels on existing feedback.
use super::*;
use ozma_video::regions::{Compiler, Limits};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

const SIDE: usize = 128;
const WINDOW: u64 = 4;

/// Fixture scheduling policy: bounded per-viewer work, shared source ticks.
/// Feedback may only reduce the server's limit. Slow receivers skip source
/// observations, never intermediate operations in their own encoder history.
struct Schedule {
    stride: u64,
    steady: u8,
    work_us: u64,
}
impl Schedule {
    fn new() -> Self {
        Self {
            stride: 1,
            steady: 0,
            work_us: 0,
        }
    }
    fn update(&mut self, pressure: u8, feedback_ms: u128) {
        if pressure != 0 || feedback_ms > 50 || self.work_us > WINDOW * 16_667 {
            self.stride = if pressure == 2 || feedback_ms > 100 {
                3
            } else {
                2
            };
            self.steady = 0;
        } else if self.stride > 1 {
            self.steady += 1;
            if self.steady == 3 {
                self.stride -= 1;
                self.steady = 0;
            }
        }
        self.work_us = 0;
    }
}

// Small sources keep their original one-word feedback. Large sources send
// only nonempty 32-tile groups, in strictly increasing order.
fn feedback(ack: &[u8], seq: u64, count: usize) -> Option<Vec<usize>> {
    if ack.get(..8)? != seq.to_be_bytes() || !(1..=4096).contains(&count) {
        return None;
    }
    let mut ids = Vec::new();
    let mut previous = None;
    let mut group = |index: usize, bits: u32| {
        if previous.is_some_and(|n| index <= n) || index >= count.div_ceil(32) {
            return None;
        }
        previous = Some(index);
        for bit in 0..32 {
            if bits & (1 << bit) != 0 {
                let id = index * 32 + bit;
                if id >= count {
                    return None;
                }
                ids.push(id);
            }
        }
        Some(())
    };
    if count <= 32 {
        group(0, u32::from_be_bytes(ack[8..].try_into().ok()?))?;
    } else {
        let (groups, tail) = ack[8..].as_chunks::<5>();
        if !tail.is_empty() {
            return None;
        }
        for g in groups {
            let bits = u32::from_be_bytes(g[1..].try_into().ok()?);
            if bits == 0 {
                return None;
            }
            group(g[0] as usize, bits)?;
        }
    }
    Some(ids)
}

fn render(camera: bool, width: usize, height: usize, t: usize) -> Vec<u8> {
    render_rect(camera, width, height, t, 0, 0, width, height)
}

#[allow(clippy::too_many_arguments)]
fn render_rect(
    camera: bool,
    width: usize,
    height: usize,
    t: usize,
    left: usize,
    top: usize,
    w: usize,
    h: usize,
) -> Vec<u8> {
    let mut frame = vec![0; w * h * 4];
    for (i, p) in frame.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (left + i % w, top + i / w);
        *p = if camera {
            let dx = x.abs_diff(128 + t % 40);
            let dy = y.abs_diff(116);
            if dx * dx + dy * dy < 55 * 55 {
                [240, 190, 130, 255]
            } else {
                [45, (y + t) as u8, x as u8, 255]
            }
        } else if (y < SIDE && x < SIDE * 2) || (height == 1080 && y >= 1024 && x >= 1792) {
            let row = y + t * 3;
            [(x ^ row) as u8, (row * 3) as u8, (x * 7 + row) as u8, 255]
        } else if x.abs_diff(t * 7 % width) < 10 && y.abs_diff(200) < 10 {
            [245, 50, 25, 255]
        } else {
            [(x / 8) as u8, (y / 4) as u8, 100, 255]
        };
    }
    frame
}

// Only the immutable synthetic desktop is shared. Keep a bounded rolling
// window of pixels and digests. A lagging subscriber computes its own miss.
struct Tile {
    pixels: Vec<u8>,
    digest: [u8; 32],
}
struct Image {
    tiles: Vec<Arc<Tile>>,
    digest: [u8; 32],
}
type Slot = Arc<std::sync::OnceLock<Image>>;
type Frames = std::collections::VecDeque<(u64, Slot)>;
#[derive(Default, Clone)]
pub(super) struct Desktop {
    cache: Arc<std::sync::Mutex<Frames>>,
    origin: Arc<std::sync::OnceLock<Instant>>,
    background: Arc<std::sync::OnceLock<Vec<Arc<Tile>>>>,
}
impl Tile {
    fn new(id: usize, t: usize) -> Self {
        let x = id % 15 * SIDE;
        let y = id / 15 * SIDE;
        let pixels = render_rect(false, 1920, 1080, t, x, y, SIDE, SIDE.min(1080 - y));
        let digest = Sha256::digest(&pixels).into();
        Self { pixels, digest }
    }
}

impl Desktop {
    fn image(&self, tick: u64) -> Image {
        let base = self.background.get_or_init(|| {
            (0..135)
                .map(|id| {
                    let mut tile = Tile::new(id, 0);
                    // At tick zero the pointer intersects only the first tile of row two.
                    if id == 15 {
                        tile = Tile::new(id, 100);
                    }
                    Arc::new(tile)
                })
                .collect()
        });
        let mut tiles = base.clone();
        let t = tick as usize;
        let pointer = t * 7 % 1920;
        for id in [0, 1, 134]
            .into_iter()
            .chain((pointer.saturating_sub(9) / SIDE + 15)..=((pointer + 9).min(1919) / SIDE + 15))
        {
            tiles[id] = Arc::new(Tile::new(id, t));
        }
        let mut hash = Sha256::new();
        for tile in &tiles {
            hash.update(tile.digest);
        }
        Image {
            tiles,
            digest: hash.finalize().into(),
        }
    }
    fn tick(&self) -> u64 {
        1 + (self.origin.get_or_init(Instant::now).elapsed().as_nanos() / 16_666_667) as u64
    }
}

struct Producer {
    hashes: Vec<[u8; 32]>,
    compiler: Compiler,
    positions: Vec<Option<u64>>,
    limits: Limits,
    camera: bool,
    width: usize,
    height: usize,
}

impl Producer {
    fn new(camera: bool, full: bool) -> Option<Self> {
        let (width, height) = if camera {
            (256, 256)
        } else if full {
            (1920, 1080)
        } else {
            (1024, 512)
        };
        let mut compiler = Compiler::new(width, height, SIDE as u32, 1, 1).ok()?;
        compiler.set_probe_interval(6);
        let count = compiler.region_count();
        let positions = vec![None; count];
        let limits = Limits {
            updates: count,
            bytes: width as usize * height as usize * 4 + count * 64,
            temporal_pixels: width as usize * height as usize,
        };
        Some(Self {
            hashes: vec![[0; 32]; count],
            compiler,
            positions,
            limits,
            camera,
            width: width as usize,
            height: height as usize,
        })
    }
    fn prepare(&mut self, seq: u64, tick: u64, desktop: Option<&Desktop>) -> Option<Vec<u8>> {
        let started = Instant::now();
        let mut hit = false;
        let (batch, digest) = if let Some(shared) = desktop {
            let slot = {
                let mut cache = shared.cache.lock().ok()?;
                if let Some((_, frame)) = cache.iter().find(|(s, _)| *s == tick) {
                    frame.clone()
                } else {
                    if cache.len() == 8 {
                        cache.pop_front();
                    }
                    let slot = Slot::default();
                    cache.push_back((tick, slot.clone()));
                    slot
                }
            };
            hit = true;
            let image = slot.get_or_init(|| {
                hit = false;
                shared.image(tick)
            });
            let inputs: Vec<_> = image
                .tiles
                .iter()
                .enumerate()
                .filter(|(id, tile)| {
                    self.positions[*id].is_none() || self.hashes[*id] != tile.digest
                })
                .map(|(id, tile)| (id as u32, tile.pixels.clone()))
                .collect();
            let batch = self
                .compiler
                .encode_sparse(&inputs, &self.positions, self.limits)
                .ok()??;
            for (id, _) in inputs {
                self.hashes[id as usize] = image.tiles[id as usize].digest;
            }
            (batch, image.digest)
        } else {
            let pixels = render(self.camera, self.width, self.height, seq as usize);
            (
                self.compiler
                    .encode(&pixels, &self.positions, self.limits)
                    .ok()??,
                Sha256::digest(pixels).into(),
            )
        };
        let mut message = Vec::with_capacity(batch.bytes + batch.updates.len() * 36 + 48);
        message.extend(seq.to_be_bytes());
        message.extend(digest);
        message.extend(
            ((batch.updates.len() as u32)
                | (u32::from(hit) << 31)
                | (u32::from(desktop.is_some()) << 30))
                .to_be_bytes(),
        );
        message.extend([0; 4]);
        if desktop.is_some() {
            message.extend(tick.to_be_bytes());
        }
        for update in batch.updates {
            self.positions[update.id as usize] = Some(update.sequence);
            message.extend(update.id.to_be_bytes());
            message.extend((update.packet.len() as u32).to_be_bytes());
            message.extend(Sha256::digest(&update.packet));
            message.extend(update.packet);
        }
        message[44..48].copy_from_slice(&(started.elapsed().as_micros() as u32).to_be_bytes());
        Some(message)
    }
}

async fn run(
    mut socket: WebSocket,
    link: &Link,
    camera: bool,
    full: bool,
    desktop: &Desktop,
    recording: bool,
) -> Option<()> {
    let mut producer = Producer::new(camera, full)?;
    let count = producer.positions.len();
    let mut pace = tokio::time::interval(Duration::from_nanos(16_666_667));
    let mut previous = 0;
    let mut schedule = Schedule::new();
    pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Encoder history stays per socket because repair positions can diverge.
    for seq in 1u64..=3600 {
        pace.tick().await;
        if !link.live() {
            return None;
        }
        let shared = (full && !camera).then(|| desktop.clone());
        let tick = if shared.is_some() {
            let mut tick = desktop.tick();
            let min_tick = previous + schedule.stride;
            if tick < min_tick {
                let next =
                    *desktop.origin.get()? + Duration::from_nanos((min_tick - 1) * 16_666_667);
                tokio::time::sleep_until(next.into()).await;
                tick = desktop.tick();
            }
            if tick < min_tick || !link.live() {
                return None;
            }
            previous = tick;
            tick
        } else {
            seq
        };
        if recording && seq > 1 && (seq - 1).is_multiple_of(300) {
            producer.positions.fill(None);
        }
        producer
            .compiler
            .set_probe_interval(if schedule.stride == 1 { 6 } else { 12 });
        let start = Instant::now();
        let (next, message) = tokio::task::spawn_blocking(move || {
            let result = producer.prepare(seq, tick, shared.as_ref());
            (producer, result)
        })
        .await
        .ok()?;
        producer = next;
        schedule.work_us += start.elapsed().as_micros() as u64;
        let message = message?;
        if !link.live() {
            return None;
        }
        tokio::time::timeout(
            Duration::from_secs(3),
            socket.send(Message::Binary(message)),
        )
        .await
        .ok()?
        .ok()?;
        if seq.is_multiple_of(WINDOW) {
            let sent = Instant::now();
            let Message::Binary(ack) = tokio::time::timeout(Duration::from_secs(5), socket.recv())
                .await
                .ok()??
                .ok()?
            else {
                return None;
            };
            let ack = if full && !camera {
                let (&pressure, rest) = ack.split_last()?;
                if pressure > 2 {
                    return None;
                }
                schedule.update(pressure, sent.elapsed().as_millis());
                rest
            } else {
                &ack
            };
            for id in feedback(ack, seq, count)? {
                producer.positions[id] = None;
            }
        }
    }
    Some(())
}

pub(super) async fn connect(
    State(room): State<Arc<Room>>,
    Path(source): Path<String>,
    Query(access): Query<Access>,
    ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    let (camera, link) = match source.as_str() {
        "desktop" => (false, room.desktop.clone()),
        "full" => (false, room.desktop.clone()),
        "mirror" => (false, room.mirror.clone()),
        "camera" => (true, room.camera.clone()),
        _ => return Err(StatusCode::FORBIDDEN),
    };
    if !room.authorized(&link, &access.token) {
        return Err(StatusCode::FORBIDDEN);
    }
    let slot = link
        .active
        .clone()
        .try_lock_owned()
        .map_err(|_| StatusCode::CONFLICT)?;
    Ok(ws
        .max_message_size(649)
        .max_frame_size(649)
        .on_upgrade(move |socket| async move {
            let _slot = slot;
            let recording=source=="mirror" && std::env::var("OV_RECORD_MIRROR").as_deref()==Ok("1");
            tokio::select! {biased; _=link.revoked.cancelled()=>{},_=run(socket,&link,camera,source!="desktop",&room.shared_desktop,recording)=>{}}
        }))
}

#[test]
fn pressure_reduces_only_the_affected_viewer() {
    let mut slow = Schedule::new();
    let fast = Schedule::new();
    slow.update(2, 10);
    assert_eq!(slow.stride, 3);
    assert_eq!(fast.stride, 1);
    for _ in 0..6 {
        slow.update(0, 10);
    }
    assert_eq!(slow.stride, 1);
    slow.work_us = 90_000;
    slow.update(0, 5);
    assert_eq!(slow.stride, 2);
}

#[test]
fn sparse_observations_match_full_render() {
    let desktop = Desktop::default();
    for tick in [1, 18, 274, 275, 512] {
        let image = desktop.image(tick);
        let pixels = render(false, 1920, 1080, tick as usize);
        for (id, tile) in image.tiles.iter().enumerate() {
            for (row, bytes) in tile.pixels.chunks_exact(4 * SIDE).enumerate() {
                let offset = ((id / 15 * SIDE + row) * 1920 + id % 15 * SIDE) * 4;
                assert_eq!(bytes, &pixels[offset..offset + 4 * SIDE]);
            }
        }
    }
}

#[test]
fn sparse_feedback_is_canonical() {
    let mut ack = 4u64.to_be_bytes().to_vec();
    assert_eq!(feedback(&ack, 4, 135), Some(vec![]));
    ack.extend([0, 128, 0, 0, 2, 4, 0, 0, 0, 64]);
    assert_eq!(feedback(&ack, 4, 135), Some(vec![1, 31, 134]));
    assert_eq!(feedback(&ack, 4, 134), None);
    assert_eq!(feedback(&ack, 8, 135), None);
    ack.extend([4, 0, 0, 0, 1]);
    assert_eq!(feedback(&ack, 4, 135), None);
    ack.pop();
    assert_eq!(feedback(&ack, 4, 135), None);
}
