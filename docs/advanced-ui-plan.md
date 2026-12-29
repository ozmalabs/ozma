# Advanced Intent UI: implementation and qualification plan

Give each activity a recognisable presence on the mesh. A person should know
what they can change, what they requested, what actually happened and how to
leave. Preserve familiar application interfaces and let quiet surfaces stay quiet.

![Executable dependency graph](tv-home-review.drawio.png)

The [editable DAG](tv-home-review.drawio) drives the [review runner](../web/display/tv-home/review.py).
Blue boxes are contract checks, green boxes combine evidence across surfaces,
and the amber gate requires explicit authorisation. The runner accepts only
known stage names, executes at most two checks concurrently, blocks descendants
on failure and never runs the household trial. A passed report records software
behaviour. Human comprehension, physical latency and enjoyment need separate evidence.

## First delivery: seven parallel workstreams

| Owner | Depends on | Exit condition and evidence |
|---|---|---|
| Activity identity | Existing mesh admissions | `identity`: one live incarnation survives progress and authorised control transfer. Privacy change, replacement or expiry retires it. `motion`: a browser refresh restores only the matching focused control. |
| Widget IR | Existing VibeProfile, reading and composition contracts | `hierarchy` and Rust `motion`: an authored `hierarchy:instrument` promotes an available reading while retaining the label. Grid, explicit theme and artwork vetoes retain their existing behaviour. |
| Owner composition | Identity and loopback transport | `continuity`: review ordered supported steps, stop at a failed observation, preserve requested versus observed values and explain skipped steps. A second Apply cannot replay effects. |
| Browser instruments | Existing OzmaMedia cues and scoped images | `hierarchy` → `home`: fine steps, chapter stops and return to the opening position remain local until Apply. Escape abandons the draft. |
| Native instruments | Hierarchy, media choices and assets | `motion --rust`: show a larger timeline where space permits, keep targets stable, distinguish requested and observed positions and separate duration from remaining time. |
| Personal environments | Explicit consent, stable favourite ordering | `outcomes` → `home`: save one validated solo configuration locally, restore it on return and forget it. Guest and shared contexts omit personal storage. |
| Desktop navigation | Visible Home tiles and attention policy | `workspace`: find a visible activity by label, return focus without execution, restore the original focus on Escape. Hidden tiles, queries and metadata stay out of storage. |

Integration joins these branches in `experiences` after Home, workbench,
workspace and simulated handoff. Run from the repository root with the Python
controller dependencies, Pillow, Playwright Firefox, Node and cached Rust crates:

```sh
python -B web/display/tv-home/review.py /path/to/fresh-output --rust
```

Inspect `review.json`, the stage logs, `experiences.json` and `index.html`.
Omitting `--rust` excludes compiler and native evidence. The nine scenario
questions are defined in [check_experiences.py](../web/display/tv-home/check_experiences.py).
The evidence gate checks readable, distinct captures; each upstream stage owns
its behavioural assertions. Reading uses a synthetic conflicting timer reading.
The browser Reading example uses the shared Display stylesheet and read-only layout.
Listening and Watching use synthetic media. Gaming and Working exercise input
and layout. Cooking uses the timer. Ambient compares mirror and quiet states.
Handoff tests scoped sharing and withdrawal; Failure and recovery compares
uncertainty with observed results. None requires a connected household device.

### Controls and boundaries

- In Home, Ctrl/⌘+K opens Find activity when the surface has focus. Enter
  focuses a result. Press Enter again to operate it. Escape restores focus.
  A browser without modal dialog support keeps ordinary spatial navigation.
- In My home, Apply previews through the URL. Save Home locally stores one
  configuration for solo visits in this browser. Forget Home clears it.
  This is a demo audience switch, not authenticated multi-user storage.
  Production hosts must partition local preferences by authenticated viewer.
- In the Home seek preview, Left/Right move up to five seconds, Up/Down move
  one second. The Display slider uses arrows for seconds and Shift+Left/Right
  for coarse steps. Page Up/Down select chapters, R restores the opening
  position in the draft and Escape closes it. Only explicit Apply can submit.
- `composition.comparison` selects paired rows for `review` or `outcome`.
  The owner supplies the text; the browser does not infer success from values.
  The host accepts two to four distinct steps but the current adjustment
  registry admits only three distinct keys. Exact matching remains mandatory.
- The native timeline expands for a single transport row. Dense layouts keep
  the compact timeline. The authored hierarchy hint currently affects browser
  feature panels; native instrument layout uses the typed adjustment contract.

## Deliveries 2 and 3: acceptance criteria

