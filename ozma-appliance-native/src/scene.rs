// SPDX-License-Identifier: AGPL-3.0-only
//! Connection-local adapter for the video + PNG subset of the scene graph.
use ozma_display_protocol::{
    proto::{self, scene_node::Content, scene_op::Operation},
    scene_convert,
};
use ozma_protocol::scene::{
    CommitStatus, ImageResource, SceneReceiver, SceneSnapshot, VideoSurface,
};
use std::{collections::HashSet, sync::Arc};

// Share the CPU renderer without pulling in the native client's media stack.
#[path = "../../ozma-client/src/scene_render.rs"]
mod renderer;

const WIDTH: usize = 1280;
const HEIGHT: usize = 720;
const AREA: usize = WIDTH * HEIGHT;
const MAX_NODES: usize = 512;
const CACHE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame(Arc<[u32]>);

impl Frame {
    pub fn pixels(&self) -> &[u32] {
        &self.0
    }
}

pub(crate) struct Scene {
    receiver: SceneReceiver,
    // Deltas apply to the latest accepted graph, even while its images load.
    graph: Option<proto::SceneSnapshot>,
    serial: u64,
    resource_count: usize,
    background: Option<Frame>,
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            receiver: SceneReceiver::new(
                SceneSnapshot {
                    revision: 0,
                    full_display: VideoSurface { id: 1, channel: 2 },
                },
                CACHE_BYTES,
            ),
            graph: None,
            serial: 0,
            resource_count: 0,
            background: None,
        }
    }
}

impl Scene {
    pub(crate) fn resource(&mut self, bytes: &[u8]) -> Result<Option<Frame>, ()> {
        let id = ImageResource::decode(bytes).ok_or(())?.id;
        let new = self.receiver.image(id).is_none();
        if new && self.resource_count >= 4096 {
            return Err(());
        }
        let ready = self.receiver.receive_resource(bytes).map_err(|_| ())?;
        self.resource_count += usize::from(new);
        ready.then(|| self.render()).transpose()
    }

    pub(crate) fn snapshot(&mut self, graph: proto::SceneSnapshot) -> Result<Option<Frame>, ()> {
        if self
            .graph
            .as_ref()
            .is_some_and(|g| graph.revision <= g.revision)
        {
            return Ok(None);
        }
        self.present(graph)
    }

    pub(crate) fn commit(&mut self, delta: proto::SceneCommit) -> Result<Option<Frame>, ()> {
        let mut graph = self.graph.clone().unwrap_or_default();
        if self.graph.is_some() && delta.revision <= graph.revision {
            return Ok(None);
        }
        if delta.base_revision.is_some_and(|r| r != graph.revision)
            || delta.operations.len() > MAX_NODES * 2
        {
            return Err(());
        }
        if let Some(id) = delta.definition_id {
            if graph.definition_id.as_ref().is_some_and(|old| old != &id) {
                return Err(());
            }
            graph.definition_id = Some(id);
        }
        graph.revision = delta.revision;
        for op in delta.operations {
            let pos = graph.nodes.iter().position(|n| n.id == op.node_id);
            match op.operation.ok_or(())? {
                Operation::Upsert(node) if node.id == op.node_id => {
                    if let Some(i) = pos {
                        graph.nodes[i] = node;
                    } else if graph.nodes.len() < MAX_NODES {
                        graph.nodes.push(node);
                    } else {
                        return Err(());
                    }
                }
                Operation::Remove(true) => {
                    graph.nodes.remove(pos.ok_or(())?);
                    graph.nodes.retain(|n| n.parent != Some(op.node_id));
                }
                Operation::Move(m) => {
                    graph.nodes.sort_by_key(|n| n.z);
                    let i = graph
                        .nodes
                        .iter()
                        .position(|n| n.id == op.node_id)
                        .ok_or(())?;
                    let mut node = graph.nodes.remove(i);
                    node.parent = m.parent;
                    let mut siblings = graph
                        .nodes
                        .iter()
                        .enumerate()
                        .filter_map(|(i, n)| (n.parent == m.parent).then_some(i));
                    let count = siblings.clone().count();
                    let index = m.index.map_or(count, |i| i as usize);
                    if index > count {
                        return Err(());
                    }
                    let at = siblings.nth(index).unwrap_or(graph.nodes.len());
                    graph.nodes.insert(at, node);
                    let mut z = graph.nodes.iter().map(|n| n.z).collect::<Vec<_>>();
                    z.sort_unstable();
                    for (n, layer) in graph.nodes.iter_mut().zip(z) {
                        n.z = layer;
                    }
                }
                _ => return Err(()),
            }
        }
        self.present(graph)
    }

