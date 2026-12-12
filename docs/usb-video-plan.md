# Video over USB: virtual display sink, UVC camera, and raw Ozma link

The original plan is preserved in the [plan archive](archive/plans/usb-video-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## P3–P4 — Measure each USB presentation mode separately

Test the virtual display sink, UVC camera and raw link as three independent
profiles. Use a timestamped frame sequence and record negotiated geometry, format,
bus speed and actual receiver presentation. Preserve permanent hardware-node
attachment during focus changes.

Exercise unsupported formats, constrained bandwidth, suspend and reconnect on a
disposable fixture. Require bounded buffering, visible frame loss and release of
stale endpoints. Record frame age, copies per frame, dropped frames and CPU before
prioritizing zero-copy work.
