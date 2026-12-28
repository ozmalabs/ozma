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
