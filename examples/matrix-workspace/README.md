# Ozma workspace in a Matrix room

Alice offers Bob a window and camera for 30 minutes. Both previews are CSS
illustrations. Anyone who loads the page sees their own copy of the same
fixture. Alice and Bob are labels; the page never identifies the viewer.

## Run offline

From the Ozma repository root with Node.js 20+, no dependencies or build:

```sh
node --test examples/matrix-workspace/workspace.test.mjs
node examples/matrix-workspace/serve.mjs
```

Open <http://127.0.0.1:8765/examples/matrix-workspace/> (keep the trailing
slash). The server binds only to IPv4 loopback and serves the page, styles,
and required JS modules. Stop with Ctrl+C. No controller or homeserver is
needed for this check.

1. Check that both view-only cards appear and the countdown decreases.
2. **Replace with window only** supersedes the original offer. The camera
   disappears and the original deadline stays in effect.
3. **Withdraw** removes all cards. Replacement is disabled.
4. **Restart demo**, then **Expire now** to see the other terminal state.
   Waiting 30 minutes has the same effect. The page checks the local wall
   clock on each tick and when returning from a hidden tab. Reloading or
   restarting always creates a fresh local example.

## Embed in a local Matrix lab

Use a disposable room and a local client that supports generic iframe widgets
without requiring a widget API handshake. Run the server on the **client**
machine. In the room's widget settings, choose a custom web widget, name it
`Ozma workspace demo`, and use the exact loopback URL above. In clients with
Element's `/addwidget` command, the equivalent input is:

```text
/addwidget http://127.0.0.1:8765/examples/matrix-workspace/
```

Adding/removing a widget changes room state and requires appropriate room
permissions. Only do this in the isolated lab. Open the widget panel and
repeat the checks above. Remove the widget in room settings after testing.
Each participant needs their own local server; widget actions never sync.
Some clients block HTTP, loopback or custom frames. Use a trusted local HTTPS
reverse proxy preserving both `/examples/matrix-workspace/` and `/web/display/`
paths if required, or use the standalone page. Keep client protections enabled.

## Boundary

[`workspace.mjs`](workspace.mjs) calls Ozma's real
[`project()`](../../web/display/mesh-hci.js) with a shared audience, fixed
adaptation and an explicit activity allowlist. Only projected row items become
cards. An empty projection clears the view. The timer and offer states belong
to this example. They provide no authorization or enforcement.

There is no Matrix SDK, room authentication, message handling, live sending,
Ozma grant, control channel, private topology, media capture or storage.
The page ignores URL parameters and blocks outbound connections via CSP.
Tests exercise the projection and lifecycle locally; client-specific embedding
is a manual lab check.
## Offline room exercise

Run `node examples/matrix-workspace/room.mjs` from the repository root for the
[combined incident and widget exercise](../../docs/matrix-lessons/README.md#room-exercise).
The browser demo treats the camera as optional. The command also checks that
replacement withdraws the complete preview when both tiles are required.
