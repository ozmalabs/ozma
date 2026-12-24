# Python-only local media rollback rehearsal

## Scope

`scripts/qualify_media_rollback.py` is a reproducible, same-host rehearsal of
returning a local media service to its prior private SQLite snapshot and
starting a single Python owner again. It uses the actual packaged service
wrapper (`scripts/ozma_media_service.py`), a generated synthetic clip, and an
ephemeral loopback port in a mode-`0700` temporary directory. It makes no live
provider or external network calls, uses no operator or provider secrets, and
never targets a live or production Ozma path.

**This qualifies Python-only local recovery and stop-then-start single-Python
ownership only. It is not Rust cutover sign-off.** In particular, it does not
qualify:

| Covered by this rehearsal | Not covered / still required for Rust cutover |
|---|---|
| Packaged Python media service setup, scan, authenticated health, stop, backup, restore, and restart on one host | Rust media implementation, parity, shadow reads, or Rust host/worker interop |
| One Python media owner process before and after rollback, with a replaced PID | Cross-process or shared-storage fencing epochs, Rust ownership hand-off, or exclusive storage fencing |
| Process-local playback lease from the Python controller being rejected after restart | Rust lease delivery, readable/forged/replayed receipt handling, or cross-replica ownership |
| Private SQLite snapshot restore through `scripts/media_migration_restore.py` to a new path | Clean-host provisioning, physical host failure, or deployed recovery |
| Authenticated viewer progress, grant boundaries, byte-range delivery, and generated-clip byte integrity | Provider-backed cutover, Jellyfin client rollback, provider credential recovery, or live Jellyfin progress writeback |
| Controlled local candidate failure (candidate mutation, corrupt candidate snapshot, rejected candidate start) | A real migration/cutover candidate rollout against production data |

The existing manual cutover gates in `scripts/check_media_cutover.py` remain
manual. This rehearsal is local Python rollback evidence, not a signed
K-media/A4.9/ABI 1.6 contract, formal B1 handoff, G-core, or `R-media.cut`
approval.

## Reproduction

Run from the repository root with `ffmpeg` and `ffprobe` available:

```sh
python3 scripts/qualify_media_rollback.py
```

The script selects an interpreter whose packages survive the packaged
service's isolated `HOME` (or creates a disposable venv under its private
temporary root if needed). It always prints JSON and exits `0` only when every
check and cleanup step passes. To place the private temporary directory under
a specific non-live parent:

```sh
python3 scripts/qualify_media_rollback.py --tmp-parent /tmp/opencode
```

No secrets are passed on the command line or printed in the report. The
generated owner credential stays in the disposable service's mode-`0600`
environment file; login uses the named-user token endpoint; lease tokens remain
in memory. The temporary root and managed service process are removed in a
`finally` block even when a check or injected failure occurs.

Focused regression and injection tests:

```sh
python3 -m pytest -q tests/unit/test_media_rollback.py
```

## What the rehearsal does

1. **Isolated packaged service.** Creates a private temporary root, rejects
   live/production locations and symlink or world-accessible directories,
   runs the packaged `setup`/`scan` commands, and adds a second named viewer
   only inside the disposable users database. No Jellyfin/provider variables
   are configured.
2. **Single Python owner and authenticated progress.** Starts the packaged
   service on `127.0.0.1`, verifies exactly one Python owner process is bound
   to the service environment, verifies authenticated health, selects the
   generated clip's offer, and saves baseline progress (`1200 ms` of
   `3000 ms`) through the authenticated progress route. Unauthenticated and
   second-viewer progress/offer/content requests are denied.
3. **Active writer drain and backup.** Opens an exclusive process-local
   playback owner lease, records a playing event, then stops the packaged
   service and verifies that no managed Python owner remains. The real
   packaged `backup` command creates a mode-`0600` SQLite snapshot; the
   rehearsal checks integrity, baseline progress, active grant, and that the
   source snapshot is not overwritten.
4. **Controlled candidate failure.** Mutates the live candidate index
   (changes progress to `2400 ms` and revokes the baseline grant), verifies
   the candidate state is visible, then forces two local failures: the real
   restore path rejects a deliberately corrupt candidate snapshot without
   leaving a destination, and the packaged service rejects starting against a
   corrupt candidate index without leaving a PID or Python process.
5. **Prior-snapshot restore.** Restores the baseline snapshot to a new private
   path using the real `scripts/media_migration_restore.py` path, verifies the
   restored SQLite integrity, baseline progress, and active grant, and
   atomically rewrites the disposable environment file to the restored index
   while keeping mode `0600`.
6. **Single Python owner after rollback.** Validates and restarts the packaged
   Python service, verifies one new owner PID and no candidate process, and
   confirms healthy authenticated startup.
7. **Boundary and recovery checks.** Verifies the old session/lease is rejected
   with HTTP `404` without token reflection, baseline progress and timestamp
   are restored, a fresh owner lease starts at generation `1`, owner offer
   selection and HTTP `206` byte-range/full-content delivery work with
   unchanged generated-clip bytes, and unauthenticated/second-viewer requests
   remain denied. It then revokes the restored grant through the supported
   `MediaIndex` API and verifies offer/content/progress-write/playback-open
   denial while the saved progress remains readable.

## Latest local result

On 2026-12-24 the isolated rehearsal passed against the packaged Python
service in this worktree:

- generated 3-second H.264/AAC clip, 249,170 bytes;
- baseline/backup/restored progress `1200 ms` of `3000 ms`; candidate mutation
  `2400 ms` discarded;
- backup and restored index integrity `ok`, both mode-`0600`, active grant
  restored;
- corrupt candidate snapshot rejected and corrupt candidate service start
  rejected with no PID/process left;
- one Python owner before and after (`1` each), old PID replaced;
- old playback lease event/read both `404`; fresh lease generation `1`;
- unauthenticated/second-viewer denials, revoked-grant denial, and retained
  progress read all passed;
- generated clip bytes unchanged; cleanup stopped the service, left no
  managed PIDs, and removed the temporary root.

The focused `tests/unit/test_media_rollback.py` suite passed 9 tests, including
negative restore/permission/provider-environment cases and fault injection
after setup, after baseline, and after restart.

## Operational boundary

Keep the original media roots and their storage backup until a separately
reviewed rollback and recovery decision. SQLite snapshots contain catalog,
grant, and progress metadata, not media bytes, artwork, or provider
credentials. Provider credentials must be reauthorized separately, and a
client rollback to Jellyfin still requires the manual export/reconciliation
procedure in `docs/media-migration-operations.md`. This rehearsal does not
rewrite that runbook or promote any manual Rust/provider cutover gate.
