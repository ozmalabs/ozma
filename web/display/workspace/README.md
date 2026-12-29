# Field studio · delivery 3B

Open `workspace/index.html` from a static web origin serving `web/display/`.
The complete offline exercise from that directory is `python -B workspace/check.py <outdir>`
with Playwright Firefox installed. It intercepts requests and writes `professional.png`.

Edit field notes while comparing the atlas. Move later cycles a tool through its
current group. Detach moves it to a separate in-page area below the applications;
Dock returns it. Save, change layers or tool placement, then Restore. To try a
refusal, remove the atlas permission under Demo owner permissions. Desktop and
Return preserve the mounted editor. Reload discards edits; layout restoration is
explicit. Only Next waypoint sends a synthetic Display ActionInvoke, in memory.

`mountWorkspace(root, {session, definition, owners, storage, invoke, leave})` uses
the markup in `index.html`. Supply synchronous getters for the trusted session,
Display definition and storage. Bind one owner per panel name with `read()` for
a view token, pure `approve(token)` for current consent and allowed values, and
infallible presentation-only `show(token)` after approval. `commands` lists
allowed names; `invoke(actionId)` must reauthorise at the owner and return feedback.
`leave()` belongs to the desktop. Call `refresh()` on session and Display changes;
dispose and remount with fresh application DOM on account or incarnation changes.
Use a fresh opaque 32-lowercase-hex scope per private authenticated solo context.
Activities use Display IR `activities['<panel>.label']` identities and modes.

All identities, grants, documents and actions in `demo.js` are fixtures. Storage
keys partition layouts within a trusted browser origin; they provide no secrecy
against other scripts on that origin. Use isolated browser profiles or an
authenticated storage adapter for shared devices. No desktop window management,
real authentication, transport, durable documents or cross-reload undo is supplied.
