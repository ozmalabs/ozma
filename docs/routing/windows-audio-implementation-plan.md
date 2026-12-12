# Windows Audio Implementation Plan

The original plan is preserved in the [plan archive](../archive/plans/routing/windows-audio-implementation-plan.md). See the
[active Ozma project plan](../project-plan.md) for current work packages and release gates.

## P4 — Validate default changes and process identity

Separate endpoint inventory, route preflight, actual stream activation and
receiver playback. Use two render streams with the same application name and one
known test signal. Correlate a stream with its process lifetime and current
endpoint.

Switch the default device, unplug the active endpoint and restart the application.
Require explicit ambiguity handling, no redirection to another instance and
restoration of prior defaults where still owned. Measure dropout, drift, underruns
and cleanup time. Keep driver qualification separate from userspace routing.
