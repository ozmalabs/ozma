// SPDX-License-Identifier: AGPL-3.0-only
//! Retained CPU subcompositions. One compositor per authorized session.
//! Immutable RGBA8 or colour-managed surfaces, integer placement, back to front.
use std::{collections::BTreeMap, sync::Arc};

pub mod colour;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidSurface,
    DuplicateId,
    MissingOrForwardReference,
    UnusedNode,
    Budget,
    InvalidColour,
}

#[derive(Debug)]
pub struct Surface {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

fn size(width: u32, height: u32) -> Result<usize, Error> {
    if width == 0 || height == 0 {
        return Err(Error::InvalidSurface);
    }
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| {
            n.checked_mul(4)
                .filter(|&bytes| bytes <= isize::MAX as usize)
        })
        .ok_or(Error::InvalidSurface)
}

impl Surface {
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Arc<Self>, Error> {
        if pixels.len() != size(width, height)?
            || pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|[r, g, b, a]| r > a || g > a || b > a)
        {
            return Err(Error::InvalidSurface);
        }
        Ok(Arc::new(Self {
            width,
            height,
            pixels,
        }))
    }
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub child: u64,
    pub x: i32,
    pub y: i32,
    /// Applied once to the completed child, including its internal overlaps.
    pub opacity: u8,
}

#[derive(Debug)]
pub enum Content<S = Surface> {
    /// Use the same immutable handle while this picture is unchanged.
    Frame(Arc<S>),
    Group {
        width: u32,
        height: u32,
        layers: Vec<Placement>,
    },
}

impl<S> Clone for Content<S> {
    fn clone(&self) -> Self {
        match self {
            Self::Frame(f) => Self::Frame(Arc::clone(f)),
            Self::Group {
                width,
                height,
                layers,
            } => Self::Group {
                width: *width,
                height: *height,
                layers: layers.clone(),
            },
        }
    }
}

struct Entry<S> {
    content: Content<S>,
    output: Arc<S>,
}

pub struct Compositor<S = Surface> {
    current: BTreeMap<u64, Entry<S>>,
    budget: usize,
}

pub struct Render<S = Surface> {
    pub output: Arc<S>,
    /// Distinct groups rendered, in dependency order. A repeated placement
    /// does not cause an additional render of its child.
    pub rebuilt: Vec<u64>,
}

/// Internal raster operations used by the retained graph.
pub trait Raster: Sized {
    fn dimensions(&self) -> (u32, u32);
    fn storage(width: u32, height: u32) -> Result<usize, Error>;
    fn blank(width: u32, height: u32) -> Result<Self, Error>;
    fn over(&mut self, src: &Self, p: Placement) -> Result<(), Error>;
}

impl Raster for Surface {
    fn dimensions(&self) -> (u32, u32) {
        self.dimensions()
    }
    fn storage(width: u32, height: u32) -> Result<usize, Error> {
        size(width, height)
    }
    fn blank(width: u32, height: u32) -> Result<Self, Error> {
        Ok(Self {
            width,
            height,
            pixels: vec![0; Self::storage(width, height)?],
        })
    }
    fn over(&mut self, src: &Self, p: Placement) -> Result<(), Error> {
        draw(self, src, p);
        Ok(())
    }
}

impl<S: Raster> Compositor<S> {
    /// Limit total logical surface bytes per snapshot. The previous snapshot
    /// remains live until the new one succeeds. External handles may outlive it.
    pub fn new(budget: usize) -> Self {
        Self {
            current: BTreeMap::new(),
            budget,
        }
    }

    /// Children precede parents; the final node is the root. Dropping a node
    /// from a successful snapshot evicts it from the compositor's cache.
    pub fn render(&mut self, nodes: &[(u64, Content<S>)]) -> Result<Render<S>, Error> {
        let root = nodes.last().ok_or(Error::InvalidSurface)?.0;
        let mut next: BTreeMap<u64, Entry<S>> = BTreeMap::new();
        let mut used = std::collections::BTreeSet::new();
        let mut rebuilt = Vec::new();
        let mut remaining = self.budget;
        for (id, content) in nodes {
            if next.contains_key(id) {
                return Err(Error::DuplicateId);
            }
            let bytes = match content {
                Content::Frame(f) => {
                    let (w, h) = f.dimensions();
                    S::storage(w, h)?
                }
                Content::Group { width, height, .. } => S::storage(*width, *height)?,
            };
            remaining = remaining.checked_sub(bytes).ok_or(Error::Budget)?;
            let output = match content {
                Content::Frame(frame) => Arc::clone(frame),
                Content::Group {
                    width,
                    height,
                    layers,
                } => {
                    for layer in layers {
                        if !next.contains_key(&layer.child) {
                            return Err(Error::MissingOrForwardReference);
                        }
                        used.insert(layer.child);
                    }
                    let cached = self.current.get(id).filter(|old| {
                        matches!(&old.content,Content::Group{layers:prev,..} if prev==layers)
                            && old.output.dimensions() == (*width, *height)
                            && layers.iter().all(|p| {
                                self.current.get(&p.child).is_some_and(|prev| {
                                    Arc::ptr_eq(&prev.output, &next[&p.child].output)
                                })
                            })
                    });
                    if let Some(entry) = cached {
                        Arc::clone(&entry.output)
                    } else {
                        let mut surface = S::blank(*width, *height)?;
                        for layer in layers {
                            surface.over(&next[&layer.child].output, *layer)?;
                        }
                        rebuilt.push(*id);
                        Arc::new(surface)
                    }
                }
            };
            next.insert(
                *id,
                Entry {
                    content: content.clone(),
                    output,
                },
            );
        }
        if used.len() != nodes.len() - 1 {
            return Err(Error::UnusedNode);
        }
        let output = Arc::clone(&next[&root].output);
        self.current = next;
        Ok(Render { output, rebuilt })
    }
}

