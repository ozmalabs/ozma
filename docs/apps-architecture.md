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
