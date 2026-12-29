// SPDX-License-Identifier: AGPL-3.0-only
//! Local conference operations. The owner supplies authenticated participant IDs
//! and current grants for *derived* media on every call. Forward-only or exact
//! delivery rights do not confer these grants. Outputs carry no fidelity claim.
use ozma_media::composition::{self, Compositor, Content, Placement, Surface};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub type Participant = u32;

/// Owner-maintained policy for one recipient, never supplied by a layout client.
pub struct Grants {
    pub recipient: Participant,
    pub compose: BTreeSet<Participant>,
    pub mix: BTreeSet<Participant>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Denied,
    InvalidLayout,
    MissingFrame,
    Composition(composition::Error),
    InvalidAudio,
    OutOfSync(Participant),
}

/// Keep one instance per authorized session. Reuse immutable frame handles
/// across views. Changing a row invalidates that row and its parent only.
pub struct Gallery(Compositor);

pub struct View {
    pub recipient: Participant,
    pub surface: Arc<Surface>,
    pub rebuilt_rows: usize,
}

impl Gallery {
    /// Logical bytes per snapshot, including inputs, rows and final surface.
    pub fn new(bytes: usize) -> Self {
        Self(Compositor::new(bytes))
    }

    /// Ordered rows of native-size tiles. Pin by placing a participant first;
    /// omit hidden participants. Shorter rows and tiles get transparent padding.
    pub fn render(
        &mut self,
        grants: &Grants,
        rows: &[&[Participant]],
        frames: &BTreeMap<Participant, Arc<Surface>>,
    ) -> Result<View, Error> {
        if rows.is_empty() || rows.iter().any(|r| r.is_empty()) {
            return Err(Error::InvalidLayout);
        }
        if rows
            .iter()
            .flat_map(|r| r.iter())
            .any(|id| !grants.compose.contains(id))
        {
            return Err(Error::Denied);
        }
        let mut nodes = Vec::new();
        let mut seen = BTreeSet::new();
        let mut layers = Vec::new();
        let (mut width, mut height) = (0u32, 0u32);
        for (index, row) in rows.iter().enumerate() {
            let (mut w, mut h) = (0u32, 0u32);
            let mut tiles = Vec::new();
            for &id in *row {
                let frame = frames.get(&id).ok_or(Error::MissingFrame)?;
                if seen.insert(id) {
                    nodes.push((u64::from(id), Content::Frame(frame.clone())));
                }
                tiles.push(Placement {
                    child: u64::from(id),
                    x: w.try_into().map_err(|_| Error::InvalidLayout)?,
                    y: 0,
                    opacity: 255,
                });
                let (fw, fh) = frame.dimensions();
                w = w.checked_add(fw).ok_or(Error::InvalidLayout)?;
                h = h.max(fh);
            }
            let child = (1u64 << 32) + index as u64;
            nodes.push((
                child,
                Content::Group {
                    width: w,
                    height: h,
                    layers: tiles,
                },
            ));
            layers.push(Placement {
                child,
                x: 0,
                y: height.try_into().map_err(|_| Error::InvalidLayout)?,
                opacity: 255,
            });
            width = width.max(w);
            height = height.checked_add(h).ok_or(Error::InvalidLayout)?;
        }
        nodes.push((
            u64::MAX,
            Content::Group {
                width,
                height,
                layers,
            },
        ));
        let render = self.0.render(&nodes).map_err(Error::Composition)?;
        Ok(View {
            recipient: grants.recipient,
            surface: render.output,
            rebuilt_rows: render.rebuilt.len().saturating_sub(1),
        })
    }
}

/// Mono signed PCM on a shared sample clock. One block per participant.
pub struct Block<'a> {
    pub start: u64,
    pub samples: &'a [i16],
}

#[derive(Debug, PartialEq, Eq)]
pub struct Mix {
    pub recipient: Participant,
    pub start: u64,
    pub samples: Vec<i16>,
    pub clipped: usize,
    pub speaker: Option<Participant>,
}

