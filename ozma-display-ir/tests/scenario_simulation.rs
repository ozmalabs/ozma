// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! End-to-end-ish simulations composed from the existing scene and application
//! graph primitives. These deliberately contain no device or RGB renderer.

use ozma_display_ir::application_graph::{
    ApplicationGraph, ApplicationGraphNode, ApplicationGraphNodeKind, APPLICATION_GRAPH_SCHEMA,
};
use ozma_display_ir::scene::Rect;
use ozma_protocol::scene::{
    CommitStatus, ImagePlacement, SceneCommit, SceneReceiver, SceneSnapshot, VideoSurface,
};

fn graph_window(id: &str, display: &str, bounds: Rect) -> ApplicationGraphNode {
    ApplicationGraphNode {
        id: id.into(),
        kind: ApplicationGraphNodeKind::Window,
        parent_id: Some("app".into()),
        name: id.into(),
        title: None,
        display_id: Some(display.into()),
        bounds: Some(bounds),
        visible_regions: Vec::new(),
        coordinate_space: None,
        window_behavior: None,
        task_switcher: true,
        application_id: None,
        window_id: Some(id.into()),
        widget_node_ids: Vec::new(),
        category: None,
        interactive: true,
    }
}

#[test]
fn independent_scene_revisions_resume_overlay_after_empty_commit() {
    // Video remains a stable full-display surface while image overlays are
    // replaced by complete revisions and may wait for resources.
    let mut receiver = SceneReceiver::new(
        SceneSnapshot {
            revision: 0,
            full_display: VideoSurface { id: 1, channel: 3 },
        },
        128,
    );
    let payload = [b"\x89PNG\r\n\x1a\n".as_slice(), b"timer"].concat();
    let placement = ImagePlacement {
        node_id: 7,
        resource_id: 42,
        x: 12,
        y: 18,
        width: 20,
        height: 8,
    };
    assert_eq!(
        receiver.receive_commit(SceneCommit {
            revision: 1,
            images: vec![placement.clone()]
        }),
        CommitStatus::WaitingForResources
    );
    let mut resource = 42_u64.to_be_bytes().to_vec();
    resource.extend(payload);
    assert!(receiver.receive_resource(&resource).unwrap());
    assert_eq!(receiver.presented().revision, 1);

    // Timer expiry clears the overlay; resuming publishes it again on the same
    // video surface with a fresh revision.
    assert_eq!(
        receiver.receive_commit(SceneCommit {
            revision: 2,
            images: vec![]
        }),
        CommitStatus::Presented
    );
    assert_eq!(receiver.presented().images.len(), 0);
    assert_eq!(
        receiver.receive_commit(SceneCommit {
            revision: 3,
            images: vec![placement]
        }),
        CommitStatus::Presented
    );
    assert_eq!(receiver.presented().images.len(), 1);
    assert_eq!(receiver.video_surface().channel, 3);
}

#[test]
fn one_application_can_bind_windows_to_independent_presentations() {
    let mut graph = ApplicationGraph {
        schema: APPLICATION_GRAPH_SCHEMA.into(),
        revision: 1,
        nodes: vec![
            ApplicationGraphNode {
                id: "app".into(),
                kind: ApplicationGraphNodeKind::Application,
                parent_id: None,
                name: "simulation".into(),
                title: None,
                display_id: None,
                bounds: None,
                visible_regions: vec![],
                coordinate_space: None,
                window_behavior: None,
                task_switcher: false,
                application_id: None,
                window_id: None,
                widget_node_ids: vec![],
                category: None,
                interactive: false,
            },
            graph_window(
                "game",
                "presentation-a",
                Rect {
                    x: 0,
                    y: 0,
                    width: 320,
                    height: 240,
                },
            ),
            graph_window(
                "status",
                "presentation-b",
                Rect {
                    x: 0,
                    y: 0,
                    width: 160,
                    height: 80,
                },
            ),
        ],
    };
    graph.validate().unwrap();
    assert_eq!(graph.nodes[1].display_id.as_deref(), Some("presentation-a"));
    assert_eq!(graph.nodes[2].display_id.as_deref(), Some("presentation-b"));
    graph.move_window("game", "presentation-b").unwrap();
    assert_eq!(graph.nodes[1].display_id.as_deref(), Some("presentation-b"));
}
