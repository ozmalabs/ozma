# Authoring widgets and themes

This guide is for authors of Ozma display widgets, theme packs, and design
metadata. It describes the intended authoring model; check the milestone table
in the [execution plan](../display-platform-execution-plan.md) before relying on
a renderer feature in production. Renderer adapters are still being completed,
so a contract can exist before every target consumes it.

## Widget IR

`WidgetIR` is the lossless interchange model for a widget. A widget has:

- an identity and version (`id`, `version`, `schema`);
- source provenance, including the original format and raw document;
- a tree of nodes with geometry, style, data bindings, and children;
- asset references (images, fonts, scripts) that are content-addressed;
- design-language metadata (`vibe`, `shape`, `coherence`);
- translation metadata used to build export reports.

Author original IR when you can. The contracts and validators are implemented
in `ozma-display-ir` (Rust), `controller/display_ir.py` (Python), and the JSON
Schemas in `schemas/display/`. Existing packs and `DisplayDefinition` wire
payloads remain compatible; full IR is stored with the pack rather than
inflated into the wire definition.

Practical rules:

1. Use explicit units and a clear origin. Do not rely on a particular renderer's
   default coordinate system.
2. Keep bindings declarative. A binding names a data source and a projection;
   it must not embed a script or a renderer-specific expression.
3. Preserve unknown fields on read. If your tool does not understand an
   extension, round-trip it untouched.
4. Reference assets by pack-relative path and SHA-256. Absolute paths and
   network URLs are not portable.
5. Keep the wire projection small. The wire definition is limited to 1 MiB;
   full source, previews, and large assets belong in the pack.

### Media control actions in Ozma Apps

Remote Ozma App widgets can opt in to the controller's existing media action
path with a node-level `control_action` descriptor. The controller accepts only
`media.play`, `media.pause`, `media.toggle_play_pause`, `media.next`,
`media.previous`, and `media.seek`; the descriptor supplies the target and an
optional default session selector. For example:

```json
{
  "id": "seek",
  "role": "slider",
  "label": "Playback position",
  "value": 0.25,
  "control_action": {
    "action": "media.seek",
    "target": "@active",
    "session": "app:com.example.player"
  }
}
```

The remote display UI renders `media.seek` as a normalized slider and sends its
current value separately from the session selector. Seek values must be numeric
and within `0..1`; static `params` and the node's displayed `value` are not used
as the seek request. Transport buttons use their declared session selector and
dispatch through `ControlManager`. A caller may supply an invocation `session`
selector, but cannot replace the declared action or target. Selectors may be
`app:<application_id>` or a current backend session ID; the latter is transient.
Widgets without `control_action` retain their existing remote action behavior.

The same descriptor supports `audio.endpoint.volume`, `audio.endpoint.mute`,
`audio.endpoint.toggle_mute`, and the corresponding `audio.stream.*` actions.
These require a registered node ID in `target` and an explicit current
`endpoint_id` or `stream_id` in `selector`. Volume sliders send a separate
normalized invocation value in `0..1`; mute can declare a boolean `muted`
value, while `toggle_mute` reads the current state before toggling. The widget
invocation cannot replace the configured target or object selector. Stale IDs
and unsupported per-object capabilities return errors to the widget caller.
These controls set endpoint or session volume/mute; they do not apply saved
routes or change the Windows default device.

Saved route controls are also available as `audio.route.gain`,
`audio.route.mute`, `audio.route.toggle_mute`, `audio.route.enable`, and
`audio.route.disable`. Their `selector` is the
stable saved route ID, while `target` is the registered node ID (or `@active`
for control-surface bindings). Gain sliders use normalized `0..1`, mapped
linearly to `-60 dB..+12 dB` and persisted as millidecibels. Explicit mute
requires a boolean; toggle reads the current saved route document before
writing its inverse. Enable/disable persists the route's enabled flag. These
actions persist saved intent only; `applies_routes: false` remains explicit,
and enable never starts an experimental relay. Enabling also clears that
route's experimental auto-reconcile opt-in if it was set; the result reports
`auto_reconcile_cleared` so the user can see the change. Existing active
relays may be updated by gain/mute changes, as reported by the node.
Stale/ambiguous routes and unsupported storage are returned as errors.

