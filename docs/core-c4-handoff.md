# C4: native presentation and focus handoff fixture

**Partial.** The integration fixture uses real loopback QUIC, the browser
scene hub and scene receiver, and the normal native H.264 capture, encode,
transport, reassembly and decode path. A test host publishes moving scene
placements, an existing synthetic capture provider supplies the video, and
the node records input in a fake sink. This qualifies the native focus
cutover at the sink and presentation preparation at the scene commit and
decoded-picture boundaries.

## Cutover

- Two native sessions on one node can present in parallel. The replacement
  needs its own control grant and target-local consent. Its connection starts
  without input ownership while the original controls the target. A view-only
  session cannot acquire ownership and closing it does not release the owner's
  held state.
- The target-local `SessionBackend::transfer_native_focus` operation checks
  the expected owner, the named capture tracks and that the replacement has
  sent video from an opened capture and H.264 encoder. It checks the minimum
  negotiated presentation capability; a scene requirement cannot be met by
  video-only. The fixture checks scene resource readiness and decodes video
  before invoking cutover. Sent video is only a node-side prerequisite; the
  caller must check that the endpoint actually presents the expected content.
- Focus and input submission are serialized against the target sink. Transfer
  neutralizes held input before granting ownership to the replacement. Loss
  of the old connection after transfer cannot release the replacement's keys.
  The superseded session can still view but cannot inject input or regain
  authority by reconnecting. If the sink reports release failure, further
  native input on that backend is disabled.
- The failed scene attempt and successful video attempt in the fixture have
  different requirements. The scene attempt keeps the original receiver on
  its last complete revision while a resource is unavailable. The video-only
  attempt expressly permits loss of overlays and placement; it carries no
  accessibility tree, semantic action dispatch or scene-relative input
  transform. Focus transfer is explicit; the fixture has no automatic
  switching policy that would need dwell tuning.

## Remaining acceptance gates

| Requirement | Limiting evidence and recourse |
|---|---|
| Same live application and logical window across representations | The [authenticated app-host publisher](../ozma-protocol/examples/browser-scene/README.md#app-host-publication) now projects live browser scene observations into the C3 registry. Two Chromium contexts publish distinct state; one `WindowRef` survives two API bindings. The publisher does not join that instance to the C2 capture or drive the native and browser receivers. The original C4 fixture still generates scene placement separately from synthetic picture pixels. Verify both real endpoints render the same live workload. |
| Normal Setup/browser handoff | C2 authorizes one control reservation; the fixture operation is called in-process and does not bypass or change Setup admission. Exercise an explicitly reviewed handoff through Setup and use browser-rendered picture and target-observed input as evidence. Existing C2 QEMU results apply to individual Setup sessions. |
| App and hardware input effect | Held keys and buttons are observed in the recording sink. Confirm the equivalent sequence against the live target and verify permanent USB separately on a wired node. Other input services such as legacy HID and VNC are outside this native-session fixture. |
| C0 latency budgets | The fixture stops at decoded pixels and scene commit state and reports probe acknowledgement, not a rendered app response. Gather the C0 30-trial distributions for first usable composited frame, handoff gap and input-to-present on the actual endpoints. |

## Executed evidence

```sh
cargo test --locked --offline -p ozma-session
cargo test --locked --offline -p ozma-node \
  --test quic_session --test scene_reconnect --test webtransport -- --nocapture
```

Session: **24 passed** (18 unit, 6 core-plan). Node: **17 passed** (10 QUIC,
2 scene, 5 WebTransport). In the passing handoff trial, the original scene
commit and decoded 640×480 picture were both observed by **192 ms** after
accepted start; the replacement decoded a 640×480 picture **733 ms** after
its connect started. Both streams supplied payload before cutover, and the
old stream continued afterwards. From cutover through delayed-event rejection
and the replacement's input acknowledgement took **600 ms**. The fixture did
not measure a rendered handoff gap or input-to-present latency; none of these
single-trial durations qualifies a C0 latency budget.

The existing C3 identity and controller native-session/Setup proxy checks
selected by `-k 'runtime or native_session or setup or rebind or legacy'` in
`test_app_identity.py` and `test_node_api_token_proxy.py` reported **14 passed,
394 deselected**.
