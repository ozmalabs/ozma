# Ozma Android Application Plan

The original plan is preserved in the [plan archive](archive/plans/android-app-plan.md). See the
[active Ozma project plan](project-plan.md) for current work packages and release gates.

## P3, N1 — Recover a mobile session across lifecycle changes

Run enrollment and one read-only session on a named Android build. Rotate the
screen, background the app, recreate the activity and change networks. Preserve
the selected target and distinguish presentation restoration from input
authorization.

Test certificate renewal and revocation while suspended. On resume require current
grants, a fresh frame and a single active decoder. Measure first-frame delay, idle
power and background traffic. Qualify microphone, camera and remote control
independently with platform permission changes.
