# OzmaMedia

## Exploring connections without playback

`MediaExploration(repository, scope, subject, current=...)` is a per-publication
host reader. The host binds an authenticated viewer, subject and current lease.
Pass `read()` or `read(choice)` results to the optional browser exploration
adapter. Only display facts and opaque navigation choices cross the boundary.
The reader checks the starting revision and each reviewed edge along the path,
including provenance and target revisions. It skips timed cues, cycles, artwork
and delivery representations, limits traversal to six edges and inspects eight
rows per page plus one for continuation. A page of withdrawn links can be empty.
Back and First page produce fresh choices. Revocation requires the host to close
the reader and withdraw the visible scene. Exploration never dispatches media.

`OzmaMedia` is the catalogue object shared by the controller and Rust media
crate. It groups **identity**, **metadata** and **associations**. A movie,
episode, audio recording, image or subtitle can each have their own identity.
An application may present multiple views of the same record.

* `identity` is `{source, kind, id}`. Use a consistent provider namespace
  within the viewer's catalogue. Kodi ID 7 for a series and ID 7 for an
  episode are different. Cross-provider equivalence still goes through the
  existing identity review process. Titles never establish equivalence.
* `metadata` contains attributed facts: title, year, description, genre,
  language, show title, season and episode. Repeatable facts remain separate.
  A show title can come from the series even when the subject is an episode.
* `associations` are directed, attributed links to other media identities.
  Kinds: `artwork`, `audio`, `subtitle`, `series`, `related`, `source`.
  The source asserting a link may differ from its target. Links carry no
  access rights, filesystem paths, stream URLs or playback commands.

See the [shared example](../tests/fixtures/ozma_media.json), exercised by
`controller.tests.test_ozma_media` and `cargo test -p ozma-api --test ozma_media`.

## Use from the controller

```python
from controller.ozma_media import MediaId, OzmaMedia

identity = MediaId('jellyfin', 'episode', '7')
view = OzmaMedia.from_index(index, principal_scope, identity, associations=links)
```

Obtain `principal_scope` from the authenticated host. `from_index` uses the
existing `MediaIndex` fresh record lookup, checks kind and scope, then checks
each referenced record in the same scope. It returns `None` for a hidden
subject. A hidden source removes its facts and links; a hidden target removes
its link. The checks are separate reads. Reproject on change and reauthorise
when fetching an asset. Do not cache projections across viewers.

For a `MediaRouter` result, use `item.ozma_media(associations=links)` and
call `visible_to(visible_ids)` with trusted, viewer-specific identities.
The Rust entry point is `ozma_media::OzmaMedia::visible_to`. Only the filtered
Rust projection implements serialization. Supply links from a trusted host;
episode-to-series links also come from provider references. Only records in
the existing index can survive `from_index` filtering.

`MediaIndex` continues to own catalogue persistence, freshness and overrides.
Provider progress, playback sessions, picture processing, delivery grants and
`MediaRouter` execution retain their lifetimes. A viewer may see a title
without having permission to play it. The existing `MediaItem.to_dict()`
response remains available to current clients.

## Durable associations and featured artwork

![Home, native receiver and generic browser Display with a film backdrop and album cover](ozma-media-comparison.jpg)

The left column shows a landscape backdrop and the right a square cover.
Rows show browser Home, native CPU preview and the generic Display header.
The illustrative catalogue is synthetic. Open the Home demo with
`?profile=mixed&media=demo` to try it. Add `&audience=shared` to see the
public radio entry without requesting the private film fixture.

`MediaLinkRepository` stores reviewed associations in a separate private
SQLite file supplied by the host. It opens read-only at the policy level
unless `can_edit(scope, subject)` explicitly allows an edit. The host must
derive the scope from the authenticated viewer. Example:

```python
from controller.ozma_media import AssociationKind, MediaAssociation
from controller.ozma_media_links import MediaLinkRepository
from controller.media_presentation import catalogue_features

links = MediaLinkRepository(path, index, can_edit=host_policy)
link = links.add(scope, movie, MediaAssociation(AssociationKind.ARTWORK, movie, image),
                 role='backdrop', expected_revisions={movie: movie_rev, image: image_rev})
media_for = catalogue_features(index, links, scope, {'film': movie}, read_asset)
snapshot = mesh.surface(endpoint, media_for=media_for)
```

