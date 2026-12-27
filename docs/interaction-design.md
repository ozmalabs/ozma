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
