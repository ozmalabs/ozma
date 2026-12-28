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
the existing index can survive `from_index` filtering. No new association
store, live artwork retrieval or media migration is performed here.

`MediaIndex` continues to own catalogue persistence, freshness and overrides.
Provider progress, playback sessions, picture processing, delivery grants and
`MediaRouter` execution retain their lifetimes. A viewer may see a title
without having permission to play it. The existing `MediaItem.to_dict()`
response remains available to current clients.