`movie` and `image` are `MediaId` values. The host supplies a viewer-specific
`read_asset(scope, subject, image)` which checks byte access and returns an
approved SDR PNG/JPEG rendition or `None`. Link creation pins revisions for
subject, provenance and target. Reads recheck all three. Re-review a changed
link before presenting it again. `links.revoke(scope, movie, link.link_id)`
removes the exact reviewed link. It leaves media and catalogue records intact.
The two databases have separate transactions. The resolver checks again
after loading bytes, but revocation cannot retract an already transmitted
image. Replace the definition on audience, entitlement or revision changes.

The resolver tries backdrop, cover, poster and thumbnail in that order by
default. Pass `roles` to change the order or restrict eligible roles. Only
admitted, bound actions in featured composition trigger resolution. A missing
asset falls back to the next eligible image or the procedural illustration.
The host can precompute the projection away from the input loop; SQLite reads
and image processing are synchronous. Do not share it across viewers.

The optional `composition.media` map uses decimal action IDs. Each entry
contains either an opaque asset handle or a legacy inline RGB8 PNG, plus
palette accent, role and year/genre caption.
The preview strips source metadata and accepts no remote locator. The output
is limited to 640 × 360, 256 KiB per PNG, eight entries and an estimated
960 KiB definition budget, with starting focus first. The existing picture
pipeline remains responsible for HDR conversion. No HDR output qualification
is implied by these SDR catalogue previews. This integration supplies no live
provider fetcher or public edit endpoint.

## Editions and representations

An `edition` link identifies a particular cut of the work. A `representation`
link identifies a rendition of that edition or, when editions are unnecessary,
of the work itself. Model the theatrical and extended cuts separately even
when they share a title. A 1080p file and a UHD file of one cut may share its
timeline. Do not infer the timeline from resolution or title alone.

```python
from controller.ozma_media_representations import MediaRepresentations

choices = MediaRepresentations(index, links)
cuts = choices.editions(scope, movie)
files = choices.representations(scope, movie, edition=cut)
eligible = choices.select(scope, movie, file, request, edition=cut)
```

The host supplies the `OfferRequest` and viewer scope. Listing a reviewed link
does not promise playback. Selection narrows `MediaIndex.select_delivery_offer`
to the requested provider, item, revision and optional rendition before the
existing compatibility and grant checks rank offers. It returns a visible
association or `None`. The caller must authorise playback again at execution.
The API does not expose a provider URL, grant or offer to the renderer.

## Timeline and seeking

![The offline player shows its current position alongside a draft in the next chapter](ozma-media-seek.jpg)

At 1:02:00 the owner still reports “The ascent”. The draft points to
“Above the clouds” at 1:06:40. The original position remains marked on the
track while the user explores a new one.

The repository accepts `add_cue(scope, source, link_id, start_ms=...,
end_ms=..., kind=...)`. A `chapter` refers to a reviewed `related` link;
`audio` and `subtitle` refer to links of the corresponding kind. Time ranges
include their start and exclude their end. Overlapping cues are valid.
`timeline(scope, source, position_ms=...)` returns matching cues in start,
end and link order. Omit `position_ms` to list them all. Revoking a link
also removes its cues. A stale catalogue revision hides them until review.

An owner can observe `media=SeekableMedia(identity, position, duration)` on
an activity with an explicitly granted `seek` capability. The host supplies
`chapters_for=catalogue_chapters(index, links, scope)` when projecting its
surface. Use the identity of the exact timeline being played. The renderer
receives up to 64 visible chapter titles and ranges and a whole-second
position field. Audio and subtitle cues stay in the catalogue. A change of
timeline identity drops outstanding claims. By default any newer owner
revision invalidates the draft. See the explicit continuity option below.

Try the offline Home fixture with `?profile=mixed&media=demo&seek=demo`.
Enter opens the film timeline. Left and Right preview five-second steps;
Page Up and Page Down select adjacent chapters. Drag away from the track
vertically to make finer horizontal adjustments. Escape cancels an unsent
draft. Enter applies it once. The native receiver uses Up and Down for
previous and next chapter. Both wait for owner readback. Timing is stored in
milliseconds; jumps round up to the first whole second inside a cue and skip
cues without one. The example runs against a simulated, stationary player.
No real seek, track switch or provider session is initiated by the demo.

### Temporal artwork and asset delivery