Mix-bus master controls use `audio.mix_bus.master_gain` and
`audio.mix_bus.mute`, with a stable bus ID in `selector`. Master gain uses the
same normalized `0..1` mapping to `-60 dB..+12 dB`; mute requires a boolean.
The controller persists these fields through the node's partial-control API.
The result says `saved_only: true` and `applies_routes: false` because Windows
and PipeWire do not yet realize the saved mix graph.

```json
{
  "id": "music-route-gain",
  "role": "slider",
  "label": "Music to headphones",
  "control_action": {
    "action": "audio.route.gain",
    "target": "windows-node-id",
    "selector": "music-to-headphones"
  }
}
```

Route and bus controls can use the same explicit `control_action` descriptor;
button widgets such as these send no invocation value:

```json
[
  {
    "id": "enable-music-route",
    "role": "button",
    "label": "Enable saved route",
    "control_action": {
      "action": "audio.route.enable",
      "target": "windows-node-id",
      "selector": "music-to-headphones"
    }
  },
  {
    "id": "mute-monitor-bus",
    "role": "button",
    "label": "Mute monitor bus",
    "control_action": {
      "action": "audio.mix_bus.mute",
      "target": "windows-node-id",
      "selector": "monitor-bus",
      "muted": true
    }
  }
]
```

```json
{
  "id": "output-volume",
  "role": "slider",
  "label": "Headphones volume",
  "value": 0.8,
  "control_action": {
    "action": "audio.endpoint.volume",
    "target": "windows-node-id",
    "selector": "<current endpoint_id>"
  }
}
```

## Free community packs in the alpha editor