/// Mix one playout interval, excluding the recipient before summation and
/// metering. The owner chooses the interval and skew in samples. Shift within
/// the interval with zero fill; reject larger skew without retaining a queue.
/// Speaker is highest in-window energy, lowest ID on ties, None for silence.
pub fn mix_minus(
    grants: &Grants,
    blocks: &BTreeMap<Participant, Block<'_>>,
    start: u64,
    len: usize,
    max_skew: usize,
) -> Result<Mix, Error> {
    if len == 0 || len > 48_000 || max_skew >= len || start.checked_add(len as u64).is_none() {
        return Err(Error::InvalidAudio);
    }
    let mut sums = vec![0i64; len]; // At most 2^32 distinct i16 contributors.
    let mut speaker = None;
    let mut loudest = 0;
    for (&id, block) in blocks {
        if id == grants.recipient {
            continue;
        }
        if !grants.mix.contains(&id) {
            return Err(Error::Denied);
        }
        if block.samples.len() != len || block.start.checked_add(len as u64).is_none() {
            return Err(Error::InvalidAudio);
        }
        if block.start.abs_diff(start) > max_skew as u64 {
            return Err(Error::OutOfSync(id));
        }
        let src = start.saturating_sub(block.start) as usize;
        let dst = block.start.saturating_sub(start) as usize;
        let mut energy = 0i64;
        for (sum, &sample) in sums[dst..].iter_mut().zip(&block.samples[src..]) {
            let value = i64::from(sample);
            *sum += value;
            energy += value * value;
        }
        if energy > loudest {
            speaker = Some(id);
            loudest = energy;
        }
    }
    let mut clipped = 0;
    let samples = sums
        .into_iter()
        .map(|sum| {
            let limited = sum.clamp(i16::MIN.into(), i16::MAX.into());
            clipped += usize::from(limited != sum);
            limited as i16
        })
        .collect();
    Ok(Mix {
        recipient: grants.recipient,
        start,
        samples,
        clipped,
        speaker,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grants(recipient: Participant) -> Grants {
        Grants {
            recipient,
            compose: [1, 2, 3].into(),
            mix: [1, 2, 3].into(),
        }
    }

    fn pixel(red: u8) -> Arc<Surface> {
        Surface::new(1, 1, vec![red, 0, 0, 255]).unwrap()
    }

    #[test]
    fn personalized_order_reuses_common_row_and_invalidates_changed_picture() {
        let mut gallery = Gallery::new(44);
        let mut frames = BTreeMap::from([(1, pixel(10)), (2, pixel(20)), (3, pixel(30))]);
        let first = gallery
            .render(&grants(1), &[&[1, 2], &[3]], &frames)
            .unwrap();
        assert_eq!(first.rebuilt_rows, 2);
        assert_eq!(
            first.surface.pixels(),
            &[10, 0, 0, 255, 20, 0, 0, 255, 30, 0, 0, 255, 0, 0, 0, 0]
        );
        let rows: &[&[Participant]] = &[&[1, 2], &[2, 3]];
        let second = gallery.render(&grants(2), rows, &frames).unwrap();
        assert_eq!((second.recipient, second.rebuilt_rows), (2, 1));
        assert_eq!(
            &second.surface.pixels()[8..],
            &[20, 0, 0, 255, 30, 0, 0, 255]
        );
        let same = gallery.render(&grants(2), rows, &frames).unwrap();
        assert!(Arc::ptr_eq(&same.surface, &second.surface));
        frames.insert(3, pixel(50));
        let changed = gallery.render(&grants(2), rows, &frames).unwrap();
        assert_eq!(changed.rebuilt_rows, 1);
        assert_eq!(changed.surface.pixels()[12], 50);
    }

    #[test]
    fn cache_hit_requires_current_composition_grant_and_budget() {
        let mut gallery = Gallery::new(12);
        let frames = BTreeMap::from([(1, pixel(1))]);
        let mut rights = grants(2);
        gallery.render(&rights, &[&[1]], &frames).unwrap();
        rights.compose.clear();
        assert!(matches!(
            gallery.render(&rights, &[&[1]], &frames),
            Err(Error::Denied)
        ));
        assert!(matches!(
            gallery.render(&grants(2), &[&[1, 1]], &frames),
            Err(Error::Composition(composition::Error::Budget))
        ));
        assert!(matches!(
            gallery.render(&grants(2), &[&[3]], &frames),
            Err(Error::MissingFrame)
        ));
    }

    #[test]
    fn minus_precedes_clipping_and_metering() {
        let mut blocks = BTreeMap::from([
            (
                1,
                Block {
                    start: 0,
                    samples: &[32767, -32768],
                },
            ),
            (
                2,
                Block {
                    start: 0,
                    samples: &[20000, -20000],
                },
            ),
            (
                3,
                Block {
                    start: 0,
                    samples: &[20000, -20000],
                },
            ),
        ]);
        let one = mix_minus(&grants(1), &blocks, 0, 2, 0).unwrap();
        assert_eq!(one.samples, [32767, -32768]);
        assert_eq!((one.clipped, one.speaker), (2, Some(2)));
        let two = mix_minus(&grants(2), &blocks, 0, 2, 0).unwrap();
        assert_eq!(two.speaker, Some(1));
        blocks.get_mut(&3).unwrap().samples = &[-20000, 20000];
        let cancelled = mix_minus(&grants(1), &blocks, 0, 2, 0).unwrap();
        assert_eq!(cancelled.samples, [0, 0]);
        assert_eq!(cancelled.clipped, 0);
        let partial = mix_minus(&grants(2), &blocks, 0, 2, 0).unwrap();
        assert_eq!(partial.samples, [12767, -12768]);
        let mut rights = grants(2);
        rights.mix.remove(&3);
        assert_eq!(mix_minus(&rights, &blocks, 0, 2, 0), Err(Error::Denied));
    }

    #[test]
    fn skew_is_bounded_and_meter_ignores_discarded_samples() {
        let blocks = BTreeMap::from([
            (
                1,
                Block {
                    start: 9,
                    samples: &[32767, 1, 2],
                },
            ),
            (
                2,
                Block {
                    start: 11,
                    samples: &[5, 6, 0],
                },
            ),
        ]);
        let mix = mix_minus(&grants(3), &blocks, 10, 3, 1).unwrap();
        assert_eq!(mix.samples, [1, 7, 6]);
        assert_eq!(mix.speaker, Some(2));
        assert_eq!(
            mix_minus(&grants(3), &blocks, 10, 3, 0),
            Err(Error::OutOfSync(1))
        );
        assert_eq!(
            mix_minus(&grants(3), &blocks, u64::MAX, 3, 1),
            Err(Error::InvalidAudio)
        );
        let quiet = mix_minus(&grants(3), &BTreeMap::new(), 10, 3, 0).unwrap();
        assert_eq!(quiet.samples, [0; 3]);
        assert_eq!(quiet.speaker, None);
    }
}
