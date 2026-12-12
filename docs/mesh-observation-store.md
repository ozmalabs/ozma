# Distributed observation store for the Ozma mesh

**Status: core architecture proposal.** The [Infrastructure IR](infrastructure-graph-ir-proposal.md)
describes what changed and who owns the relevant resources. The observation
store keeps a distributed time series of those changes and the evidence needed
to query them at different apertures. The mesh represents the store itself:
producers, collectors, spools, replicas, reporting scopes and retention policy
are resources and bindings in its infrastructure graph.

## Storage follows the role

One node can serve multiple roles. Placement policy selects eligible nodes by
capacity, persistence, location, trust and connectivity. Advertised storage
capacity is a capability; retaining a series requires a separate assignment and
authority to receive it. Window lengths and durability below are profile choices.

| Node | Local behavior | Mesh responsibility |
|---|---|---|
| Firmware light | Emit state changes with a boot epoch and sequence when available. Keep a small RAM ring, or keep no observation history. | An upstream observer records what it actually receives. A state read after reconnect can establish the current state, but cannot reconstruct missed transitions. |
| Router | Keep high-detail observations for the last configured window, with a bounded durable spool for the export aperture. | Serve recent local queries where authorized; stream queued observations to the assigned collector and resume after interruption. |
| Collector or reporting node | Store and index assigned observations durably. Retain selected events and build longer-lived rollups. | Serve reporting queries for its scope; optionally replicate or archive according to policy and report what is actually durable. |

## Aperture and significance

Specify aperture independently for **capture, local retention, export, archive
and query**. At each stage select subjects and fields, time resolution,
significance classes, representation, retention, and visibility. A router can
capture detailed link evidence locally, export minute rollups and significant
transitions, and expose only an authorized projection to a reporting client.
More detailed capture does not imply permission to export it. Different
collectors may retain different authorized projections of the same source.

Significance is an explicit, versioned policy: preserve changes in topology,
ownership, operational state, requirement verdicts and relevant thresholds as
events when the capture policy supports them; summarize mundane sample churn.
Allow domain-specific rules such as hysteresis and debounce. Distinguish a
source event from a transition inferred by a collector. Keep application
receipts and authoritative changes separately from disposable metrics; no
telemetry sampling or downsampling rule can discard required authority or
application records.

For a fixed source window, ordering/watermark and policy version, rollups must
be reproducible. Use type-appropriate summaries: counts and sample coverage,
min/max where peaks matter, and mergeable distributions where percentiles are
needed. Keep selected transitions as events rather than averaging them away.
Retain provenance to contributing streams and windows. Mark partial windows
and version corrections for late data; a rollup must never imply detail that
was not collected or retained.

Specify metric type, units, temporality, reset behavior and aggregation rules.
Deduplicate replica streams before aggregation. Bound active series and labels
per scope. Apply visibility and retention policy to derived rollups and indexes
as well as to raw data; dropping raw data does not necessarily erase what it
revealed.

## Write-ahead transfer and recovery

The SDK contract defines logical observation batches and resumable cursors,
independent of local WAL formats, time-series engines and transport. A durable
producer records export-eligible batches in a write-ahead log (WAL) before
advertising them, then sends ordered ranges over an authorized mesh path. A
record has a source and stream ID, producer epoch and sequence, scoped subject
and incarnation, schema and aperture revision, event time if known, and
attributed payload. The collector records ingestion time and clock confidence.
Use producer sequence for per-stream order; a shared wall clock does not
establish total order across sources.

The collector deduplicates by stream, epoch and sequence, commits durably,
then acknowledges the highest contiguous committed position. A lost ack can
cause replay, not double counting. A source may reclaim acknowledged export
entries subject to its local retention policy; acknowledge the configured
durability level explicitly if replica confirmation is required. A WAL is a
transfer/recovery spool, not the long-term reporting store. A RAM-only device
can emit records without implementing a durable WAL; a gateway can journal
what it receives without implying that the source lost nothing.

Bound disk, RAM and transport use. During a partition, retain what the local
aperture and budget allow; reserve capacity for configured significant events
where the profile promises it. If the unacknowledged window overruns, emit a
gap with its range and reason when known, and resume from the next available
position. Distinguish loss before capture, spool overflow, not exported,
expired, redacted, and temporarily unavailable coverage where observable.
Do not block a router's primary function indefinitely on collection. Collector
reassignment needs a recoverable checkpoint or a new explicit coverage boundary.

## Reporting and infrastructure evidence

Expose a common query over authorized series, change events and rollups, whether
served locally or by assigned collectors. Return the effective aperture,
provenance, time bounds, coverage, clock uncertainty and whether more detail is
available. Exact-current and as-of queries must distinguish source/event time
from ingestion time, and `unknown` from a confirmed absence or zero. Report a
coarse substitute only with its effective resolution. A collector can index
infrastructure observations and correlate them to an intent, resource binding
or apply attempt; its existence does not make an observation authoritative or
meet a requirement's freshness or evidence policy.

Record [device state evidence](device-state-evidence.md) as separate command,
observation, and estimate-change events where retained. A confidence change
or a gap can be significant even when the displayed last-known value stays the
same. Reports must not fill unobserved time from a command, stale cache, or
subsequent poll.

Link [temporal intent](temporal-intents.md) records to the intent revision and
occurrence ID. Retain trigger and deadline evidence with its coverage; delayed
ingestion or a capture gap must not silently change a historical guard result.

## First acceptance slice

Add a two-peer router/collector fixture and a simulated firmware source. Verify:

1. The router serves high-detail recent history locally and the collector serves
   the configured rollups and selected transitions after raw data expires.
2. Disconnect, restart, lose an acknowledgement and reconnect. WAL replay is
   idempotent; an overrun produces a visible gap rather than invented coverage.
3. A RAM-only or stateless light resumes with a new epoch or an upstream
   observer's attributed snapshot. The reporting view does not fill the gap.
4. An intent assessment can point to qualifying historical evidence; a query
   over an expired or coarser window reports what cannot be verified today.

Start with a local journal, a durable collector and a replayable batch format.
Choose storage engines after measuring ingestion, constrained-node budgets,
retention and query workloads; none is required on every node.

## S1 and S2 bounded recovery exercise

Replay a scoped event stream into two replicas. Bound each subscriber queue,
retain a snapshot cursor and force a gap by taking one replica offline. Verify
that resume explicitly requests a replacement snapshot when its cursor expires.

Revoke a viewer during catch-up and compare exposed fields with a fresh
authorized query. Interrupt a fenced write and reconcile the receipt before
retry. Track storage growth per observation, replay cost and the time to
converge after compaction.