Ozma can browse an explicitly configured local clone of the public
[`ozmalabs/ozma-widgets`](https://github.com/ozmalabs/ozma-widgets) repository
from the display editor. Configure
`OZMA_DISPLAY_COMMUNITY_WIDGETS_REPOSITORY` to the checkout root; update that
checkout with Git outside Ozma. Pack installation remains local, validates the
declared license, paths, hashes, and sizes, and stores files in the controller's
asset repository. It does not contact Connect or submit contributions.

The alpha editor can add validated semantic Widget IR documents whose kinds
map to existing built-in ScreenLayout widgets (`number`, `text`, `gauge`, `bar`,
`sparkline`, `status`, or `icon`). IR layout coordinates and dimensions are
normalized fractions; Ozma scales them to the current editor canvas dimensions
and converts them into ordinary ScreenLayout data. The added widget remains
editable and uses the existing screen renderer. `custom` kinds and executable
pack assets are not run by this path. Unsupported packs may install for local
storage, but the editor reports that they cannot yet be composed by the alpha
semantic renderer. Runtime appearance is limited to the existing built-in
widget fields. A small style-token subset maps literal `accent`/`color.accent`,
`bar.fill`, and `gauge.fill` colors to the widget accent, and `warn`/`color.warn`/
`gauge.warn` and `crit`/`color.crit`/`gauge.crit` to the existing threshold
colors. Values must be a safe literal hex, RGB/HSL color, or a small named-color
allowlist; typed color values using `$type: "color"` and `$value` are accepted
too. Theme references such as `{color.accent}`, theme-level styles, surface or
text colors, typography tokens, classes, and arbitrary token names are not
resolved yet. They remain in the installed Widget IR and render with the
built-in defaults. Renderer-specific code and executable assets are never
interpreted by this path.

## Theme tokens

Themes express a design language through tokens rather than per-widget colours.
The built-in `core-dark` theme is the reference implementation. A theme should
define:

- **Palette**: surface, elevated surface, text, muted text, accent, positive,
  warning, critical, and focus colours. Provide contrast-safe defaults.
- **Typography**: role-based families and sizes (display, heading, body,
  label, numeric, monospace) plus weight and letter spacing.
- **Spacing and radius**: a small, named scale; avoid arbitrary per-widget
  values.
- **Motion**: duration and easing tokens, with a reduced-motion variant.
- **Density**: compact and comfortable if the target supports both.
- **Shape**: corner radii, stroke weights, and gauge/arc vocabulary.

Use the [interaction design review](../interaction-design.md) to describe
visual character, the relationship between input and feedback, interruption,
and the still experience before choosing motion tokens.
The [appearance presets](../interaction-design.md#authored-appearance-across-display-surfaces)
support material, density, typography, shape and palette independently of motion.
Use [composition keywords](../interaction-design.md#composition-follows-the-activity)
to request a focused preview or a grid with larger targets.
The [authored motion presets](../interaction-design.md#authored-motion-across-display-surfaces)
map existing `vibe.motion` keywords to bounded Display timing hints. Set
`accessibility.reduced_motion` to true to veto decorative motion for a scene.

Widgets should consume tokens and expose only intentional overrides. A pack
that hard-codes a complete visual style is harder to make coherent and harder
to translate to constrained targets.

## Charts and history

The browser adapter renders multi-series charts with the dependency-free
`web/display/widgets/chart.js` module. A `chart` node uses the chart renderer
when it declares series data in one of these forms:

- `metrics`: an array of field keys/ids, with optional `series` entries that
  add labels and colours;
- `series`: an array of metric keys/ids or objects with `metric` (or `field`)
  plus optional `label`, `color`, `unit`, `style`, and `area`;
- `history.series`: the same series descriptors nested under history;
- a history window such as `history: {"window": 90}` or
  `history: {"points": 120}`.

Simple single-series `sparkline` and `history` widgets keep the sparkline
renderer. If `chart.js` is unavailable, a chart falls back to the sparkline or
a readable card. History rings are bounded; the client records every bound
field and updates the existing SVG in place when a field changes.

```json
{
  "type": "chart",
  "label": "Network",
  "metrics": ["@active.RX", "@active.TX"],
  "series": [
    { "label": "RX", "color": "#42d392", "style": "area" },
    { "label": "TX", "color": "#5b6fff", "style": "line" }
  ],
  "min": 0,
  "max": 1000,
  "unit": "Mb/s",
  "warn": 800,
  "crit": 950,
  "baseline": "zero",
  "showLegend": true,
  "showGrid": true,
  "ticks": 5,
  "xTicks": 5,
  "history": { "points": 120 }
}
```

Chart options:

| Option | Meaning |
|---|---|
| `width`, `height` | ViewBox size in user units. Values are clamped to a safe bound. |
| `min`, `max`, `auto` | Explicit or automatic y-range; out-of-range samples clamp visually. |
| `warn`, `crit`, `thresholds`, `bands` | Warning/critical lines and optional severity bands. Bands may be `{from,to,severity,color,opacity}` objects. |
| `style` | `line`, `step`, `area`, or `area-step`; per-series `style` overrides it. |
| `area`, `fill`, `areaOpacity` | Area fill for the whole chart or a series. |
| `baseline` | `zero`, `min`, `max`, or a numeric baseline. |
| `timeWindow` / `windowMs` | Rolling x-axis window in milliseconds when samples carry timestamps. |
| `history.points` / `history.window` | Bounded sample capacity for the per-series ring. |
| `ticks` / `xTicks` | Bounded y/x tick counts. |
| `showAxes`, `showGrid`, `showLegend`, `showLast`, `showValue` | Axis, grid, legend, marker, and value-label toggles. |
| `tooltip` | Set `false` to disable the pointer tooltip. |
| `colors` / `palette` | Explicit colours or a series palette; invalid colours fall back safely. |

Charts follow the same accessibility contract as the gauge family: `role="img"`
with a title and description, text equivalents for series values and
thresholds, validated colours, and a reduced-motion variant. Hover tooltips are
optional and never required to read the chart.

## Vibe, shape, and coherence

Design language is captured, not inferred away.

- **Source tags** come from the imported document or pack author.
- **User tags** come from an explicit user choice and always win.
- **Derived tags** are produced by extraction and carry `provenance` and
  `confidence`.

The versioned taxonomy is `org.ozma.vibe/1`. Unknown keywords are retained even
when the current taxonomy does not recognise them. Shape signatures summarise
geometry and visual vocabulary (for example arc, bar, card, or needle). The
coherence report is advisory: it can point out conflicts or outliers, but it
must not rewrite source or user intent.

Authoring guidance:

- Describe the intended mood in plain language and add stable keywords.
- Do not fabricate confidence. If a tag is a guess, mark it derived and give a
  realistic confidence.
- When intentionally mixing styles, record that decision as a user override
  instead of deleting the conflicting source tags.
- Keep previews representative; a preview that hides the dominant shape makes
  repository filtering and coherence checks unreliable.

## Accessibility

Accessibility is part of the contract, not a post-processing step.

- Meet contrast targets for text and meaningful graphics; do not rely on colour
  alone to convey state.
- Provide text equivalents for gauges, sparklines, and status tiles. A value,
  unit, and state should be readable without seeing the graphic.
- Respect reduced-motion settings. Needle sweeps, glows, and transitions must
  have a static or shortened variant.
- Use target sizes appropriate to touch panels, and keep focus indicators
  visible.
- Support text scaling without clipping labels or overlapping bindings.
- Avoid flashing content and unbounded animation.
- Mark decorative assets as decorative so assistive technology can skip them.

The browser adapter already applies accessibility and reduced-motion behaviour
to the implemented gauge/bar family. Other targets are expected to follow the
same semantics as they are completed.

## Size budgets

Budgets keep installs, sync, and constrained renderers predictable.

| Item | Budget | Notes |
|---|---|---|
| Wire definition | 1 MiB | Full IR/source stays in the pack |
| Signed index | 2 MiB gzip | Target for 10k packs |
| Pack install/update | 10 MiB in 5 s | Controller-class hardware |
| Browser first render | 250 ms | After the definition is available |
| Controller PNG frame | 100 ms | 1280×720 reference theme |
| Font subset | 2 s | 300-glyph Latin/CJK target |
| LVGL font generation | 5 s | Per theme |
| Default pack payload | 64 MiB | `OZMA_DISPLAY_MAX_PACK_BYTES` |
| Default import payload | 32 MiB | `OZMA_DISPLAY_MAX_IMPORT_BYTES` |

The repository also enforces depth, file-count, per-file, and total-size limits
when reading directories and archives. A pack that exceeds a limit fails
closed rather than partially installing.

## Authoring checklist

- [ ] IR validates against the current JSON Schema and Python/Rust validators.
- [ ] Assets are relative, hashed, and declared in the manifest.
- [ ] Executable assets declare an iframe/WASM sandbox.
- [ ] Theme tokens cover palette, typography, spacing, motion, and focus.
- [ ] Review the resting composition, repeated interaction, reversal, reduced-motion equivalent and intended emotional response.
- [ ] Vibe/shape metadata is separated into source, user, and derived tags.
- [ ] Accessibility text, contrast, reduced motion, and scaling are checked.
- [ ] The pack stays within size budgets.
- [ ] `python scripts/check_display_licenses.py --root . --mode local` passes.
- [ ] The licence is on the published allowlist if the pack will be submitted.

See the [research document](../display-widget-library-research.md) for the
rationale behind the IR, vibe/shape, and theme choices.
