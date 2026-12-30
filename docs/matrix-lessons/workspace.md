# W — Shared workspace as a scene

Proposed host-owned editing profile over the SDK [scene messages](../../sdk/spec/proto/ozma/v1/scene.proto) and [remote scene model](../../sdk/spec/prose/remote-scene-integration.md). One host owns each `(issuer, workspace ID, generation)`. Persist the scene, member roles, and source bindings separately. A workspace can outlive every media session.

## Representation

* Use `SceneSnapshot` for roots, nodes, definition and revision. Keep `SceneNode.id` stable within a generation. Use parent, transform, clip and z for layout; use `SceneOp.upsert` for geometry changes, `move` for parent/order and `remove` for subtree deletion. No second layout language.
* Bind a node to an issuer-scoped source and incarnation in a host table. Resolve an admitted live source to `VideoSurface` channel/track per viewer session. Reissue session-local `ResourceRef` IDs on reconnect. Keep credentials, raw window handles and live frames out of shared history.
* Share placement and permitted annotations. Keep viewport, selection, hover, local focus and mute per viewer. Presence expires independently. A viewer can read the authorized projection; an editor can propose layout changes; membership, publishing, source access and input each need separate authority under [A](authority.md).

## Edit and render

1. An editor sends an operation ID, generation, expected revision and ordered scene operations. Recheck membership and every affected binding. The host requires `base_revision` for edits, assigns the resulting revision, and validates IDs, roots, cycles, bounds, resource limits and descendant removal on a copy. Commit all changes together. Deduplicate identical retries. Reject stale edits with a refresh request; never silently overwrite a concurrent move.
2. For differently authorized viewers, project before delivery. Omit private subtrees, labels, actions and resources; allow a neutral placeholder only if existence may be disclosed. Use per-view revisions and opaque mappings back to the host base for edits. Reject stale mappings. Send an authorized snapshot on join and coherent `SceneCommit`s thereafter. Use [G](sync.md) for recovery; its cursor and the scene revision serve different purposes.
3. Stage missing resources before presentation. Retain the last authorized frame on ordinary failure. On revocation immediately blank affected content, detach tracks, invalidate caches and release control before waiting for layout repair. For video-only clients composite only authorized sources at a trusted endpoint or decline the view.
4. Bind `InteractionTarget` hits to the presented revision and current source incarnation. Reject stale hits. Recheck target session ownership and consent at submission via [session control](../../ozma-session/src/lib.rs). Moving a tile never transfers keyboard ownership.

**Gaps and qualification.** The [native adapter](../../ozma-appliance-native/src/scene.rs) accepts a video/PNG subset and checks supplied bases; its removal path filters direct children. The [receiver](../../ozma-protocol/src/scene.rs) stages image resources. Gate deeper graphs and multiple live surfaces on demonstrated support. Add host persistence, editor serialization and projection tests: race two editors, remove three nested levels, reconnect with reused channel IDs, and revoke while an image is pending. Require one winning base, no orphan or stale pixels, no hidden resources in legacy output and zero input from a view-only participant.
