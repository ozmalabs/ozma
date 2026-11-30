// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Physical scene provider abstraction for `/ui/hints` and `/ui/scene`.
//!
//! Platform backends (Linux AT-SPI2, Windows UIA, macOS NSAccessibility, or
//! browser CDP `DOMSnapshot`) implement [`SceneProvider`] to supply live
//! [`PhysicalScene`] snapshots to `ozma-node`.

use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use ozma_display_ir::scene::PhysicalScene;

/// Async provider of live [`PhysicalScene`] snapshots.
#[async_trait]
pub trait SceneProvider: Send + Sync {
    /// Captures the current physical scene for `console` (or the primary
    /// display when `None`). Returns `None` when no scene is available.
    async fn capture_scene(&self, console: Option<&str>) -> Option<PhysicalScene>;
}

/// Shared handle stored on [`crate::controller_compat::ConnectionState`].
pub type SharedSceneProvider = Arc<dyn SceneProvider>;

/// Thread-safe in-memory [`SceneProvider`] for pushed snapshots and tests.
#[derive(Debug, Default)]
pub struct StaticSceneProvider {
    scene: RwLock<Option<PhysicalScene>>,
}

impl StaticSceneProvider {
    /// Creates a provider pre-populated with `scene`.
    pub fn new(scene: Option<PhysicalScene>) -> Self {
        Self {
            scene: RwLock::new(scene),
        }
    }

    /// Replaces the stored scene snapshot.
    pub fn set(&self, scene: Option<PhysicalScene>) {
        *self
            .scene
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = scene;
    }
}

#[async_trait]
impl SceneProvider for StaticSceneProvider {
    async fn capture_scene(&self, _console: Option<&str>) -> Option<PhysicalScene> {
        self.scene
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}
