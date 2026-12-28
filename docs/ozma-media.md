# OzmaMedia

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
contains a re-encoded RGB8 PNG, palette accent, role and year/genre caption.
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
changes. The browser Home demo loads only fixed synthetic PNGs. Existing
featured artwork still uses its original inline projection.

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

The [executable review DAG](tv-home-review.drawio) runs asset, continuity
and choice tests before dependent rendering tests. `--rust` adds native
captures at rest, without artwork, with two previews and pending readback.
The final household trial remains manual.
