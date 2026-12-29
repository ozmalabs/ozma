// SPDX-License-Identifier: AGPL-3.0-only
//! Live native track dependencies. Identity is allocated by the owning node
//! after authorization, never by a remote subscriber. No frames live here.
use ozma_media::{FrameFormat, PixelFormat};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    Capture(FrameFormat),
    HostI420,
    Avc { max_fps: u32, max_kbps: u32 },
    Delivery,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Node {
    pub id: u64,
    pub input: Option<u64>,
    pub operation: Operation,
    /// Only retained host surface payloads, excluding in-flight work.
    pub reserved_bytes: u64,
}

#[derive(Default)]
struct State {
    next: u64,
    used: u64,
    limit: u64,
    nodes: BTreeMap<u64, Node>,
}

pub struct Graph(Mutex<State>);
pub struct Lease {
    graph: Arc<Graph>,
    id: u64,
    _parent: Option<Arc<Lease>>,
}

impl Graph {
    pub fn new(limit: u64) -> Arc<Self> {
        Arc::new(Self(Mutex::new(State {
            limit,
            ..State::default()
        })))
    }
    pub fn snapshot(&self) -> Vec<Node> {
        self.0.lock().unwrap().nodes.values().copied().collect()
    }
    pub fn capture(self: &Arc<Self>, format: FrameFormat) -> Arc<Lease> {
        self.insert(None, Operation::Capture(format), None).unwrap()
    }
    fn insert(
        self: &Arc<Self>,
        parent: Option<&Arc<Lease>>,
        operation: Operation,
        cache: Option<u64>,
    ) -> Option<Arc<Lease>> {
        let mut state = self.0.lock().unwrap();
        let reserved_bytes = cache
            .filter(|&n| n <= state.limit - state.used)
            .unwrap_or(0);
        state.next = state.next.checked_add(1)?;
        let id = state.next;
        state.used += reserved_bytes;
        state.nodes.insert(
            id,
            Node {
                id,
                input: parent.map(|p| p.id),
                operation,
                reserved_bytes,
            },
        );
        Some(Arc::new(Lease {
            graph: self.clone(),
            id,
            _parent: parent.cloned(),
        }))
    }
}

impl Lease {
    pub fn weak(self: &Arc<Self>) -> Weak<Self> {
        Arc::downgrade(self)
    }
    pub fn node(&self) -> Node {
        self.graph.0.lock().unwrap().nodes[&self.id]
    }
    /// Two entries, each retaining both RGB input and the converted I420 planes.
    /// Insufficient space selects uncached conversion without delaying playback.
    pub fn i420(self: &Arc<Self>) -> Option<Arc<Self>> {
        let Operation::Capture(f) = self.node().operation else {
            return None;
        };
        let channels = match f.pixel_format {
            PixelFormat::Rgb24 => 3,
            PixelFormat::Bgra => 4,
            _ => return None,
        };
        if f.width < 2 || f.height < 2 {
            return None;
        }
        let rgb = u64::from(f.width)
            .checked_mul(u64::from(f.height))?
            .checked_mul(channels)?;
        let yuv = u64::from(f.width & !1)
            .checked_mul(u64::from(f.height & !1))?
            .checked_mul(3)?
            / 2;
        let bytes = rgb.checked_add(yuv)?.checked_mul(2)?;
        self.graph
            .insert(Some(self), Operation::HostI420, Some(bytes))
    }
    pub fn avc(self: &Arc<Self>, max_fps: u32, max_kbps: u32) -> Option<Arc<Self>> {
        if self.node().operation != Operation::HostI420 || max_fps == 0 || max_kbps == 0 {
            return None;
        }
        self.graph
            .insert(Some(self), Operation::Avc { max_fps, max_kbps }, None)
    }
    pub fn delivery(self: &Arc<Self>) -> Option<Arc<Self>> {
        if !matches!(self.node().operation, Operation::Avc { .. }) {
            return None;
        }
        self.graph.insert(Some(self), Operation::Delivery, None)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.graph.0.lock().unwrap();
        let node = state.nodes.remove(&self.id).unwrap();
        state.used -= node.reserved_bytes;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bgra_accounts_for_four_byte_input() {
        let format = FrameFormat::new(PixelFormat::Bgra, 1920, 1080);
        for budget in [22_809_599, 22_809_600] {
            let graph = Graph::new(budget);
            let source = graph.capture(format);
            let yuv = source.i420().unwrap();
            assert_eq!(
                yuv.node().reserved_bytes,
                if budget == 22_809_600 { budget } else { 0 }
            );
        }
    }
    #[test]
    fn shared_cost_follows_last_consumer() {
        let graph = Graph::new(18_662_400);
        let source = graph.capture(FrameFormat::rgb24(1920, 1080));
        let yuv = source.i420().unwrap();
        assert_eq!(yuv.node().reserved_bytes, 18_662_400);
        let a = yuv.avc(30, 2000).unwrap().delivery().unwrap();
        let b = yuv.avc(15, 1000).unwrap().delivery().unwrap();
        drop(yuv);
        drop(a);
        assert_eq!(graph.snapshot().len(), 4);
        assert_eq!(source.i420().unwrap().node().reserved_bytes, 0);
        drop(b);
        assert_eq!(source.i420().unwrap().node().reserved_bytes, 18_662_400);
        drop(source);
        assert!(graph.snapshot().is_empty());
    }
    #[test]
    fn simultaneous_captures_cannot_overbook_the_cache() {
        let graph = Graph::new(36);
        let gate = Arc::new(std::sync::Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let gate = gate.clone();
                let capture = graph.capture(FrameFormat::rgb24(2, 2));
                std::thread::spawn(move || {
                    gate.wait();
                    capture.i420().unwrap()
                })
            })
            .collect();
        let leases: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        assert_eq!(
            leases
                .iter()
                .filter(|l| l.node().reserved_bytes == 36)
                .count(),
            1
        );
        assert_eq!(graph.snapshot().len(), 16);
        drop(leases);
        assert!(graph.snapshot().is_empty());
    }

    #[test]
    fn invalid_order_and_overflow_do_not_reserve() {
        let g = Graph::new(u64::MAX);
        let source = g.capture(FrameFormat::rgb24(u32::MAX, u32::MAX));
        assert!(
            source.i420().is_none()
                && source.avc(30, 1000).is_none()
                && source.delivery().is_none()
        );
        let odd = g.capture(FrameFormat::rgb24(3, 3)).i420().unwrap();
        assert_eq!(odd.node().reserved_bytes, 66);
        assert!(odd.avc(0, 1).is_none());
    }
}
