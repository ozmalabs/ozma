# Beauty and engagement in Ozma Intent UI

Design for the pleasure of using an instrument that responds well. A person
should enjoy looking at a resting surface, feel in control while using it and
recognise where they left off. A beautiful moment can be worth making simply
because someone will enjoy it. Let them finish, leave or choose silence.

For each experience, name the **feeling** alongside the task. For a shared
evening display that might be “warm and unhurried”; for an editing console,
“precise and responsive”. Design a still composition, a typical interaction,
and a moment of character. Decide what should remain still throughout.

## What the research supports

| Evidence | Design consequence | Boundary |
|---|---|---|
| [Google, Material 3 Expressive research](https://design.google/library/expressive-material-design-google-research) reports 46 studies with over 18,000 participants. Emphasis helped people find key controls. An unconventional playlist tested poorly despite looking exciting. | Give the primary action distinctive scale, placement, shape or colour. Keep the recognisable structure and labels. Compare expressive and calm versions. | Several properties changed together. The reported best-case fixation gain is neither a motion effect in isolation nor an Ozma target. |
| [Heer and Robertson, InfoVis](https://www.microsoft.com/en-us/research/publication/animated-transitions-in-statistical-data-graphics/) found perceptual benefits for some chart transitions in two experiments. | Preserve identity when information changes position or representation. Test whether people can follow the item that matters. | Results concern specific graphics and tasks. They do not establish that continuously moving dashboards help. |
| [Apple, Designing Fluid Interfaces](https://developer.apple.com/videos/play/wwdc2018/803/) and [Animate with springs](https://developer.apple.com/videos/play/wwdc2023/10158/) demonstrate continuous feedback, interruption and velocity transfer. | Track the hand directly. On release, carry velocity into a restrained settle. Retarget from the current pose when direction changes. | Platform practice. Keyboard, remote and switch input need discrete, immediate feedback; invented momentum can cause errors. |
| [Apple, Meet Liquid Glass](https://developer.apple.com/videos/play/wwdc2025/219/) designs shape, light, depth and movement together. [IBM Carbon](https://carbondesignsystem.com/elements/motion/overview/) separates everyday and expressive moments. | Give a material consistent behaviour across rest, contact and release. Coordinate the whole scene. Reserve stronger accents for moments people value. | Design precedents. Translucency needs contrast checks over moving imagery and an opaque alternative. |
| [Rive data binding](https://rive.app/docs/editor/data-binding/overview) separates state from scene hierarchy. | One observed state can drive a label, position and illumination together. Recompose on a different endpoint without changing the underlying intent. | Architecture example. Ozma actions still pass through authorised invocation. No new runtime dependency. |
| [WCAG 2.2 SC 2.3.3](https://www.w3.org/WAI/WCAG22/Understanding/animation-from-interactions.html) addresses disabling nonessential motion; [SC 2.2.2](https://www.w3.org/WAI/WCAG22/Understanding/pause-stop-hide.html) addresses automatic movement and updates. | Give still presentations equal care. Honour runtime preference changes, remove decorative movement, and provide applicable controls for automatic updates. | The former is AAA, the latter A. Apply their principles across endpoints; this is not a conformance claim. |

## Choreograph the interaction

Begin with the relationship between input, state and response. Choose a curve
or effect only after that relationship is clear.

| Moment | What should feel distinctive | Interruption and still equivalent |
|---|---|---|
| Arrival | On deliberate entry, a workspace can assemble around the last active document. Let its title and silhouette lead; supporting tools settle around it. | Controls work on the first usable frame. Skip ceremony on reconnect, redraw or rapid return. Still: compose around the same anchor immediately. |
| Exploration | A focused object gains definition through an edge, a change in weight or local light. Related detail follows it. | Change logical focus immediately. Coalesce detail during fast navigation. Still: persistent outline and label. |
| Manipulation | A scrubber follows the hand. An encoder advances one clearly legible step per detent. A pressure-sensitive surface can vary its response with contact. | Separate local preview from acknowledged state. Respect cancellation, bounds and explicit commit. Still: direct position and numeric updates. |
| Reveal and return | An affordance opens into its own detail view; the original item remains a spatial reference. | Reverse from the current pose. Restore focus by identity. Still: change view with a stable title and Back target. |
| Waiting | A press responds locally, then the surface shows what the provider is doing. Preserve the person's context through uncertainty. | Never stage a fake percentage. Distinguish requested, launched, fulfilled and unknown in text. Allow departure without implying cancellation. |
| Handoff | Carry a recognisable name, colour relationship and task position between devices. Show which endpoint has control. | Change authority immediately. Never wait for a transition or assume clocks agree. A private view disappears immediately on revocation, including cached frames. |
| Resolution | An earned, occasional flourish may mark completion. A routine edit might simply settle into a beautifully typeset saved state. | Use actual evidence. No replay after reconnect. Still: an enduring, legible result. |
| Rest | Give typography, alignment, negative space, imagery and the physical surroundings room to work. | Quiet can mean no surface. A passive endpoint never wakes to perform a flourish. |

### Example: the same activity in three places

An editor selects a take on a workstation. The waveform expands from its
thumbnail, keeping the playhead under the pointer. The edit tools appear
beside the selection. A fast change of selection redirects the expansion.
On a handheld controller the same take has a large elapsed-time readout,
stable digits and a thumb-sized scrubber. On a shared studio panel an
authorised export can be a single quiet line of progress. The panel never
inherits the private thumbnail. The identity, hierarchy and quality of the
feedback connect these experiences even when the graphics differ.

## Where this fits in Ozma

- Use [VibeProfile](../ozma-display-ir/src/vibe.rs) for mood, form, material,
  density, colour, typography and motion direction. Treat its keywords as
  authoring guidance. Coherence scores cannot establish aesthetic quality.
- Use existing Widget IR identities, bindings, accessibility and ActionRef.
  Separate local input, authoritative observations and transient presentation.
  The renderer owns intermediate frames. A transition finishing must never
  issue a command, grant control or establish success. See [Intent UI](intent-ui-integration.md).
- Keep the user's choice of visual character independent of reduced motion,
  transparency, contrast, discovery, learning and attention permissions.
  A vivid still design and a quiet, fluid one are both valid.
- Use direct tracking for continuous input, a retargetable spring for settling
  where momentum matters, easing for bounded reveals, and discrete updates
  for exact values. Avoid smoothing away a warning or moving a hit target
  independently of its control. Under load remove secondary effects first.
  On e-ink, use spacing, weight and stable placement with sparse refreshes.

## Review before shipping

1. **Art direction:** supply the intended feeling, a resting frame, the most
   frequently used state, a still alternative and an example of excess to avoid.
   Check hierarchy in greyscale and contrast against changing backgrounds.
2. **Behaviour:** capture entry, rapid reversal, repeated input, a slow or
   failed provider, interrupted handoff and return. Inspect at normal speed
   and frame by frame. Check focus, reading order, cancellation and privacy.
3. **Engineering:** record input-to-first-visible-response and frame intervals
   (median, p95, worst gap), missed refreshes and idle work on each target.
   Separate local feedback, provider acknowledgement and observed completion.
   Swap return alone does not measure visible response. At 60 Hz each refresh
   is 16.7 ms; at 120 Hz it is 8.3 ms. These are frame periods, not latency budgets.
4. **Human evaluation:** compare the existing view, an art-directed still
   version and the same design with motion. Counterbalance order. Ask what
   people noticed, how it felt and which version they want to keep. Measure
   task success, wrong turns, reversals, ability to identify current state and
   interruptions. Revisit after repeated use; distinguish delight from novelty.
   A preference for stillness is a valid result. Never use dwell time alone.
5. **Release:** reject lost input, misleading success, privacy leaks, a motion-only
   cue or an unavoidable delay. Record artistic judgement separately from test
   results. Trials require consent. No physical or household results are implied.

## Composition follows the activity

![Browser Home and native CPU previews: grid, Evening feature and Studio feature](composition-comparison.jpg)

The left column shows browser Home, the right column the Rust receiver.
The native feature uses a static procedural landscape tinted by the theme.
Only the title and detail need to follow selection. Generic browser Display
uses an additional non-interactive panel with the same focus relationship;
it reads the rendered widget label and value without moving keyboard focus.

`vibe.keywords` can request a featured selection (`feature`) or a grid without
an expanded selection (`grid`). Use `feature` when a person is looking around
and needs context about the current item. Use `grid` when they know the task,
prefer fewer visual changes, or need more space for targets. These choices
are independent of material, palette, motion and discovery preferences.

The optional `meta.ozma_ir.composition` value is `{"mode":"feature","anchor":"focus"}`
or `{"mode":"grid","anchor":"none"}`. An explicit grid keyword wins a
conflict in authored widgets. Without a recognised keyword the renderer keeps
its existing layout. The controller and browser projectors also accept an
explicit composition choice; a host can veto the feature using `allow_feature=False`
(`allowFeature:false` in JavaScript). Ambient views omit the hint. This is
a local rendering convention using the existing Widget IR, with no new grants.

In browser Home use **My home → Composition** or compare `?profile=mixed&composition=feature`
with `?profile=mixed&composition=grid`. A grid keeps the controls in order
and uses the extra vertical space for larger targets. Feature shows a separate
title and detail; moving rapidly across Home updates logical focus immediately
and lets the title follow after a brief pause. On a shared surface, derive
the feature from the filtered view. Never cache a personal title across an
audience change or send it separately as decorative content.

The [composition vectors](../tests/fixtures/display_ir/interaction_composition.json)
check keyword handling across the compiler, controller and browser. The native
comparison also verifies that changing presentation leaves actions, field
bindings, values and initial focus intact. Human review should compare the
cost of finding a known control with the benefit of a richer selection preview.

### Activity-specific illustration

![Cropped Home and native preview headers: cinema, audio, workspace, lighting, play, time, fallback and artwork off](activity-art.jpg)

Browser Home is on the left and the Rust receiver on the right. The synthetic
browser timer advances while selecting cards; native previews use fixed values.

Give a visible activity a `vibe` such as `{"keywords":["motif:audio"]}`.
For an authored Widget IR scene, also include `feature` in the scene's
keywords. The controller selects art after audience filtering. The Display
compiler resolves the final numeric action IDs before writing the optional
`meta.ozma_ir.composition.motifs` map, e.g. `{"41":"audio"}`. A host must
filter the source widgets and actions before compiling a shared definition.
Home resolves the same vocabulary against its filtered tile IDs. Live titles,
file paths and arbitrary strings never become illustration instructions.

| Keyword suffix | Local illustration | Example |
|---|---|---|
| `cinema` | Projector | Continue a film |
| `audio` | Turntable | Music or audio monitoring |
| `workspace` | Workstation | Desktop or build |
| `lighting` | Pendant lights | Room lighting |
| `play` | Controller | Console or gaming PC |
| `time` | Hourglass | Timer |

These are category illustrations. They do not sample media, reflect actual
sound levels or claim the application is running. Details and progress retain
their own evidence. Ambiguous or absent motifs fall back to the renderer's
ordinary feature treatment. Only the focused item's art is active. No
animation loop is needed. Native damage tracking includes the artwork even
if two actions have identical labels and values.

**My home → Show artwork** and `?artwork=off` retain the title without the
illustration. A controller endpoint can also specify `artwork=False`. This
removes motif bindings and suppresses fallback art. Grid and ambient views
receive no motif map. Art and motion preferences remain independent.

The [vectors](../tests/fixtures/display_ir/activity_art.json) cover spelling,
conflicts and omissions. The review compares the artwork region separately
from changing text and focus. The native pass also requires a blank artwork
region with the switch off. Inspect each capture in the review gallery; pixel
differences alone cannot establish legibility or preference.

### Typed activity readings

![Timer, brightness and job progress at 0, 50 and 100 percent](activity-readings.jpg)

Each pair shows a Firefox artwork crop above the native CPU preview. The
browser prints the exact reading beside the title, outside this crop. The
controller supplies synthetic observations for these comparisons.

In a featured Widget IR scene, pair `motif:time` with `reading:remaining`,
`motif:lighting` with `reading:brightness`, or `motif:workspace` with
`reading:progress`. Bind the widget metric to a `uint` whole percentage.
The compiler uses the compiled metric key and action ID to emit, for example,
`composition.readings = {"73":{"field":"timer.level","kind":"remaining"}}`.
Only include fields the audience may read. Hiding artwork is a display
preference; it does not revoke read access or remove the underlying state.

The mesh adapters accept seconds remaining and duration from one timer
observation, confirmed brightness, or a running job's reported percentage.
Timer percentages round up so the final second still shows a positive value.
Expiry removes the observation from subsequent projections. Missing, invalid
or incompatible readings restore the category illustration and clear the
percentage. Renderers never infer a reading from text or run a countdown
independently. The Home demo simulates the owner locally.

The review exercises [shared binding cases](../tests/fixtures/display_ir/activity_readings.json),
checks focus through data updates and compares illustration regions without
the printed numbers. The geometry is illustrative; use the numeric label
for the exact reported percentage.

### Direct manipulation

![Lighting preview, receipt, confirmed observation and timer editing](manipulation.jpg)

In the offline Home fixture select Lighting or Oven timer and press Enter.
Use arrows, a wheel or a pointer on the track. Enter applies; Escape discards
an unsent draft. The live mark and featured illustration follow observations.
The thumb follows the draft. A receipt leaves the live mark in place. A fresh
observation can confirm the requested value or show a different result.
Closing after submission only dismisses the editor. A lost response requires
reconciliation before another request. The synthetic timer edits total minutes,
preserving elapsed time; the owner contract uses whole seconds.

Register a `ManipulationAction` with the existing `ComposedOwner` capability
and bind it through `ActivityLink`. The controller emits a single declared
`uint` parameter and an adjustment hint under `meta.ozma_ir.composition`
only for a bound, visible control with a current reading. The hint carries a
field, parameter, unit, step and bounds. The receiver never chooses a provider.
Brightness accepts 0–100; duration accepts 1–86400 seconds.

The trusted host creates a `ManipulationSession` against the displayed
revision, generation, seat, modality and lease. Use `dispatch_invoke` with
the decoded Display action and stream sequence. The owner checks the route
again on commit and consumes one sequence. The handler receives a typed
declaration and the bounded value. After an attempted dispatch no alternate
provider is tried. Observation and acknowledgement remain independent.
The controller session is in-memory; its default deadline is ten seconds.

The generic browser uses a range input and treats a sent frame as uncertain
until readback. The native receiver uses its footer, arrows, OK and Back;
matching readback ends the wait. Neither has a separate transport receipt.
The Home fixture demonstrates richer receipt and failure states locally.
Production stream hosts must associate gestures with the displayed revision
and route to the bound session. These tests use synthetic owners only.

Media selection can draw on [OzmaMedia](ozma-media.md) for viewer-filtered
facts and associations. Selecting a record does not start playback.

## Authored appearance across Display surfaces

![Earlier appearance comparison before native feature support: Evening, Studio and Arcade.](appearance-comparison.jpg)

These are synthetic captures of the same Lounge activities. Evening and
Studio differ in type treatment, palette and shape. Studio and Arcade share
their typography and palette; compare the spacing and surface brightness.
Browser Home supplies its own landscape, icons and title. Native uses a
compact card view. Neither image establishes a preference or physical latency.

The same activity can have a different visual character on each endpoint.
The Rust compiler, browser and controller recognise a small set of existing
`VibeProfile` terms. Only recognised values enter `meta.ozma_ir.appearance`.
This optional convention adds no execution bindings or required SDK fields.

| Authoring field | Compiled key | Values in priority order |
|---|---|---|
| `material` list | `material` | `matte`, `luminous` |
| `density` string | `density` | `compact`, `comfortable` |
| `typography` list | `typography` | `technical`, `editorial` |
| `form` list | `shape` | `square`, `rounded` |
| `color` list | `palette` | `warm`, `cool` |

Each property is optional. The first recognised value in the table wins
when widgets disagree. Case and surrounding whitespace do not matter.
Unrecognised words remain in the authored source. They never become arbitrary
CSS or drawing commands. The [shared fixtures](../tests/fixtures/display_ir/interaction_appearance.json)
test the compiler, browser and controller against the same decisions.

Use **My home → Appearance** to keep the selected layout and change its
presentation. `?profile=mixed&look=evening`, `look=studio` and `look=arcade`
are reproducible previews. Each borrows only the appearance of an authored
profile. Motion, control grants, visibility, audience and discovery stay
independent. Guest choices remain in the URL. The native controller accepts
the same keys as `build_tv_home(..., look='studio')`.

Generic browser Display uses scoped styles, suppresses them for explicitly
selected themes and leaves forced colours and contrast preferences in control.
Groups of 2–12 children reveal together with slightly different finish times;
larger groups use one reveal. A replacement cancels active feedback and clears
the old styles. In the native receiver, palette and material choose solid
colours, shape and density affect panel corners and gaps, and typography adjusts
tracking in the bundled font. Explicit native theme values take precedence.
The endpoints share direction while retaining local rendering techniques.

## Authored motion across Display surfaces

Use `vibe.motion` on an existing Widget IR object or a trusted mesh profile.
For example, `{"vibe":{"motion":["precise"]}}` gives a workstation a short
response. A profile overrides its catalogue default. The compiler reduces the
keywords across all widgets to one optional presentation hint for the scene.
This is a local Ozma rendering convention. No SDK schema or intent changes.

| Priority (highest first) | Focus | Press | Reveal | Settle |
|---|---:|---:|---:|---:|
| `still`, `reduced` or accessibility veto | 0 | 0 | 0 | 0 |
| `precise` | 110 | 90 | 140 | 150 |
| `expressive` | 180 | 130 | 260 | 280 |
| `fluid` | 160 | 120 | 200 | 220 |

Values are milliseconds. Whitespace and case are ignored. Unrecognised words
alone produce no hint. The optional `meta.ozma_ir.interaction` has a `mode`
of `still` or `fluid` and a `durations` object with those four keys. Fluid
requires all four integer durations in 0–300. Defaults are hypotheses for
review. They express relative pacing across devices; displacement, colour and
frame rate are renderer choices.

- **Browser:** generic Display loads the optional helper on demand for reveal,
  focus and press. Home and Signal bench derive the same timing from the
  projected role. The workbench also uses settle on local input release.
  `?motion=off`, host reduction and system reduced motion suppress animation.
- **Native:** [receiver feedback](../ozma-appliance-native/RESPONSIVENESS.md)
  changes the focused border colour and keeps the existing pressed indicator.
  A page change can reveal the new focus, and release settles the highlight.
  No content is moved. Native keeps at least 40 ms of pressed feedback and
  retains the original static indicator when motion is off. Set
  `OZMA_REDUCED_MOTION=1` before startup to suppress fades.
- **Transfer:** after a consented transfer, call `surface(..., invoked=True,
  start=activity_key)` when the recipient explicitly asks for controls.
  Project fresh authorised data, preserve activity identity, and choose a
  destination action from its own table. An ambient view remains still. No
  animation state, source screen capture, private thumbnail or grant travels
  with the focus hint. The host still owns authority and lifecycle decisions.

The [shared vectors](../tests/fixtures/display_ir/interaction_motion.json)
exercise Rust compilation, Python and JavaScript mapping, and native parsing.
The [browser integration check](../web/display/tv-home/check_projection.py)
passes a controller-generated definition into the actual Display client in
Firefox, checks its timing and replaces it with a reduced-motion view. Run
`python web/display/tv-home/review.py /tmp/opencode/motion-review --rust`
with both locked Cargo dependency sets cached to include the Rust checks in
the motion gate. This builds the native receiver, writes four synthetic
snapshots and renders each with `--preview`. The gate checks that the image
bytes differ while the definitions and values outside appearance and composition are identical.
Without `--rust` the browser workflow runs the controller
and browser checks; separate Rust workflows exercise the two crates.

## Executable browser comparison

![Firefox captures: Home above Signal bench, baseline left and fluid at rest right](interaction-comparison.jpg)

Home aims for a warm evening atmosphere. The landscape stays still; focus
changes the tile immediately and a brief pause before the title changes keeps
it legible during fast navigation. Signal bench aims for precision. A synthetic
waveform follows direct input; its preview can change while an earlier request
is pending. The confirmed value only changes after simulated success. The
shared [feedback helper](../web/display/interaction-motion.js) retargets from
the current visual pose and cancels on reduced motion or a hidden page.

Serve `web/display` locally and open `tv-home/index.html?design=baseline`
or `interaction-workbench/index.html?design=baseline`. Repeat with `still`
and `fluid`. Compare the composition first, then repeat the same input sequence.
The workbench uses a simple reference design; Home keeps its earlier treatment
for comparison. Keep audience, viewport, content and discovery variant fixed.
Compare equivalent states rather than changing the content to favour a design.
Fluid is the default browser demonstration. A still request or system motion
preference takes precedence over expressive effects.

Run `python web/display/tv-home/review.py /tmp/opencode/interaction-review`
in the [review environment](tv-home-experience.md#review-process) with a fresh
output directory. Open the resulting `index.html` to inspect the six resting
captures, two reveals sampled at 25% of their duration, and pending and rejected states.
The [graph](tv-home-review.drawio) runs up to two checks concurrently. An
Intent UI or motion failure blocks both surface branches. The automated report
requires all branches and screenshots. It cannot authorise a human trial.

`interaction.json` records 24 alternating directional inputs per Home design,
one per animation frame, with synchronous event-to-DOM-focus time, frame
intervals and concurrent animation counts. The 95th percentile uses nearest
rank. Browser timers may be rounded to zero. Headless rendering, scheduling
and concurrent checks affect these samples. They identify issues to inspect;
they cannot rank designs or establish display refresh, missed frames or
physical response times. Compare target hardware separately when authorised.

### Optional consented review

Use [reviewOrder](../web/display/interaction-review.js) with sequential slots
0–5 for the six permutations. Use the second argument `true` on a return visit.
Skip motion altogether for anyone who wants stillness. Run the same tasks:
find an activity, reverse direction, open and return; adjust a preview, inspect
a result and identify what actually changed. Ask about the experience before
disclosing which design was intended to be more expressive.

`summarizeDesigns` accepts manually provided, anonymous records like this
synthetic example. It never reads browser events or stores observations:

```json
{"surface":"home","design":"still","visit":"first","success":true,
 "wrongTurns":1,"interrupted":false,"appeal":4,"control":5,"comfort":4}
```

Use `null` for unknown success. Optional ratings of appeal, control, enjoyment
and comfort run from 1 (low) to 5 (high). The summary preserves distributions
by surface, visit and design. Keep missing responses missing. Record chosen
preferences separately with consent. Never infer enjoyment from extra inputs.