![Home preview, native timeline and the edition and track picker](ozma-media-controls.jpg)

The examples use chapter illustrations. They are separate synthetic player
fixtures with different durations. The active draft selects a still for the
interval it occupies. Exiting the editor or applying the draft clears the
still. The live position and original artwork remain independent.

Create `MediaPreviewAssets(index, links, authorize=policy, read_asset=read)`
on the trusted host. Both callbacks take `(scope, subject, chapter, image,
source_revision)`. Prepare only for an admitted seek control:

```python
snapshot = mesh.surface(endpoint,
    chapters_for=catalogue_chapters(index, links, scope),
    previews_for=lambda subject, seconds: assets.prepare(scope, subject, seconds))
```

Only intervals and opaque handles travel in `adjustments[id].previews`.
Bind the current authenticated viewer and exact timeline when calling
`assets.resolve(scope, subject, handle)`. Each lookup rechecks access,
revisions, cue and artwork links, even on cache hits. A handle grants no
access. Wire returned PNG bytes to the generic browser's `resolvePreview`
callback or the native model's `seek_preview_asset` / `set_seek_preview_png`
pair. The host supplies the transport and must clear the view on access
changes. The browser Home demo loads only fixed synthetic PNGs.

For shared delivery of featured artwork and chapter stills, use
`catalogue_features(index, links, scope, {'film': movie}, assets=assets)`.
The five-argument callbacks receive `chapter=None` for a direct feature.
Authorise that use separately. Both browser renderers accept `resolvePreview`
returning a promise for a `Uint8Array`; native uses `Model::feature_asset()`
and `Model::set_feature_png(handle, bytes)`. The asset handle is scoped to
the original subject and viewer. Do not use it as a URL or filesystem path.
Inline `read_asset` remains available for hosts without a resolver.

### Paired HTTPS delivery

The appliance host can opt in with `create_app(..., access=access, origin=origin,
preview_for=lookup)`. On the host, `lookup(pairing_digest, generation, handle)`
returns `(assets, viewer_scope, subject)` for an admitted publication or `None`.
Keep bindings in the publishing process and retire them on replacement or
expiry. A CLI publishing from another process cannot supply the in-memory PNGs.
The endpoint is absent by default. Pairing and the active remote publication
must remain valid; input authority is independent.

For a full Display definition decoded from the paired WebSocket, use
`renderDefinition(definition, {resolvePreview: pairedPreviewResolver(definition)})`.
The resolver posts the lowercase hex definition hash and handle (64 characters
each, concatenated) to same-origin `/display/preview`. The host checks the
published feature or temporal list, resolves the asset under current grants,
and checks the publication again before returning an uncached PNG. A socket
closing does not itself revoke a still-active pairing or publication.

The HTTPS appliance page advertises `paired_previews: true` for the paired
remote role. Only hosts configured with `preview_for` opt into showing those
publications in the browser. While a publication is active the page is view
only. On replacement it aborts outstanding preview requests, disposes the
scene and resets update sequencing. Clearing or expiring the publication
restores the timer. Pairing revocation closes the socket; the page also clears
on disconnect, loss of updates, going offline or hiding the page. Other hosts
can use `clearDisplay()` on session loss. Revoking just an individual image
grant blocks subsequent requests; replace the publication to remove pixels
already displayed. This route provides no playback or application control. The TLS Firefox test
in `tests/test_appliance_timer.py` uses synthetic PNGs and a temporary catalogue.

The in-memory cache holds at most 16 images per viewer for 16 viewers, each
at most 256 KiB, with five-minute expiry by default. Preparation considers
the first 64 cues, up to 32 image attempts and the first eligible interval
when chapters overlap. The repository currently reads the complete matching
timeline before this limit. Missing or expired previews leave the timeline
usable. Perform preparation outside the input loop.

### Continuous progress and control transfer

Owners that distinguish ordinary ticks from discontinuities can provide
`SeekableMedia(identity, position, duration, timeline_epoch=epoch)` and open
a `ManipulationSession` with `allow_progress=True`. Start against the exact
current revision. A draft survives consecutive nondecreasing updates within
the same timeline and duration. The owner must issue a new positive epoch
on a jump, restart or seek, including forward jumps. Gaps and backward
updates break continuity. Progress never renews the lease or deadline.
Transferring seek control requires consent from the receiving seat; a
read-only screen remains an independent presentation. Tests use simulated
links, with no household connection.

