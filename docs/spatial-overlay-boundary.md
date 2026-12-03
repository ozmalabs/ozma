# Spatial overlay and continuous-effect boundary

`ozma-protocol::scene::SceneReceiver` is the current shared presentation
boundary for spatial overlays. A `SceneCommit` is a complete, ordered image
placement list for one increasing revision; it is not a patch. A valid newer
revision replaces the whole previous list, and an empty list therefore clears
the overlays. The full-display video surface remains independent. Commits can
wait for referenced image resources, and resource IDs/cache lifetime are scoped
to one negotiated connection (a new receiver is created on reconnect).

This is sufficient to model the presentation lifecycle of image overlays, but
not a generic continuous spatial effect or a volume/effect lifecycle. The
protocol has no effect identity, parameters, start/update/stop state, clock or
frame cadence, interpolation, or acknowledgement that an effect has stopped.
The controller's `controller/spatial_runtime.py` similarly builds and dispatches
individual commands (including dry-run previews); it does not own effect state.
Consequently callers must currently drive updates themselves and use an empty
complete scene revision to clear image overlays.

Do not infer device categories from effect semantics here. A future shared
continuous-effect primitive needs explicit ownership and timing semantics, and
must be negotiated across the presentation/IR boundary before a runtime can
reliably implement start/update/stop. This note and its acceptance test describe
the actual current boundary without introducing a competing lifecycle owner.
