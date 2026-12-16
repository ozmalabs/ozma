# ozma-capability-workload

Self-supervising workload backend for process capabilities on conventional
hosts (plan node B4, `docs/controller-capability-migration-plan.md`). Under
OzmaOS, the intended design is to submit workloads to `ozmad` (node O1).
A candidate transport-backed O1 `WorkloadBackend` now exists, but it is not
integrated with `Supervisor` and the joined O1 lifecycle run is not complete.
The desired/observed trait mirrors `ozmad::workload::WorkloadBackend`.
`Supervisor` is generic over `ProcessSupervisorBackend`, which extends that trait
with adoption, fencing, termination, and reporting operations. The native
implementation remains the conventional-host adapter. The O1 candidate and
its test evidence do not establish joined O1/P2 coverage.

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

## Candidate Ozmad O1 adapter

On Linux, `OzmadWorkloadBackend` sends the O1 schema-v3 framed request to a
configured local socket and authenticates its peer. The OzmaOS development
runtime listens at `/run/ozma/capability-control.sock`; its current handler
denies all requests after forwarding them through the existing broker owner
queue (capacity 16). This exercises transport and owner-thread serialization,
not lifecycle effects. Other Unix targets reject
the request because this peer check is not implemented there. A trusted caller
registers an `OzmadWorkloadBinding` that preserves qualified principal, instance, session,
dispatch, generation, manifest digest, artifact digest and O1 authorization
provider as separate values. The wire payload contains only the dispatch
selector; Ozmad resolves all authority from its durable dispatch record.
`O1ControlGrantSource` supplies the distinct `ozc1_` credential and must return
the same token for a stable request ID after an uncertain reply. `pg1_`
provider-effect grants are not accepted by this adapter.

Prepare/start/stop request IDs are deterministic over the exact dispatch,
workload, generation, revision and operation. Cancel and revoke use stable IDs
scoped to the dispatch and generation. Cancel reaches O1 and succeeds only
after the backend confirms fence and drain release. The adapter caches each control
credential for exact in-process replay, zeroizes it on drop, verifies the O1
response request ID/schema, and checks dispatch/workload/revision/generation
binding in observations. It maps controller revisions locally without
confusing them with Ozmad's independent workload revision. A
`recovery_required` observation maps to `Lost` and cannot trigger a replacement.
Stop succeeds only when O1 reports fence and drain released. Until the
production endpoint reports trusted enforcement, the adapter declares all
isolation capabilities unsupported. The caller must explicitly refresh those
declarations through an authenticated O1 `capabilities` request before hard
requirements can pass.
`prepare_launch` drops the controller's launch secret because Ozmad must mint
and deliver its own.

This is a backend candidate only. OzmaOS main now has a root-owned O1 grant
registry and verifier substrate (`c1ab509`): it stores token hashes, validates
the trusted issuer/provider and dispatch-bound claims, and applies boot-epoch,
expiry and revocation checks. Commit `b6e1454` makes issuance require a verified
controller context built from opaque peer credentials captured from the
accepted Unix socket. These changes provide trusted primitives. The production
O1 listener remains deny-all; the feature-gated P2 endpoint below uses a
synthetic fixture authorizer and lease backend. No production grant issuer is
connected to the adapter's `O1ControlGrantSource`.

The adapter's local state path is owner-checked and single-writer. It stores
only dispatch bindings and applied revisions in a bounded, checksummed,
atomic journal; it never stores O1 bearer credentials. Reopening restores the
mapping needed to send Reconcile, while the source must still recover the same
credential for exact replay. The journal is bounded and no terminal-binding
compaction path exists yet, so it eventually refuses additional bindings.

Production composition still needs an authenticated resolver, lifecycle
effect receipts around production checks and effects, and durable
controller-to-Ozmad dispatch/state transfer.
An issuance reply lost after durable insertion cannot recover the original
bearer token from its stored hash; revocation has no authenticated caller
service, and bounded grant/revocation journals have no compaction policy. Actual
same-owner restart adoption and controller state mapping also remain open.
The current `ProcessSupervisorBackend` is deliberately limited to process
ownership, including PID, signal, reaping and process-group operations. It is
used by the conventional-host `Supervisor`; `OzmadWorkloadBackend` does not
implement it.

The source review found additional joined-run blockers in both trees:

* B1 `Supervisor::spawn_new` admits a generation through the controller
  `Host`, obtains its local `LaunchSecret`, starts the backend, then waits for
  that same `Host` to observe hello/register/health/serve. Ozmad must mint and
  deliver its own launch handle; `prepare_launch` discards the controller
  secret. There is no authenticated connection that joins Ozmad readiness to
  the B1 host readiness ticket.
* The O1 wire payload selects only a dispatch. That is intentional. The
  controller now has a single-writer local journal for per-workload dispatch
  bindings and applied revisions, so it can reopen that mapping and issue
  Reconcile after its own restart. This is not supervisor state transfer or
  same-owner workload adoption. Its credential source is still an interface
  with no wired production implementation. OzmaOS supplies a root-owned
  issuer/verifier registry substrate and fd-derived authenticated peer context,
  but no issuance transport or owner-loop composition.
* OzmaOS has a production O1 listener forwarded through the existing owner
  queue; its production handler remains deny-all. A separate QEMU-feature
  endpoint exercises the O1 protocol, fixture authorizer, receipt journal and
  synthetic lease effects. Production still lacks a resolver joining verified
  authority to dispatch and lifecycle effects. Lost issuance replies,
  authenticated revocation, and grant/revocation journal compaction also need
  explicit service policies.

The opt-in cross-process adapter test passed against the QEMU-feature endpoint.
It exercised actual O1 framing and authorization, Prepare with a committed but
lost reply, exact receipt replay after adapter reopen, Start/Observe, Reconcile,
signed fixture Revoke, Cancel, and fence-and-drain Stop/Observe. The endpoint
audit recorded one dropped Prepare reply, one replay, one committed start
effect, one launch-handle delivery, one fence, and zero live owners after
cleanup. It uses a synthetic VM lease without verifying an artifact, spawning
a worker, or exposing readiness; same-owner endpoint restart adoption is
explicitly unsupported. The test also does not join the controller
`Supervisor` or its readiness host. Joined P2 remains unpassed until those paths
are integrated and evidenced.

Run the cross-process check by building the endpoint in the OzmaOS workspace
with `cargo build -p ozmad --features qemu-smoke --bin o1-p2-dev-endpoint`, then
running `OZMA_O1_DEV_ENDPOINT_BIN=/absolute/path/to/o1-p2-dev-endpoint
OZMA_O1_DEV_EVIDENCE_PATH=/absolute/path/to/o1-p2-dev-endpoint-audit.json cargo
test -p ozma-capability-workload --test ozmad_o1_dev_endpoint -- --ignored
--nocapture` in this controller workspace. The retained audit from the passing
run is `ozma-capability-workload/evidence/o1-p2-dev-endpoint-audit.json`.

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
authority from trusted provider state. The QEMU-feature O1 endpoint exercises
the adapter against a synthetic authorization and lease fixture; Prepare
inputs remain supplied out of band. Production grant issuance, trusted
dispatch-to-workload state transfer, worker readiness and Supervisor
integration are still open. No compatibility fallback is needed for the
unpublished contract.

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