fn scale(v: u8, opacity: u8) -> u8 {
    ((u16::from(v) * u16::from(opacity) + 127) / 255) as u8
}

fn draw(dst: &mut Surface, src: &Surface, p: Placement) {
    let (x, y) = (i64::from(p.x), i64::from(p.y));
    let right = (x + i64::from(src.width)).min(i64::from(dst.width));
    let bottom = (y + i64::from(src.height)).min(i64::from(dst.height));
    for row in y.max(0)..bottom {
        for col in x.max(0)..right {
            let s = ((row - y) * i64::from(src.width) + col - x) as usize * 4;
            let d = (row * i64::from(dst.width) + col) as usize * 4;
            let inverse = 255 - scale(src.pixels[s + 3], p.opacity);
            for c in 0..4 {
                dst.pixels[d + c] =
                    scale(src.pixels[s + c], p.opacity) + scale(dst.pixels[d + c], inverse);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_unaddressable_snapshot_before_allocation() {
        assert_eq!(
            Surface::storage(u32::MAX, 1 << 30),
            Err(Error::InvalidSurface)
        );
        assert_eq!(
            colour::Light::storage(u32::MAX, 1 << 27),
            Err(Error::InvalidSurface)
        );
    }
    fn frame(r: u8, g: u8, b: u8) -> Content {
        Content::Frame(Surface::new(1, 1, vec![r, g, b, 255]).unwrap())
    }
    fn place(child: u64, x: i32) -> Placement {
        Placement {
            child,
            x,
            y: 0,
            opacity: 255,
        }
    }
    fn group(width: u32, layers: Vec<Placement>) -> Content {
        Content::Group {
            width,
            height: 1,
            layers,
        }
    }

    #[test]
    fn move_repeated_group_then_replace_one_source() {
        let mut c = Compositor::new(128);
        let mut nodes = vec![
            (1, frame(255, 0, 0)),
            (2, frame(0, 0, 255)),
            (3, group(1, vec![place(1, 0)])),
            (4, group(1, vec![place(2, 0)])),
            (5, group(2, vec![place(3, 0), place(4, 1)])),
            (6, group(4, vec![place(5, 0), place(5, 2)])),
        ];
        let first = c.render(&nodes).unwrap();
        assert_eq!(first.rebuilt, [3, 4, 5, 6]);
        assert_eq!(
            first.output.pixels(),
            [255, 0, 0, 255, 0, 0, 255, 255].repeat(2)
        );
        let same = c.render(&nodes).unwrap();
        assert!(same.rebuilt.is_empty());
        assert!(Arc::ptr_eq(&first.output, &same.output));
        nodes[5].1 = group(4, vec![place(5, -1), place(5, 2)]);
        assert_eq!(c.render(&nodes).unwrap().rebuilt, [6]);
        nodes[0].1 = frame(0, 255, 0);
        let changed = c.render(&nodes).unwrap();
        assert_eq!(changed.rebuilt, [3, 5, 6]);
        assert_eq!(
            changed.output.pixels(),
            [0, 0, 255, 255, 0, 0, 0, 0, 0, 255, 0, 255, 0, 0, 255, 255]
        );
        assert_eq!(first.output.pixels()[0], 255);
    }

    #[test]
    fn opacity_applies_after_internal_layering() {
        let nodes = [
            (1, frame(255, 0, 0)),
            (2, frame(0, 0, 255)),
            (3, frame(0, 255, 0)),
            (4, group(1, vec![place(1, 0), place(2, 0)])),
            (
                5,
                group(
                    1,
                    vec![
                        place(3, 0),
                        Placement {
                            opacity: 128,
                            ..place(4, 0)
                        },
                    ],
                ),
            ),
        ];
        assert_eq!(
            Compositor::new(20).render(&nodes).unwrap().output.pixels(),
            [0, 127, 128, 255]
        );
    }

    #[test]
    fn invalid_snapshot_cannot_displace_cache() {
        let mut c = Compositor::new(8);
        let valid = [(1, frame(1, 2, 3)), (2, group(1, vec![place(1, 0)]))];
        c.render(&valid).unwrap();
        let bad = |p| [(1, frame(3, 2, 1)), (2, group(1, vec![p]))];
        assert!(matches!(
            c.render(&bad(place(2, 0))),
            Err(Error::MissingOrForwardReference)
        ));
        assert!(matches!(
            c.render(&[(3, group(3, vec![]))]),
            Err(Error::Budget)
        ));
        assert!(matches!(
            c.render(&[(1, frame(1, 2, 3)), (1, frame(2, 3, 4))]),
            Err(Error::DuplicateId)
        ));
        assert!(matches!(
            c.render(&[(1, frame(1, 2, 3)), (2, frame(2, 3, 4))]),
            Err(Error::UnusedNode)
        ));
        assert!(c.render(&valid).unwrap().rebuilt.is_empty());
        assert!(Surface::new(1, 1, vec![255, 0, 0, 0]).is_err());
    }
}
