# Remote Display UI IR v2 Upgrade Plan

**Crate:** `ozma-display-ir` (`ozma_display_ir::remote_ui`)  
**Schema Target:** `org.ozma.remote-ui-ir/2`

This document specifies the 6-part upgrade from static, full-snapshot Remote Display IR v1 frames to **Remote Display UI IR v2**: incremental, reactive, bidirectional, capability-negotiated, and accessible remote UI trees.

---

## 1. Incremental IR Diffs / Patches (I-Frames & P-Frames)

### Problem
In v1, every state change re-serializes and transmits the entire UI tree. On constrained links (BLE/Wi-Fi telemetry displays, low-bandwidth remote consoles, e-ink panels), full-tree retransmissions waste bandwidth and cause unnecessary client-side DOM/widget rebuilds.

### Design
Adopt a video-inspired keyframe + delta model:
- **I-Frame (Keyframe):** A complete `RemoteIrNode` tree snapshot carrying a monotonically increasing `frame_seq` (sent on initial connect, resync/reconnect, or when delta size exceeds a threshold).
- **P-Frame (Delta):** A sequence of `IrPatchOp` operations computed via `diff_ir_nodes(base, next)` and applied via `apply_ir_patch(base, ops)`:
  - `IrPatchOp::Replace { id, node }` — replaces the node matching `id` in-place (preserving tree position).
  - `IrPatchOp::Insert { parent_id, node }` — appends a new child `node` under `parent_id`.
  - `IrPatchOp::Remove { id }` — removes the node with `id` (and its subtree) from its parent's children.

### Invariants
- Every `RemoteIrNode` has a stable `id: String` unique within a frame.
- `apply_ir_patch(base, &diff_ir_nodes(base, next))` MUST produce a tree structurally equal to `next` (lossless round-trip).
- Unknown target `id` / `parent_id` or root-removal returns a typed `IrError` so the client can request an I-frame resync.

---

## 2. Declarative Data-Binding Expressions (`${path | formatBytes}`)

### Problem
v1 bindings require the producer to pre-format human-readable strings (e.g. `"1.5 GiB"`) on the host, coupling presentation formatting to backend collectors and triggering full IR diffs whenever a numeric metric ticks.

### Design
Support inline template expressions in node text/props via `eval_binding_expr(template, context)`:
- Syntax: `${<json.dot.path>}` or `${<json.dot.path> | <filter>}`
- Path resolution walks `serde_json::Value` objects by `.`-separated segments (e.g. `${system.memory.used}`). Missing paths resolve to empty string `""` (never panic).
- Built-in pure filters:
  - `formatBytes` — formats non-negative integer/float byte counts into human-readable IEC units (`B`, `KiB`, `MiB`, `GiB`, `TiB`).
  - `upper` — ASCII/Unicode uppercase transform.
  - `lower` — ASCII/Unicode lowercase transform.
- Expressions can be embedded inside surrounding literal text (e.g. `"RAM: ${mem.used | formatBytes} / ${mem.total | formatBytes}"`).

---

## 3. Reactive Push Stream Topics (`stream_topic` on `FabricBinding`)

### Problem
Polling or full-frame pushes for high-frequency telemetry (CPU load, network throughput, audio VU meters) couple frame generation cadence to the fastest-changing metric.

### Design
Attach an optional `stream_topic: Option<String>` and `FabricBinding` metadata to `RemoteIrNode`s:
- `FabricBinding` carries `topic` / `stream_topic`, `field_path`, and optional `throttle_ms`.
- When a node declares `stream_topic`, the host subscribes the remote display session to that topic on the Ozma fabric bus and pushes compact JSON context updates keyed by topic.
- The client evaluates `eval_binding_expr` locally against the latest topic context without waiting for a new IR frame.

---

## 4. Bidirectional Remote Display Input & Optimistic State (`RemoteDisplayIrAction`)

### Problem
Remote displays need to trigger host actions (toggle switch, acknowledge alert, switch page, adjust slider) with low-latency visual feedback and stale-frame protection.