    fn present(&mut self, mut graph: proto::SceneSnapshot) -> Result<Option<Frame>, ()> {
        if graph.nodes.len() > MAX_NODES {
            return Err(());
        }
        let mut ids = HashSet::new();
        let mut hidden = HashSet::new();
        let mut work = 0;
        for node in &mut graph.nodes {
            if !ids.insert(node.id) {
                return Err(());
            }
            if node.visible == Some(false) {
                hidden.insert(node.id);
            }
            // Retain only fields used by this flat scene profile. Metadata may
            // otherwise accumulate across many individually bounded updates.
            node.name = None;
            node.interaction = None;
            match node.content.as_mut().ok_or(())? {
                Content::Video(_) if node.id == 0 && node.parent.is_none() => (),
                Content::Image(image) if node.id != 0 && node.parent.unwrap_or(0) == 0 => {
                    *image = proto::ResourceRef {
                        id: image.id,
                        ..Default::default()
                    };
                    let t = node.transform.ok_or(())?;
                    if t.width == 0
                        || t.height == 0
                        || node.clip.is_some()
                        || !matches!(t.scale_x_ppm, 0 | 1_000_000)
                        || !matches!(t.scale_y_ppm, 0 | 1_000_000)
                        || t.rotation_millidegrees != 0
                        || t.opacity_ppm.unwrap_or(1_000_000) != 1_000_000
                    {
                        return Err(());
                    }
                    work += (t.width as usize).min(WIDTH) * (t.height as usize).min(HEIGHT);
                    if work > AREA * 16 {
                        return Err(());
                    }
                }
                _ => return Err(()),
            }
        }
        graph.nodes.sort_by_key(|n| n.z);
        let mut commit = scene_convert::scene_commit_from_proto(&graph).map_err(|_| ())?;
        commit
            .images
            .retain(|image| !hidden.contains(&(u64::from(image.node_id) + 1)));
        // The shared receiver reserves zero for its empty baseline; a wire
        // snapshot at revision zero can already contain images.
        self.serial = self.serial.checked_add(1).ok_or(())?;
        commit.revision = self.serial;
        let ready = match self.receiver.receive_commit(commit) {
            CommitStatus::Presented => true,
            CommitStatus::WaitingForResources => false,
            _ => return Err(()),
        };
        self.graph = Some(graph);
        ready.then(|| self.render()).transpose()
    }

    pub(crate) fn video(&mut self, argb: &[u32]) -> Result<Frame, ()> {
        if argb.len() != AREA {
            return Err(());
        }
        self.background = Some(Frame(argb.iter().map(|p| p | 0xff000000).collect()));
        self.render()
    }

    fn render(&self) -> Result<Frame, ()> {
        if self.receiver.presented().images.is_empty() {
            return Ok(self
                .background
                .clone()
                .unwrap_or_else(|| Frame(vec![0xff000000; AREA].into())));
        }
        let mut rgba = vec![[0, 0, 0, 255]; AREA];
        if let Some(video) = &self.background {
            for (dst, src) in rgba.iter_mut().zip(video.pixels()) {
                *dst = src.rotate_left(8).to_be_bytes();
            }
        }
        renderer::composite_over_video(
            &self.receiver,
            WIDTH as u32,
            HEIGHT as u32,
            rgba.as_flattened_mut(),
        )
        .map_err(|_| ())?;
        let mut pixels = vec![0; AREA];
        crate::media::rgba_to_argb(rgba.as_flattened(), &mut pixels).map_err(|_| ())?;
        Ok(Frame(pixels.into()))
    }
}
