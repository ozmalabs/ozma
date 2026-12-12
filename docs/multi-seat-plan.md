# Multi-Seat Single PC — Implementation Plan

The original plan is preserved in the [plan archive](archive/plans/multi-seat-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## P3, D4 — Recover a seat without disturbing its neighbor

Use two named seats with independent displays, input and audio. Persist
assignments by verified identity and incarnation. Record desired assignments
separately from observed device ownership and active child processes.

Hotplug identical peripherals, crash one compositor and revoke one seat. Verify no
input or audio crosses seats, the other session continues and resources return to
the proper owner. Measure recovery time and per-seat CPU and memory. Run X11 and
Wayland separately.