### Edition and track choices

On the film tile in the seek demo, press **C** or select **Playback options**.
Up/Down moves between fields; Left/Right changes the chosen value. Selecting
an edition rebuilds its video and track choices. Escape closes without
submitting. The browser fixture accepts local choices for demonstration.
The review also mounts the same dialog against a temporary, scoped SQLite
catalogue and checks rejection after a grant is revoked.

Use one `MediaChoices` instance for projection and submission. Return
`project(scope, subject, request)` to the UI. Submit exactly `edition_id`,
`representation_id`, `audio_id`, `subtitle_id` to `submit` with the same
scope, subject and request. Null disables subtitles or represents an absent
audio list. A successful result is host-only. It carries the exact offer,
grant and tracks; authorise again at delivery. Language, commentary and
accessibility labels come from trusted metadata. Unknown tracks are numbered.
This picker validates a choice; it has no provider activation or track-switch
side effects.

## Provider execution, transport and native controls

![Native feature and picker using an offline viewer projection](ozma-media-native-options.jpg)

`media_display.bind_choices` attaches an existing scoped projection to a
dedicated, admitted action with `CHOICE_SCHEMA`. The wire metadata is
`composition.choices[decimal_action_id]`. Native arrows select a row and
change its value. OK advances to Apply; only OK on Apply submits. Back
discards the draft. Generic browser Display uses the same four fields and
clears the editor when the scene changes. A socket write alone supplies no
receiver confirmation.

`MediaExecution` binds a single `ozma.media` operation to the trusted seat,
declaration, receiver session and current selection. Use `decode_choices` on
a version-bound stream, validate the host-selected operation, consume the
input sequence, then construct the one-shot action. `dispatch_choices` checks
the exact bound payload. The host supplies permission callbacks, fresh
`Observation` samples with revision-matched stream indices and, for edition
changes, a short-lived content ticket. Seek and track changes must match the
current representation. The edition path skips display wake and launcher
preparation. Independent readback is required; uncertain or partial changes
must be reconciled before any new operation. Tests use the real router with
a fake Kodi transport.

### Opt-in paired native dispatch

The paired appliance host accepts a `media_for(digest, generation)` lookup.
Omitting it leaves publications read-only. A trusted application owner can
create a `MediaPublication` with a dedicated action from `MediaExecution.definition()`,
an exact projected choice group or seek adjustment, a fixed operation, an
authenticated seat and a synchronous `build(payload)` factory. Pin the factory
to the observation used for the display and recheck seat, timeline epoch,
receiver and operation authority through the execution permission callbacks.
For seek, bind the current choice on the host and pass only `payload['seek']`
as the proposed position. For tracks or edition, validate the four projected
handles through `MediaExecution`. A track binding cannot open a different offer.

Publish `binding.snapshot()` **once** via `Publications.change('publish', ...)`.
Register the same binding instance under the actual pairing digest and resulting
generation for every socket. Remove the registration on revocation. Do not
reconstruct it on reconnect. The snapshot has a unique target ID because native
`InteractionEvent` echoes an ID without a definition version. Paired browser
preview sessions remain view-only. A native method advertisement is only a
format check; the host registration and permission checks supply authority.

The first valid submission consumes the registration before dispatch. The host
rechecks the publication, data, lease and registration during execution. A
`confirmed` receipt requires independent readback; `binding.readback` remains
host-only. An `unknown` outcome requires a fresh owner observation before
reconciliation. Never replay the command. Publish a new snapshot with observed
state and a fresh registration for the next interaction. The native renderer
still depends on these owner updates for visible confirmation. The default
timer CLI installs no media bindings or live player callbacks.

### Refreshing the presentation from owner observations

For automatic refresh, pass a `MediaRegistrations` instance as `media_for`.
Register the first published binding with `register(digest, generation, binding)`
and call `revoke(digest)` when the owner withdraws control. Give the binding a
synchronous `project_next(observation, outcome)` callback. It must rebuild the
viewer-safe projection and return a fresh `MediaPublication` bound to that
observation, or `None` to stop. Include the callback on each successor to keep
refreshing. Rebind any viewer-scoped artwork for the new generation separately.

