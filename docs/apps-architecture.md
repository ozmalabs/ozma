# Ozma Apps: Interfaces as Composable Widgets + Fabric Connections

In Ozma, an **App** is an interface composition rather than a siloed binary:

1. **Widgets (`widgets_ir`)** — A platform-neutral Display IR tree (`org.ozma.physical-scene/1`) rendered identically across `web`, `android`, `desktop`, `display-stick`, `framebuffer`, and `embed` delivery targets.
2. **Fabric Connections (`fabric_bindings`)** — Declarative read/action bindings into Ozma's fabric capabilities (`storage.index.*`, `audio.*`, `mesh_sync.*`, `doorbell.*`, `telemetry.*`, or custom component endpoints).
3. **Categories (`category`)**:
   - `interactive` — tools and utilities (e.g. `disk-analyzer` analogous to WizTree, `audio-mixer` analogous to VoiceMeeter, `mesh-sync` analogous to Syncthing).
   - `dashboard` — **non-interactive** wallboards/signage (`interactive = false`, e.g. `system-dashboard`). A read-only dashboard is still a first-class App, just in the `dashboard` category.
   - `console` — live operator/KVM/doorbell interfaces (e.g. `video-doorbell`).
   - `automation` / `custom` — user-defined workflows and interfaces.
4. **Delivery-Agnostic & Connect-Linked**:
   - Any app can be rendered for any supported delivery method via `GET /api/v1/apps/{app_id}/render?delivery=<target>`.
   - Users can author custom apps (`POST /api/v1/apps`), publish them to **Ozma Connect** (`POST /api/v1/apps/{app_id}/publish`), and install community/Connect apps (`POST /api/v1/apps/connect/install`).

5. **Native OS System Widgets (`controller/system_widgets.py`)**:
   - Any Ozma App compiles directly from Display IR + fabric bindings into native desktop widget surfaces:
     - `windows-widget` → Windows 11 Widgets Board (**Adaptive Cards v1.5** JSON)
     - `macos-widget` → macOS **WidgetKit** timeline & `AppIntent` descriptor
     - `kde-plasmoid` → **KDE Plasma 6 Plasmoid** (`metadata.json` + `contents/ui/main.qml`)
     - `gnome-widget` → **GNOME Shell Extension** (`metadata.json` + `extension.js` GJS)
   - Exposed via `GET /api/v1/apps/system-widgets/hosts`, `GET /api/v1/apps/{app_id}/render?delivery=<target>`, and `POST /api/v1/apps/{app_id}/export-widget`.

6. **Full Applications with Native UI Sets, Standard & Multi-Set Hinting, and Remote Display IR (`controller/native_ui_sets.py`)**:
   - Full apps (not just small widgets) compile to each platform's native application toolkit: `web-html`, `compose`, `winui-adaptive`, `swiftui-widgetkit`, `kde-kirigami`, `gnome-libadwaita`, and `remote-display-ir`.
   - `STANDARD_SET_HINTS` provides canonical layout/navigation defaults per set, while optional `set_hints` on an `OzmaAppDefinition` lets an app override hints across multiple native sets simultaneously.
   - `GET /api/v1/apps/{app_id}/remote-display-ir` emits a transmissible frame with an `org.ozma.application-graph/1` graph. The graph has one application node and stable window child nodes; each window may target a logical Ozma display ID.
   - `POST /api/v1/apps/{app_id}/remote-display-ir/windows/placement` moves/resizes a window in desktop-global coordinates. Frames include clipped regions for every intersected display, so one window can straddle displays. App requests return all window nodes. The application is marked for normal task switching, and each remote window is a native top-level window on the client. Apps without explicit `widgets_ir.windows` receive one stable `main` window.
    - The controller web client opens each remote window as a separate popup window, keeps its OS position/size synchronized with the placement endpoint, and renders window widgets/actions. The Android client opens each window as a document activity with its own task/Recents entry and lets the user choose its target display.

### Experimental app instance and presentation identity (C3)

The controller's Remote Display IR API accepts the [C1 app and display
references](core-plan-contract-c1.md#identity-and-json). A trusted host adapter
calls `OzmaAppRegistry.publish_runtime_snapshot(instance, nodes)` with its
stable `AppInstanceRef` and current widget nodes. The definition still declares
logical windows, including the implicit `main`. The host owns the runtime; the
registry caches its presentation snapshot and uses `retire_runtime(instance)`
when the host reports that it has stopped. The host must assign a new instance
ID to a new runtime under that definition and host.

External hosts can opt in to publication with `OZMA_APP_HOST_PUBLISHERS`, a
controller-side JSON list of `{host: {scope, resource_id}, app_id, token}` entries.
Each dedicated bearer maps to exactly one host and definition; a dashboard
credential cannot substitute for it. `POST /api/v1/app-host/instances`
registers a runtime and returns its allocated `AppInstanceRef`. `PUT` and
`DELETE /api/v1/app-host/instances/{instance_id}` update and retire it under
that same owner. POST and PUT accept `{revision, nodes: [{id, label, value}]}`;
updates must advance the revision. Published nodes are read-only text widgets
and carry no fabric actions. After a controller restart, a host must register
again. After an unclean publisher exit, the configured owner can retire the
stale reference, which otherwise lasts until controller restart.
See the [browser-scene publisher](../ozma-protocol/examples/browser-scene/README.md#app-host-publication)
for a runnable adapter.

- `GET /api/v1/apps/{app_id}/remote-display-ir` accepts `host_scope`,
  `host_resource_id`, and `instance_id` together. The graph includes an
  `instance` on the application node and a `window` reference on each window
  node. Their graph IDs stay stable across presentation bindings. With an
  additional `binding_id`, the selected window includes `presentation_binding`
  and that binding's display and placement. Runtime frames use server-issued
  frame sequences. Deltas are available against the most recent frame of that
  binding; omit `base_seq` for a fresh keyframe on reconnect.
- `PUT .../remote-display-ir/bindings` accepts a C1 `PresentationBinding` for a
  known instance and declared window. Repeating the same binding preserves its
  placement. Another receiver or display uses a new binding ID within the
  instance. Bindings can coexist; `DELETE .../remote-display-ir/bindings` with
  the three runtime selectors and `binding_id` retires that binding. A retired
  binding ID cannot be reused within that instance. Disconnecting the HTTP
  client does not retire the instance or its bindings.
- `POST .../remote-display-ir/windows/placement` with the runtime selectors and
  `binding_id` writes desktop-global geometry and layout for that binding.
  Coordinates are receiver-local; a new binding begins with definition geometry.
  The binding identifies a presentation and confers no input authority. The
  runtime-selected action route reports host dispatch unavailable.

Requests without selectors continue using the definition-scoped legacy path.
The registry retains the saved `window_targets` and `window_placements` under
the original app and window IDs for those callers. There is no file migration
or import of the old desktop placement into live bindings. Runtime snapshots
and bindings are in memory; after a controller restart the host must republish
and the presentation caller must recreate its bindings. The normal legacy web
and Android clients continue to use the unselected API.

## W2 installation and W3 terminal continuity

Install the same Dashboard from an approved package on each named host. Verify
that widget actions, personal settings and graph access use independent grants.
Reopen after an interrupted upgrade, compare settings receipts and quota
accounting, and check that uninstall applies the declared retention policy.

For a terminal-backed app, detach the presentation while its session continues.
Reattach read-only, request separate resize, input and clipboard rights and
revoke them independently. Bound scrollback and measure bytes sent on resume.
Change the repository revision after context selection. Reject stale proposals
and require review before execution.