| Delivery | Prerequisites | Acceptance before promotion |
|---|---|---|
| 2A · Activity continuity | Identity, owner composition, simulated handoff | Show destination, participant role and explicit join/leave. Test controller-only transfer separately from moving execution, including partition during commit and reconnection. |
| 2B · Interactive materials | Hierarchy, motion and both instruments | Retarget and reverse shared objects without jumping, including velocity where appropriate. Compare still and animated versions under load; preserve contrast and input on the first usable frame. |
| 2C · Accessibility | Workspace, instruments and outcome wording | Exercise screen readers, switch navigation, scaling and high contrast on each supported renderer. Require a non-gesture path for every action and test return focus after dismissal. |
| 2D · Media exploration | Assets, choices and browser precision | Add scoped thumbnail strips, association navigation and original-position return. Test privacy withdrawal, stale timelines and dense catalogues. No automatic playback. |
| 3A · Activity lifetimes | 2A and 2C, owner-specific grants | Author required and optional steps, inspect effects and offer fresh restoration only for still-owned, unchanged state. Test intervening changes and application refusal. |
| 3B · Professional workspaces | 2A, 2B, 2C and personal environments | Restore multiple application views, tool panels and companion controls with owner-approved state. Preserve the application’s own undo history and desktop escape routes. |
| 3C · Attention and feedback | 2B, 2C and separate user opt-ins | Qualify tactile and sound feedback on capable endpoints. Test suggestions between visits, stable favourites, local forget, interruption vetoes and no learning in guest mode. |
| Household qualification | Applicable deliveries, offline report and explicit user release | Compare baseline, art-directed still and fluid treatments in counterbalanced order. Record task success, wrong turns, comprehension, interruptions, subjective preference and first-visible-response timing. Repeat after novelty fades. |

## Integrated software and remaining qualification

All seven delivery gates feed the report, for a total of 26 automated stages.
The runner rejects disconnected stages. Use `--rust` for the native suite and
CPU captures. The browser-only run still uses synthetic Python owners, temporary
catalogues, loopback transport and Firefox with intercepted fixture resources.

- **2A · `participation`** — [Owner participation](mesh-hci.md) and the
  [host review](../controller/activity_review.py) separate joining, leaving,
  taking control and moving execution. Bind `renderDefinition`'s optional
  `participation` to `{controls: review.controls(), submit}` on a trusted
  interactive host. Deliver the opaque choice to `review.submit` on the same
  authenticated binding, then publish a fresh observation. The UI never
  grants control on join. A host must fence stale connections and re-check
  destination readiness. The tests move a synthetic build; no live migration
  or network service is enabled. Paired view-only appliances remain read-only.
- **2B · `materials`** — interactive browser instruments continue from their
  current pose, brake on reversal and suppress secondary motion after a long
  frame. `materials.json` compares still and fluid controls under synthetic
  load. The native receiver preserves compatible scalar velocity. These
  thresholds still need real display frame pacing and contrast review.
- **2C · `accessibility`** — add `?access=switch` to the Home demo for visible
  focus, high contrast, text reflow and Next/Select controls. The Firefox gate
  exercises keyboard emulation, forced colours and 200% text at 320px. The
  [native options](../ozma-appliance-native/README.md) require a trusted local
  adapter for speech. Actual assistive devices remain a manual gate.
- **2D · `exploration`** — seek previews show at most three scoped stills at
  once. `renderDefinition` accepts `exploreMedia` from a trusted host bound to
  a [MediaExploration](../controller/media_exploration.py) reader. Each choice
  rechecks the path. On withdrawal close the reader and dispose or replace the
  displayed scene. No playback action is available from connections.
- **3A · `lifetime`** — [composed adjustments](ozma-media.md) accept optional
  steps. Owners may end a composition and offer a new review of eligible
  previous values. Restore requires fresh consent and a monotonic grant
  revision; no effect is replayed automatically.
- **3B · `professional`** — [Field studio](../web/display/workspace/README.md)
  demonstrates two independent views, detachable in-page panels, scoped
  save/restore and retained editor history. Real applications supply their
  own panel and command bindings. Separate OS windows and document persistence
  across restarts are outside the browser fixture.
- **3C · `feedback`** — Home offers independent, default-off touch and click
  cues on eligible completed navigation. Tests use fake outputs. The demo
  suppresses them when hidden, interrupted or outside solo Home. The host
  must provide current occupancy and interruption signals. Consented topic
  suggestions are scoped to the chosen time budget between visits; guests
  do not learn. Forget Home removes feedback settings; discovery consent
  has independent reset and revocation.

Keep physical effects, microphone access, live deployment and household
research outside automated qualification. A software pass cannot establish
device readiness, speech intelligibility or household preference.