The socket sends the receipt first. `confirmed` uses the receiver readback.
For `unknown` the registry attempts one additional read (two-second timeout)
with the original permissions, session and target identity. The observed
position can differ from the requested position. This read never dispatches
another command, changes the receipt or creates evidence of command success.
If there is no safe observation the old registration stays consumed. A denied
command does not trigger automatic publication.

Refresh requires the same seat, action and operation. Seek projections must
carry the observed position and duration. A transaction compares the pairing,
generation, definition and data before replacing the publication, preserving
its original expiry. A concurrent owner update wins. The next definition has
a new target ID and restarts its data sequence at one. Only the projection
travels over Display; provider observations stay on the host.

### Paired Intent UI adjustments

The same stream now carries lighting brightness and timer duration through
`ManipulationSession`. Supply `intent_for=IntentRegistrations()` to the paired
host. `media_for` and `MediaRegistrations` remain compatibility names. Both
binding types share one registry and the same single-use publication rules.

Create `AdjustmentPublication(link, modality=mode, read_owner=refresh)` only
for a consented `ActivityLink` with a matching input capability. Use the
authenticated modality. Construction creates a new mesh surface, invalidating
the previous input generation for that endpoint. Publish its `snapshot()` and
register it with the actual pairing digest and publication generation.

`refresh()` is a trusted async owner callback. It has one second to feed
readings through `MeshActivities.observe`; its return value is ignored.
Confirmation requires both fulfilled Intent UI dispatch and a strictly newer
matching owner reading. A differing fresh reading can replace the surface with
an unconfirmed notice. Missing readings leave the registration consumed.
Neither publication refresh nor receipt processing renews the owner lease.
The host must re-register on recovery and remove revoked bindings. The default
appliance CLI installs no household device adapters.

![Native lighting: current, local preview, requested and confirmed](ozma-light-adjustment.jpg)

`composition.intent_action` identifies the tracked adjustment. A local lamp
illustration previews brightness only while editing. During submission the
illustration returns to the owner reading; the amber marker shows the request.
The native timer displays duration separately from the remaining-time motif.

The generic browser Display editor presents a responsive dial for typed
brightness (0–100%) and whole-second duration (1–86400 seconds) adjustments
with step 1. Hosts serving `tv-home/manipulation.js` should also serve
`tv-home/dial.css`. Drag or tap the arc, use the accessible range input, or
use the increment buttons. The timer's dial and slider share a scale; Extend
changes the upper bound without changing the draft. Arrow Up/Down adjust
minutes, Left/Right seconds. Apply or Enter on the slider submits once.
Timer presets offer 5, 10, 15, 25, 30 and 60 minutes within the owner's
limits. Select a preset by tapping or clicking it, or use Page Up / Page Down
to move to the next longer / shorter preset while editing. At either end the
draft stays unchanged. Selecting a preset never sends a request. The full-size
native timer panel exposes the same presets and touch Apply / Cancel buttons;
smaller panels retain keyboard adjustment. These shortcuts require a typed
duration control with a one-second step and a range beginning at one second.

For solo surfaces, a `ManipulationAction` can supply a synchronous
`presets(seat, slot)` callback. Return up to six `{label, value}` records in
display order. Values are whole seconds for duration or integer percentages
for brightness. Labels are unique printable strings of 1–12 characters; values
must also be unique and within the existing adjustment range. For example,
`[{'label':'Reading','value':80}, {'label':'Evening','value':30}]` places
Reading first. Page Up and Page Down still select by numerical proximity.
The owner is responsible for any saved preferences and consent. The controller
only queries the current authorised seat, and omits personal presets on shared
and guest surfaces. `composition.presets[decimal_action_id]` is optional, so
older receivers can continue using the original adjustment schema. An absent
list retains the default timer shortcuts; an explicit empty or invalid list
suppresses them. Presets only set a draft. Apply sends the existing scalar
parameter and never a label or a separate operation.

Closing before submission discards the draft. Live readings may change
independently while the editor is open. The paired browser appliance stays
view-only. The Firefox projection checks use temporary owners, a disconnected
adapter and a local dispatch callback.

For fluid browser Display scenes the brightness and duration dials and the
playback picker expand from the initiating card. A temporary, inert background
uses the card and dialog bounds. Controls have final hit targets and keyboard
focus immediately. Closing restores focus immediately and uses only a blank
background for the return. Input, resize, viewport scroll, scene disposal,
visibility loss or a reduced-motion change cancel the visual effect. The
authored reveal and settle timings are capped at 300 ms. Missing styles or
motion support skip the transition. The review gallery includes a single-play
WebP sampled from Firefox; timings are authored samples, not frame-rate evidence.

