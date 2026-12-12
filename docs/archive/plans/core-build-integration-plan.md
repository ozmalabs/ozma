# Ozma core features: assessment, build and integration plan

**Status:** proposed execution plan for a follow-on session. “Core features” here
means the Ozma Fabric end to end. **Ozma Core** is the portable node runtime
within that fabric and has its own work package below. See the [architecture
overview](../../architecture.md) and the parallel [network build plan](network-build-integration-plan.md).

## Assessment

| Core feature | What to build on | Integration gap |
|---|---|---|
| **Resource Graph** | The controller has devices, ports, links, pipelines, constraint checks and information quality. [Routing implementation](../../routing/implementation.md) | Resolve catalog claims, per-instance identity, runtime observations and ownership without assuming a single authoritative graph replica. |
| **Intent, planning and authority** | Setup checks feasibility; nodes already admit sessions and evaluate local permissions/consent. [Setup flow](../../gui-configuration-alpha.md), [node admission](../../../ozma-node/src/backend.rs#L665) | Setup's session request does not carry the chosen route. Join feasibility to admission and effective-session feedback through one traceable plan. |
| **Application and state** | App definitions and logical windows already have stable IDs; audio Plumbs already persist apart from backing objects. [App model](../../apps-architecture.md), [Plumbs](../../routing/audio.md#1-persistent-logical-endpoints-plumbs) | Distinguish definition, running instance, window and each presentation binding. Qualify continuity with two instances and with an endpoint replacement. |
| **Presentation and interaction** | Native video, scenes, reference compositing, and session control/release are implemented in existing paths. [Remote scenes](../../remote-scene-integration.md#current-implementation), [session runtime](../../../ozma-session/src/lib.rs) | Exercise a real scene/video handoff and enforce focus ownership separately. A lifecycle Ready state does not prove usable picture or input. |
| **Device Platform** | The draft Device Specification covers whole devices; Device IR packages and executes bounded behaviour over supported host bindings. [Device catalog](../../routing/device-database.md), [Device IR](device-ir-build-plan.md) | Join model claims, discovered capabilities and verified providers. The portable firmware [Ozma Core/HAL](../../device-platform-service-coverage.md) has separate MCU acceptance gaps. |
| **Peer operation** | A two-node encrypted dataplane is documented; target-local admission already exists. [Mesh evidence](../../phase4-mesh-live-report.md) | Demonstrate new permitted work while the coordinator and Connect are unreachable. Define where authority lives and what expires during a partition. |

## Release milestones and dependency order

**Core alpha:** From normal Setup, request a typed outcome, review the chosen
plan, obtain target-local admission, and see effective picture and input plus
any unmet requirement. Start with the Python controller and a Rust node. A
fixed Rust controller cutover, new protocol adapters, natural-language
interpretation, general runtime migration, and Network IR writes are not
dependencies.

**Fabric milestone:** Continue the same stateful app window on another
endpoint, with a scene/native path on one and video on the other where the
required interaction contract is preserved. Keep the app host fixed; update
presentation and input independently. Prove that a failed preparation leaves
the prior presentation usable. Then repeat with previously paired peers while
the coordinator and Connect are unavailable.

**Dependency order:** **C0 → C1 → C2**. After C1, the **C3** (application
identity) and **C5a** (device capability projection) agents can work in parallel
with C2. **C4** integrates C2 and C3. **C6** follows C4. **C5b** (portable
runtime proof) follows C5a and has its own target gate; it is independent of
the core alpha. Network phases N1–N3 may run in parallel once both contract
owners agree on shared IDs and evidence semantics. C0 owns any dependency
changes discovered during baseline work. **C7** publishes the verified core
release, SDK, and documentation after the applicable core fix and release gates
pass; it does not wait for unrelated provider or firmware qualification.

## Agent work packages

### C0 — Baseline and fixture selection

**Owner:** integration lead. Map the normal Setup/KVMA session path, the
current controller→node protocol, App and Display IR, session policy and
focus, and the available host and hardware fixtures. Select one known-good
source/target pair for alpha, one stateful app with visible changing state,
and two supported presentation endpoints. Use a pre-existing controller,
native/VM/desktop fixtures where the feature supports them, and a hardware
node when claiming permanent USB evidence.

**Exit:** record exact versions and entry points, baseline commands for
controller routing and Setup, Rust session/transport, display, and Device IR;
capture a successful picture/input probe or mark the environment blocked.
Distinguish simulator, documented live, and newly verified live evidence.
Choose target hardware and latency budgets before handing off C4 or C5b; an
unavailable device blocks only the corresponding live claim.

### C1 — Identity, plan and feedback contracts

See the [experimental contract and fixture handoff](../../core-plan-contract-c1.md).

**Owner:** contract agent. Define the minimal identities and references used
by the fixture: resource and connector/port, app definition and instance,
logical window, presentation binding, interaction endpoint. Define an
inspectable plan tied to a request ID, observed revision/freshness, scope,
required capabilities and grants, ordered alternatives, and validity period.
Use [Aperture](../../aperture-policy.md) for capability/policy limits where applicable.
Keep desired facts, observation provenance, and effective state distinct.
Agree with N1 on shared references and evidence terminology without making
either workstream import the other's implementation. Put new stable wire
contracts in the SDK after exercising them; preserve existing negotiated
clients and `controller_compat.rs` during rollout.

**Exit:** shared fixtures cover partial and stale observations, ambiguous
model match, one connector with multiple directional ports, two instances of
one app, view-only versus control, unsupported required capability, and
acknowledged versus verified outcomes. A residual names the requirement,
limiting authority/constraint or missing evidence, and possible recourse.

### C2 — Setup to active KVMA session

**Owner:** controller/node integration agent. Make Setup carry an accepted
plan into admission on the existing session path rather than reconstructing
an unrelated request. Revalidate target bindings, authority, expiry and
capacity; constrain fallback to the approved requirements and scope. Reuse
node-local consent, lifecycle and existing data paths. Trace requested,
selected, admitted and effective outcomes; distinguish approved, activated
and verified operation. Keep legacy session callers working during rollout.

**Exit:** the normal Setup path produces live picture and, for an approved
control session, real input on the selected target. Preview provides no input
grant. A stale plan or changed target is rejected or returned for replanning;
denial or failure reports a residual. Repeated requests and partial failure
do not leak a session or a reservation. Hardware KVMA switching does not
detach or re-enumerate USB. Record that assertion as hardware-unverified if
the acceptance environment is virtual.

### C3 — Application instance and binding identity

**Owner:** application/display agent. Extend the existing Application Graph
and registry along the selected fixture's normal entry points. Keep existing
app/window definitions readable; scope live placement to an instance or
presentation binding as appropriate. Define how saved app-level placement is
interpreted for legacy callers and who owns it after migration. The app host
owns app state; different endpoint bindings must not duplicate the runtime.
Reuse Plumbs as the precedent for durable logical identity and transient
backing objects; avoid changing the audio model to implement this phase.

**Exit:** two independent runtime instances of the same definition do not
overwrite each other's state or placement. One instance can keep the same
window ID through display rebinding and reconnect. Existing saved definitions
and default-window callers still work.

### C4 — Presentation and input handoff

**Incremental evidence:** [native presentation and focus handoff fixture](../../core-c4-handoff.md).

**Owner:** session/presentation agent. Use the existing native scene and video
paths for one live workload. Choose presentation representation, transform
placement and interaction authority separately. Prepare the replacement before
cutover and retain the prior presentation if preparation fails. Reuse the
session release path and make the target reject input from an obsolete focus
generation or equivalent owner binding. Declare any lost accessibility or
semantic actions; reject fallbacks that break hard requirements. Add dwell or
equivalent stability rules if the measured workload would otherwise flap.

**Exit:** same live app state and window continue at the second endpoint;
view-only mirroring leaves focus unchanged. After authorised transfer, the
previous endpoint cannot deliver input, including delayed events, and held
keys/buttons are released. Test denied consent, missing scene resources,
preparation failure and reconnect. Record first usable frame, handoff gap,
and input-to-present latency against the C0 budget; report where measurements
stop (encoded frame, rendered frame or physical display).

### C5a — Device Specification to verified graph capability

**Owner:** device integration agent. Demonstrate model → instance → provider
→ graph on a standard keyboard or mouse and on a compound device such as a
dock. Preserve model evidence at the applicable resolution, observed
connections, and unknown internals. Standard class drivers remain valid
providers; Device IR is optional. Add one already-supported Device IR
peripheral through its normal artifact/runtime path to verify that executable
capabilities can be published with provider, bindings and provenance.

**Exit:** an ambiguous model match never supplies unverified functionality;
two units of one model remain independently addressable. Compound ports
retain parent/connector identity. A catalog claim alone does not confer
control. A missing, unsupported or unauthorised provider produces a residual
instead of an advertised executable capability.

### C5b — Portable Ozma Core and target HAL proof

**Owner:** firmware/HAL agent. Coordinate with the [Device IR execution
plan](device-ir-esphome-execution-plan.md) to avoid duplicating target build,
programming or artifact work. Qualify one named board, one small portable Core
profile, one HAL binding, and one portable feature module already provable on
the host. Start with the reference contract and conformance fixture; only
claim board support after running on that board. Capture explicit build
inputs, target limits and package compatibility.

**Exit:** same portable description produces conformant observable behaviour
on the host and the named board through their own bindings. Missing HAL
capability, incompatible artifact and denied operation are distinguishable.
Track real board/programming/recovery separately if hardware is unavailable.

**Evidence:** [C5b host conformance and remaining board gates](../../core-c5b-portable-conformance.md).

### C6 — Scoped peer authority and offline operation

**Incremental evidence:** [isolated mesh admission, handoff and link-cut fixture](../../core-c6-offline.md).

**Owner:** mesh/session agent. Use the existing peer dataplane, retained local
identity and endpoint-owned policy. Specify cached discovery/grant scope and
expiry, which actions require fresh consent, and where the single input
writer is arbitrated. Test new session admission as well as handoff; an
already-open socket alone does not demonstrate offline operation. No global
graph replication protocol is needed for this milestone.

**Exit:** two previously paired peers can establish a new permitted session
and perform an authorised handoff with the coordinator and Connect
unreachable. Expired, unknown or insufficient authority yields a residual.
A partition does not produce two input owners or leave held input behind;
where arbitration cannot be satisfied, control pauses. Document what happens
on reconnect and what cached observations are replaced.

### C7 — Release the SDK and update ozma.sh and ozma.dev

**Owner:** release and website agent. Start after the core fix is merged and
the intended release scope has verified acceptance evidence. Record the
runtime release commit and the features it qualifies. Label remaining work as
preview or proposed, including Network IR or firmware capabilities that have
not met their own gates.

1. **Release and pin the SDK.** In `ozmalabs/ozma-sdk`, publish the versioned
   contract, generated bindings, conformance fixtures, and migration notes
   required by the runtime release. Run SDK conformance, compatibility and
   generation checks. Tag the passing revision, update the runtime `sdk/`
   pin, and rerun the relevant runtime checks against that pin. Record the
   exact runtime commit and SDK tag in the website release notes.
2. **Update both public sites.** The deployment checkout is `~/ozmadev/website`
   (`ozmalabs/website`); it has a local `.env` for deployment credentials.
   Use credentials only through the documented deployment tooling when needed;
   keep them out of diffs, logs, and release evidence. Isolate release changes
   from unrelated work in that checkout before using any script that stages
   files. Confirm the current Cloudflare hostname-to-project routing before
   editing or deploying; the checked-in worker explicitly maps the `ozma.dev`
   root to the SDK portal, and the `ozma.sh` mapping must be checked against
   the active deployment configuration. **`ozma.sh/` is the main Ozma Fabric
   website**: serve the Fabric landing page there and update its release and
   getting-started links for the qualified runtime. **`connect.ozma.sh` is
   the separate Ozma Connect site**: link to it from Fabric and verify its
   routing independently so the apex release does not change the Connect
   destination. Update **ozma.dev**
   SDK version, API/schema references, examples, migration notes, and public
   documentation links. Publish the architecture and diagram views with clear
   status for implemented versus proposed features. Keep canonical contracts
   in the SDK and link or render them from the released revision.
3. **Build, preview, deploy, verify.** Follow the website repository's README
   and existing deployment workflow. Check both hostname routes in a preview,
   validate links, and review generated changes. The checked-in website
   documents Cloudflare deployment on default-branch push; verify the active
   projects use that workflow before release. After authorised deployment,
   verify both live roots, the Connect link and distinct hostname, public
   documentation and diagram links, SDK version and release links, and any
   install/download links exposed by the release.

**Exit:** record website deploy revisions, live URLs and check results for
both domains, the runtime commit and SDK tag, and the previous known-good
website revision for rollback. A deployed site pointing at an unqualified or
unreleased SDK does not pass. If a route or deployment permission cannot be
verified, report that domain as blocked rather than marking publication done.

**Preflight (2026-12-03): PARTIAL.** At website revision `b52af6bf`, public
`ozma.dev/` and `/sdk/` served the SDK portal and `/sdk/ir/` served the IR
guide. The portal referenced `v0.1.0-dev.6`; `/docs/`, `/install`, and
`/download` returned `404`. `ozma.sh` had no apex A, AAAA, or CNAME response
and `www.ozma.sh` returned `NXDOMAIN`. A local Worker preview served the lab
home at `ozma.sh/` and the product page at `/product/`; add the Fabric apex
mapping and verify the active Cloudflare bindings, including the distinct
Connect hostname, before publication. Use a
tracked-only preview and stage explicit release paths: the website's
`deploy.sh --dry-run` still runs `git add -A` and may rebuild `papers/`.

**Routing preparation:** website commit `28053ef` on
`core/website-integration` routes the exact `ozma.sh` hostname to the existing
Fabric landing page, links to `connect.ozma.sh`, and preserves the `ozma.dev`
SDK and lab routes. Local hostname checks passed. This commit has not been
deployed; DNS/Cloudflare binding and release content remain C7 gates.

## Handoff and merge rules

Give each execution agent this file, its phase ID, the approved fixtures or lab
scope, and the pinned base revision. Use separate worktrees for parallel
packages. C1 owns shared contracts; C2 owns Setup/session wiring; C3 owns
app/window identity; C4 owns handoff integration; C5 owns device/runtime
proofs; C6 owns the offline peer integration; C7 owns public release
coordination. Send contract changes through
the integration lead rather than forking shared types. Return the diff or
commit, commands/results, exact versions and fixtures, residuals, and a
**PASS / PARTIAL / BLOCKED** verdict per exit criterion. Do not promote an
implementation milestone on simulated evidence when its exit requires live
behaviour.
