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