When the focused feature already shows a procedural lighting or time motif,
the browser dial reuses that motif and palette. Its opening animation starts
at the feature illustration's centre. The source is hidden while the dial is
open and restored immediately on close. Lamp geometry follows the local draft
while previewing; the hourglass continues to use owner-reported remaining
percentage, independent of the proposed duration. Artwork suppression and
reduced motion are independent. No media asset or arbitrary markup is copied.

![Native lighting at 0, 36 and 180 ms; timer current, preview and request](ozma-control-motion.jpg)

The paired native controls use the authored fluid focus timing, capped at
180 ms, for the local draft marker and lamp illumination. Retargeting starts
at the interpolated position. Text and submission use the exact draft on
every input. Reduced motion, missing timing metadata, cancellation and
submission bypass the sweep. The timer scale fits the current and proposed
durations, from one minute through 24 hours. For one-second timer controls,
Left/Right adjust seconds and Up/Down adjust minutes. The hourglass continues
to use the independent remaining percentage reported by the owner.

### Native interaction feedback

The paired Rust client advertises `media_receipts: true`. For a publication
with `composition.media_action`, it tracks the matching action's random
idempotency key. The server echoes the key as a decimal string in the
requesting socket's receipt. A queued request shows a pending message; a
local queue failure allows retry. Missing confirmation after six seconds
becomes uncertain. Only a matching pending request can accept a result.
The action remains consumed until replacement, including after denial or
timeout. Neither an acknowledgement nor a timeout moves the live marker.

An owner refresh includes `composition.observed_after` with the preceding
Display target ID. A matching successor shows a short confirmation or a
message that current playback is visible but the requested change remains
unconfirmed. Other replacements and disconnects discard the old feedback.
The nine native seek captures in the review gallery include pending,
confirmed, denied, unknown and reconciled states.

![Five native seek outcomes with separate requested and observed positions](ozma-native-outcomes.jpg)

`MediaContinuity.move` stages a viewer-scoped choice, position, duration and
epoch on a second authenticated activity link. It requires an unoccupied,
invoked home endpoint, source consent, destination consent and a fresh ready
reply. By default any new observation requires restaging. For seek-capable
owners that change epoch on every discontinuity, `move(..., allow_progress=True)`
requires the destination to acknowledge `follow_progress: true`. The initial
revision must still match exactly. Only consecutive, nondecreasing progress
within the same timeline can pass during staging. On success the host receives
an `Activation` with the new binding. Publish `activation.message()` with the
new surface generation to that destination only. Match the staged view ID and
epoch, and use the committed position and revision instead of the staged ones.
The loopback test sends real TCP messages between synthetic peers
and exercises a disconnect before commit. The host publishes activation
after accepting the new term. This does not migrate decoder state or qualify
post-commit partition recovery, LAN security, or physical playback.

`MediaFrameExtraction` is a Linux software reader for approved short clips.
Supply `authorize`, `current_revision` and `read_source` callbacks; the last
returns host-verified bytes or an open local file and a millisecond sample
time. The reviewed image revision must pin both source revision and sample
time. Pass the reader's `authorize` and `read_asset` to `MediaPreviewAssets`.
The initial format is single-track FFV1/Matroska with explicit 8-bit BT.709
SDR, at most 16 MiB, 30 seconds, 900 frames and 1920 × 1080. It uses bounded
ffprobe and FFmpeg processes. Unsupported formats, HDR, missing permission,
timeouts and stale revisions yield no still. The review uses silent synthetic
clips; no library scan or full-length movie decoding is required.

### Native paired preview delivery

The Rust receiver's `--connect` path and Home's paired display use the same
`/display/preview` POST as the browser. The HTTPS origin and session cookie
come from pairing, and the fingerprint comes from the applied `DisplaySession`.
The generic `--display` transport and offline layouts do not start this worker.