### Design
Define `RemoteDisplayIrAction`:
```rust
pub struct RemoteDisplayIrAction {
    pub frame_seq: u64,
    pub app_id: String,
    pub node_id: String,
    pub action_id: String,
    pub params: serde_json::Value,
}
```
- **Stale-frame guard:** `frame_seq` identifies the IR frame the user interacted with, allowing the host to reject or reconcile actions targeting removed/replaced nodes.
- **Optimistic State:** Nodes may declare optimistic local state transitions while awaiting host confirmation; if the host rejects or emits a corrective P-frame, the client reconciles to the authoritative `frame_seq`.

---

## 5. Capability & Constraint Negotiation (`DisplayCapabilities`)

### Problem
Remote displays vary from 320x240 non-interactive SPI/e-ink panels (`input: ["none"]`) to 4K touch/pointer kiosks. Sending interactive controls or dense layouts to constrained or read-only displays degrades usability.

### Design
Clients advertise `DisplayCapabilities` on session handshake:
- `native_set: String` (e.g. `"web"`, `"egui"`, `"lvgl"`, `"eink"`)
- `width: u32`, `height: u32`, `dpi: u32`
- `input: Vec<String>` (e.g. `["touch"]`, `["pointer", "keyboard"]`, `["none"]`)
- `color_scheme: String` (`"dark"`, `"light"`, `"mono"`)

`negotiate_capabilities(caps, requested_interactive) -> NegotiatedDisplayProfile`:
- **Interactive fallback:** `effective_interactive` is `true` **only** when `requested_interactive` is `true` **and** `caps.input` contains `"touch"` or `"pointer"` (case-insensitive). If `input` is `["none"]` or empty, `effective_interactive` is forced to `false` and interactive affordances are omitted/disabled.
- **Viewport & Layout Hint:** Selects `LayoutDensity::Compact` when `width < 600 || height < 480`, and `LayoutDensity::Standard` otherwise, propagating `color_scheme` and `scale_factor` (`dpi / 96.0`) to the renderer.

---

## 6. First-Class Accessibility & Shortcuts (`a11y_role`, `a11y_label`, `shortcut`)

### Problem
v1 treats accessibility as optional metadata (`Accessibility`), making screen-reader support, focus traversal, and keyboard shortcuts inconsistent across remote display adapters.

### Design
Promote `A11yHint` as a first-class field on `RemoteIrNode` (mirroring `a11y_role`, `a11y_label`, and `shortcut`):
```rust
pub struct A11yHint {
    pub role: String,             // serialized / mapped to a11y_role
    pub label: String,            // serialized / mapped to a11y_label
    pub shortcut: Option<String>, // e.g. "Ctrl+Shift+M"
}
```
- Renderers map `role` and `label` to native accessibility trees (ARIA on Web, AccessKit on egui/native, TalkBack/VoiceOver on mobile).
- `shortcut` registers global/scoped keybindings on pointer+keyboard clients and is hidden on non-interactive (`effective_interactive == false`) displays.

## 7. Application and Window Presentation Graph

Remote app frames also carry an `org.ozma.application-graph/1` graph. Each
application is a graph node with stable child window nodes. A window may name
its widget `node_ids`, current logical `display_id`, and desktop-global bounds;
the ID refers to an Ozma display or destination node rather than an OS-specific
monitor number. Bounds use one virtual desktop coordinate space and can extend
across display edges. When a display layout is supplied on a placement update,
the frame lists a clipped `visible_regions` rectangle for every display the
window intersects. Apps that do
not declare `widgets_ir.windows` expose one stable `main` window for
compatibility.

The controller endpoint
`POST /api/v1/apps/{app_id}/remote-display-ir/windows/placement` accepts a
window ID, current frame sequence, and either a logical `display_id` or global
`x`, `y`, `width`, and `height`. A drag may provide the destination's
`display_layout` as `{ "display_id": "left", "bounds": { "x": 0, "y": 0,
"width": 1920, "height": 1080 } }` entries. It returns a fresh frame with
clipped per-display regions and a newer sequence. A remote app request returns
its complete window list in the graph, not only its primary window.

The application node sets `task_switcher: true`; each window sets
`window_behavior: "native_top_level"`. Platform shells should create ordinary
top-level native windows for these nodes and register them with the OS task
switcher (Alt-Tab on desktop). The one logical window remains in the graph
while each display presents only its visible clipped region. The widget tree
remains independent, so moving a window does not rebuild its controls.
