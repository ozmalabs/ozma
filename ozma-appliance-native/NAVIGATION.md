# Local pages

The controller can send several layouts in one display definition. Set
`layout.pages` to an object mapping nonempty page names to layout objects,
and `layout.start_page` to one of those names. Without a valid start page,
the renderer uses the ordinary top-level layout. A controller can keep
`children` there as a fallback for older clients.

See [examples/pages.json](examples/pages.json) for a complete definition and
sample data. Its Studio page opens Audio locally. Selecting the source on
Audio invokes the controller's `select` action. `--preview examples/pages.json`
renders the initial page only.

On a page, use a leaf widget with one of these bindings:

```json
{"type":"text", "label":"Audio settings", "navigate":"audio"}
```

```json
{"type":"text", "label":"Back", "navigate":{"back":true}}
```

Targets are exact keys in the cached page map. No page request or action
is sent when navigating. Links obey `disabled`, `enabled` and `enabled_when`.
Missing targets, links to the current page, mixed `navigate` and `action` or
`action_id` bindings, and Back widgets with empty history are inert.

Arrow keys cycle through enabled links and controller actions. OK activates
the focused card. Back restores the previous page and its focus if still
enabled. The client keeps the 16 most recent visits, dropping the oldest
first. The Back key exits when history is empty; Quit always exits.

All pages share the definition's fields, action IDs and generation. Value
updates refresh the active page and preserve history. Revisiting a page
rebuilds it from the latest values; chart samples and meter peaks are local
to a visit. A new generation, changed definition or leaving display mode
clears history. The next definition starts at its declared start page.