One background worker fetches and decodes PNGs. It keeps the latest focused
feature and draft thumbnail requests, preferring the draft when both are
pending. A newer selection supersedes a queued request. An in-flight request
can finish within the existing HTTP timeout; results from an obsolete focus,
generation or pairing are discarded. A failed lookup leaves the ordinary
text/illustration fallback until selection or publication changes. Asset
completion wakes the renderer without occupying an input or Display event slot.
The native TLS test uses a temporary OpenSSL certificate and a loopback peer.

The [executable review DAG](tv-home-review.drawio) runs extraction, provider
execution and loopback transport before the dependent asset, choice and
continuity checks. `--rust` also sends a temporary catalogue projection to
the native picker and revalidates its submission in Python. It captures the
feature, picker, live timeline, fallback, two previews and pending readback.
The final household trial remains manual.

### Reviewing ordered owner adjustments together

`ComposedAdjustment` in `controller/media_publication.py` lets a trusted host
offer a named activity such as **Reading**. Supported adjustments are brightness
and timer duration, in host-specified order. The host supplies two to four
`AdjustmentStep(link, target, read_owner, required=True, grant_revision=None)`
objects for distinct activities
with distinct labels and the input modality. Each link needs independent
consent for the same solo seat on an unoccupied
home surface. Setting duration does not start a timer.

The ordinary Display layout shows both current and requested readings. A
paired native receiver also gets a review page with Dismiss focused first.
Dismiss navigates locally; the user can return to review until expiry. It
doesn't revoke the publication. Paired browsers remain view-only. Missing
authority prevents construction even for optional steps. A missing provider
for a required step, or no available steps, produces a read-only snapshot;
publish it without registering an input binding. Legacy `(link, integer target,
async reader)` triples are required steps with no restoration authority.

Register actionable previews with `IntentRegistrations` as for a single
adjustment. Apply takes no parameters. The host consumes the request once,
checks all revisions and permissions, then checks each step again before
dispatch. Each application supplies an independent observation through
`MeshActivities.observe`. Confirmation requires fulfilment and a newer matching
reading. A required preflight failure prevents all dispatch. A required failure
during execution stops subsequent steps. An unavailable optional step is skipped;
an optional refusal or conflicting reading is reported and the next independent
step may proceed while the review is current. The overall deadline is five
seconds. There is no retry or rollback. A partial
result has an `unknown` receipt; the read-only report distinguishes confirmed,
conflicting, unavailable and skipped steps while the links remain valid.
The report preserves the publication expiry. A fresh attempt requires a new
preview and explicit Apply.

### Ending an activity and reviewing restoration

Keep the original binding in the trusted host for the activity lifetime.
`state` starts at `review` or `blocked`, passes through `applying`, and becomes
`active` when at least one step and all required steps confirmed, otherwise
`stopped`. This describes the Apply result; it does not renew leases. A stopped
activity may have confirmed effects. Inspect `report()` before ending while
the original surface is valid. `IntentRegistrations.refresh` only publishes
that read-only report and revokes the input registration.

`binding.end()` retires the activity without sending anything. On an explicit
request to review restoration, call `binding.end(propose_restoration=True)`
**instead**. Ending during Apply is ignored. Ending is final; at most one new
`ComposedAdjustment` is returned, or `None` if nothing qualifies. Creating a
proposal projects a fresh mesh surface and supersedes the old input generation.
Publish its snapshot and register it against the authorised pairing and new
generation as for Apply. Only a separate Restore action can send the displayed
original values. All proposed steps are required, even for a single eligible
effect. A refusal stops the sequence and the restoration ends permanently.

For each restorable step supply a trusted, synchronous `grant_revision()`
returning a nonnegative integer that advances on **every** relevant owner,
seat or provider grant change, including revocation followed by regrant.
The reader must observe the current application state after either request.
An unversioned step can apply but cannot be restored. Only confirmed changes
with the same owner, live lease, sequence, presentation identity, operation,
eligible providers, grants and exact observed revision and value qualify.
An intervening observation of the same value also disqualifies the effect.
The proposal repeats preflight and checks each step before sending. These
checks depend on timely owner observations and grant revisions; the application
remains responsible for final acceptance. There is no durable history, automatic
cleanup on disconnect, or transfer of restoration authority to another seat.

The offline review's continuity stage exercises stale inputs, revoked provider
permission, missing readback and replay. With `--rust`, `native-reading.png`
and `native-reading-result.png` show the synthetic 35% → 80% lamp change and
5:00 → 10:00 timer request with a conflicting 9:59 reading.
