# ozma-capability-workload

Self-supervising workload backend for process capabilities on conventional
hosts (plan node B4, `docs/controller-capability-migration-plan.md`). Under
OzmaOS, the intended design is to submit workloads to `ozmad` (node O1).
That controller adapter and the joined O1 lifecycle run are not implemented.
The desired/observed trait mirrors `ozmad::workload::WorkloadBackend`.
`Supervisor` is generic over `SupervisorBackend`, which extends that trait
with adoption, fencing, termination, and reporting operations. The native
implementation remains the conventional-host adapter; this seam does not
implement the Ozmad adapter or establish O1/P2 coverage.

Status: development. Linux implementation with native-host tests; macOS
and Windows compile paths report every capability as unsupported and start
nothing.

## Use

```rust
let mut registry = LaunchRegistry::new();
registry.register(
    LaunchSpec::new(digest, "/usr/lib/ozma/audio-worker", "/usr/lib/ozma/audio-worker")
        .arg("/etc/ozma/capabilities/audio.capability.json"),
)?;
let backend = NativeProcessBackend::open(NativeConfig::new("/var/lib/ozma/workloads"), registry)?;
let supervisor = Supervisor::new(host.clone(), backend, SupervisorConfig::default());
let status = supervisor.start(manifest_document).await?;   // adopts or spawns, waits for serve
supervisor.fence_unclaimed().await?;                        // after starting the configured set
supervisor.stop("org.ozma.audio").await?;
let report = supervisor.report();                           // enforcement, persistence, evidence
```

* `NativeProcessBackend` implements `ozma_capability::workload::WorkloadBackend`
  (`capabilities`, `inspect`, `apply`, `prepare_launch`). A workload record
  names only the artifact digest (`manifest.artifact_sha256`); the program,
  arguments, working directory, environment, user and limits come from a
  locally registered `LaunchSpec`, and the SHA-256 of `LaunchSpec::verify`
  is checked before every start.
* `Supervisor` runs one named task (`ozma-workload-<capability>`) per
  capability. `start` returns once the capability serves, or when the
  supervisor gives up (`failed`, `lost`). `status`, `watch`, `history`
  (bounded event log), `workloads`, `spawns`, `detach` (stop supervising,
  leave workers running for the next controller).

## Behaviour

* Launch: cleared environment plus an allowlist (`PATH`, `LANG`, `LC_ALL`,
  `TZ` by default) and fixed values from the spec; the socket and launch
  handle go only into the environment (`OZMA_CAPABILITY_SOCKET`,
  `OZMA_CAPABILITY_LAUNCH_HANDLE`), never argv. Own process group, stdin
  closed, working dir `<state>/run/<capability>` unless the spec names one,
  optional dedicated user (needs a privileged controller; refused
  otherwise).
* Start barrier: the child is held before `exec` until its PID and start
  time are journaled (and it is in its cgroup leaf). If the controller dies
  in between, the child exits without executing.
* Readiness: the host lifecycle (`hello` with the launch handle, register,
  health, serve), raced against the worker's exit. No sleeps.
* Supervision: bounded exit polling and the host's
  connection watch. On exit or socket loss the generation is fenced in the
  host first (outstanding requests resolve `uncertain`, routes answer
  `unavailable`), then the process gets SIGTERM, SIGKILL after
  `stop_grace`, and its exit is confirmed. Only then does a new generation
  start, after exponential backoff with jitter, within `max_restarts` per
  `window` (a generation serving `stable_after` resets the budget). A spent
  budget marks the instance `failed`; a termination that cannot be
  confirmed marks it `lost` and nothing replaces it.
* Single owner: the state dir is locked (`flock`); one JSON record per
  workload under `<state>/workloads/`, written with fsync + rename + dir
  fsync, 0600 in 0700 directories. Records carry PID, start time, boot ID,
  cgroup leaf and the launch handle (cleared when the generation ends).
* Re-adoption after a controller restart: `start` claims the recorded
  worker when PID + start time + boot ID match, it leads its own process
  group and (cgroup mode) sits in its leaf; the host re-admits its
  generation with the recorded handle and the worker must bind again within
  `adopt_timeout`. Otherwise it is fenced and confirmed gone before a new
  generation starts. A PID whose start time differs is never signalled.
* Logs: stdout/stderr appended to `<state>/logs/<capability>.log`;
  copy-and-truncate rotation to `.1`..`.keep` on every poll.

## OzmaOS adapter gap

`WorkloadDesired` currently contains workload ID, revision, artifact digest,
backend kind, enforcement requirements and optional reservation ID. An O1
adapter additionally needs a trusted mapping from that record to the exact
SDK dispatch, instance and generation; stable request IDs and O1 authorization
credentials for exact replay; and an Ozmad endpoint that resolves Prepare
authority from trusted provider state. The current O1 development handler is
test/QEMU-only and its Prepare inputs are supplied out of band. Until those
pieces and the controller adapter lifecycle are joined, this crate only
demonstrates the conventional-host backend. No compatibility fallback is
needed for the unpublished contract.

## Enforcement reported

| Mode | Containment | CPU/memory limits | Artifact check | FS/network isolation |
|---|---|---|---|---|
| cgroup v2, delegated empty base with controllers | best effort (hard only if every spec has a dedicated user) | best effort, same rule | best effort | unsupported |
| cgroup v2, controller's own (populated) cgroup | best effort | unsupported (controllers cannot be enabled) | best effort | unsupported |
| process groups (no usable cgroup, or `CgroupMode::Off`) | best effort | unsupported | best effort | unsupported |
| macOS / Windows | unsupported | unsupported | unsupported | unsupported |

Persistence boundary: journal survives controller restart; workers survive
it when the controller's own service manager leaves them running; nothing
survives a host reboot (boot ID). Evidence: `native-host-tested` on Linux,
none elsewhere.

## Tests

`cargo test -p ozma-capability-workload`: real worker processes
(`ozma-workload-test-worker`, built from `ozma-capability`'s client) over a
real Unix socket in temp dirs, and one Python worker on the sdk-b2 package
(`$OZMA_CAPABILITY_PYTHON` / `$OZMA_CAPABILITY_PYTHON_SRC`, default the
sdk-b2 venv; skipped with a message when absent). The delegated-cgroup
test creates and removes a child of the parent of the test's own cgroup and
is skipped when that is not writable.
