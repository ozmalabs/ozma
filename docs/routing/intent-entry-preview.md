# Setup intent preview

## Ozma Inference on the local CPU

Initialize the pinned SDK (`git submodule update --init sdk`) before building
`controller/ui`. Vite and TypeScript resolve `@ozma/sdk/inference-web` from
the pinned source; `npm ci` in the UI supplies the runtime. No SDK build or
separate SDK dependency install is needed. See the
[provider contract](../../sdk/docs/inference-web.md).

Setup uses the SDK's standalone local mode. MiniLM requests normalized
384-value embeddings and GLiNER requests positional classification scores in
a dedicated worker. The SDK owns session creation, WASM execution, serialization
and result checks. Its `webModelPack` handles optional downloads, integrity,
cache storage and automatic trials. Setup supplies the model policy (4 GiB
reported device memory, four logical CPUs, one warm-up, three timed probes,
200 ms maximum mean), tokenization, user choice, label handling and routing
policy. The SDK has a separate mesh
dispatch interface; Setup sends no inference requests to a mesh or controller.
Graph-only inference v1 continues to prohibit model calls.

## Optional GLiNER compact experiment

Open **Setup → Describe what you want to do → Local preview model** and
choose `ozma-gliner-compact.zip` on localhost or HTTPS, or explicitly download
the pack from the same controller if it has been staged. Both paths accept
only the pinned 78,320,237-byte archive, SHA-256
`fa4e36846cba990a9e4844322c2885630d75ea545b8061a27040b631e7c2edc3`.
The worker checks the entire ZIP before unpacking. It loads the tokenizer and
ONNX model locally and uses the packaged single-threaded WASM runtime. Choose
**Bundled MiniLM** or leave Setup to release the worker. A failed import
returns to the default provider. **Save in this browser** is opt-in. It stores
only the verified pack in origin-wide Cache Storage and remembers the provider
in local storage. Other users of the same browser profile share this preference.
The browser may evict the pack. **Remove saved pack** clears its cache and resets
selection to Automatic. An unsaved pack is discarded when switching away.

Automatic never downloads. With no saved pack it uses MiniLM. For a saved pack
it first requires reported device memory of at least 4 GiB and four logical
processors. These are coarse browser hints, not measures of free resources.
It verifies the archive, warms up on a fixed synthetic request and times three
more classifications. A mean over 200 ms falls back to MiniLM. This provisional
threshold is an engineering choice for live preview; manual selection overrides
the performance heuristic. Hardware information and timings stay local.

Build instructions are in [the experiment](../../scripts/intent_cpu/README.md);
different export toolchains can change bytes and require a reviewed pin update.

The standalone compact provider previews one exact named node and one of the
four live profiles. Input suggestions require a narrow positive command such
as “Send keyboard to Atlas”. Benchmark accuracy results do not apply to this
browser adapter.

### Optional Ocelot browser build

For local evaluation, prefix the production build below with
`OZMA_OCELOT_WASM_DIR=/absolute/path/to/ocelot/runners/wasm/pkg`.
Vite checks the JS and WASM hashes before emitting them into `vendor/ocelot`.
The default build omits these artifacts. Confirm redistribution rights before
shipping any build containing Ocelot; the local package declares no license.

For “Watch Atlas while controlling Vega”, the host binds exact names and
simple positive English phrases. GLiNER, if active, can classify a few additional
view-only phrases such as “Let me glance at Atlas”. The Ocelot WASM engine loads
four productions into a disposable graph and checks each proposed edge using
catalogue, stream, video source and HID sink evidence. The preview lists two to
four distinct named computers and their profiles together, or abstains entirely.
Missing ports, ambiguous names, repeated devices, unsupported clauses and
missing runtime data can all cause abstention. This is a snapshot of the
inventory loaded by Setup; it does not test permissions or route feasibility.
The graph is freed after each request. No live routes or selections are changed.
Run the browser probe against both builds. With Ocelot enabled it also checks
mixed GLiNER/grammar interpretation, reversed roles and rejection of partial
proposals while the browser is offline after initial page load.

### Directed stream requests (Ocelot build)

Try “Send video from Atlas to Lounge TV, route audio from Atlas to Headphones
and send input from Desk Keyboard to Vega” or “Send video from Atlas to Lounge
TV and keep audio unchanged”. Use `send`, `move` or `route`, followed by
`video`, `audio` or `input`, then `from NAME to NAME`. Short forms include
“Laptop on Left Monitor”, “Work PC sound through Speakers” and “Show Work PC
on Living Room TV with sound through Headphones”. Only the last form inherits
the preceding video source for audio within that same request. No previous
turn or selected computer supplies an implicit input target. See the
[request study and regression cases](../../scripts/intent_cpu/research.md).
Each video source and display can occur once, with up to five clauses per
initial request. Audio and input each allow one connection. Keep instructions
are recorded as requested constraints. They
do not resolve the active route or guarantee that a later operation preserves it.

The parser binds exact device names. Ocelot checks a directed edge per medium
using exactly one matching source and sink port. Missing, ambiguous and
conflicting endpoints discard the whole preview. These clauses use grammar
only; no neural prediction can grant an input connection. Device names with
clause separators are outside the supported syntax.

**Check stream paths** explicitly sends one read-only request per proposed
change to `/api/v1/routing/feasibility`, with only source ID, destination ID
and profile name. Video checks `observe`, HID checks `control` and audio checks
`fidelity_audio` because audio is optional in `observe`. This tests the strict
lossless audio profile; a negative answer may still allow other audio profiles.
The controller response must echo all three fields and include a boolean for
the requested medium. Results are independent snapshots, not a combined plan,
access decision, reservation or activation. Changing the preview discards them.

### Classifying broader requests

Setup classifies the main request locally before proposing any route. The
classification is separate from the controller intent catalog. It describes
each recognized part and distinguishes concurrent tasks, ordered steps,
conditions and alternatives. For example, “Restart Atlas then control Vega”
shows power management and routing in sequence. “Watch Atlas and record the
session” identifies both operations and withholds the partial watch proposal.
Questions, automation, diagnostics, access, files, applications, configuration,
planning, writing, programming and calculation can be identified without
executing them. Unknown requests can remain unclassified.

`taskClassifier.ts` uses English wording rules. In bundled mode, uncertain
phrases of at least three words in requests with at most four parts also use
MiniLM similarity against fixed local examples. The provisional threshold is
0.48 cosine with a 0.06 lead over the next category. An estimated task alone
cannot authorize a routing proposal. Fixed example embeddings are cached in
memory. When GLiNER compact is active, the general classifier uses wording
only to avoid loading another model. The optional pack retains its routing
role. At most eight parts are displayed. This is a finite set of labels;
it cannot answer arbitrary questions, schedule work or run applications.

`taskPlan.ts` maps each part to a capability. Setup displays numbered steps
and prerequisites for mixed requests. “List computers and calculate 7 × 3
then list displays” has two independent steps followed by a step depending
on both. Explicit sequence markers and a limited set of reference phrases
such as “its” provide dependency hints. Conditions, alternatives and requests
over the eight-part limit do not produce local results. This is an English
heuristic, not a general-purpose workflow executor.

`operations.ts` searches for a unique smallest graph of local operations
that supplies a goal's typed inputs. Each operation
declares its effect and required permissions. Only permitted local operations
can participate. The search is bounded to eight operations and 64 pending
paths per level. Results last for one request. Try “List computers in this room
then count them then multiply the result by 2”. “List computers then multiply
the count by 4” also uses the count operation. Two preceding lists require
clarification. Failed steps, including division by zero, block dependants.
Each semantic type has one provider per plan. Distinct roles, such as source
and destination, use separate types. Shared providers run once. Cycles and
ambiguous joins yield no result. Both new and retained stream proposals join
current source and sink bindings with a required catalogue profile before
Ocelot validates the edge. The composer cannot activate a route or grant input.

### Durable work boundary

`ozma.intent.read/1` is the shared JSON proposal format for read dependencies.
Setup's `readGraph.ts` serializes shared nodes once, with the goal last. Each
step specifies a capability, version, resource, output type, ordered input
indices, `effect: "read"` and `maxAgeMs`. The controller's `intent_graph.py`
accepts up to 64 steps and 64 KiB, only backward references and a single
connected goal. It checks each input type against the host registry. The host
supplies the authenticated tenant and principal separately. The validator
rejects extra fields, duplicate keys and unregistered capability bindings.

On explicit comparison, Setup builds a collection of status reads. Each
opted-in application set is part of the exact capability name, for example
`status.apps:blender,krita`. Setup sends the graph as JSON to
`POST /api/v1/intent/validate` before issuing individual status GETs. A failed
validation, including an older controller without this endpoint, stops the
comparison. Upgrade the controller and UI together. No prompt, alias, location,
activity name or personal declaration is included in the graph.

Setup fetches `GET /api/v1/intent/capabilities` on each explicit comparison,
including retries. Typing does not request the catalogue. The catalogue lists visible node resources, supported
application check names and the collection contract. Application names describe
which checks can be requested; they do not report installation or host consent.
The browser matches output types to trusted local read adapters. A missing or
ambiguous provider, unavailable candidate, unsupported opted-in app or invalid
input count stops the entire comparison before graph validation. Deselect the
optional check to use personal declarations alone. The browser limits result
lifetime to the shorter of its own evidence limit and the advertised maximum.
Catalogue entries cannot supply executable code or network destinations.

The controller describes each observation by key, wire unit, source, consent,
maximum sample age and supported uses (`Lt`, `Gte`, `Eq`, `min`, `max`).
Setup derives the required uses from filters, preferences, ranking and priority
rules. It finds the smallest set of compatible providers per resource. For
example, ranking by latency requires a controller TCP median in milliseconds
with `min` support. An incompatible unused metric does not block the request.
Personal declarations do not require remote providers. Executable observations
require the explicit app option. An advertised capability never proves a
measurement exists; the evaluator still checks returned evidence and age.

The general resolver accepts different entity and output types. The production
comparison adapter understands `status.v1` and `desktop.v1` for nodes. Other providers
need trusted decoders. Deploy the descriptor-aware UI and controller together:
comparisons stop when the catalogue lacks the required fact descriptions.
Both endpoints require a named JWT with read scope and use current node-use
permissions. Validation accepts one to eight distinct node results joined by a
single collection. It returns schema, validity and step count. It neither
contacts nodes nor issues a grant or queues work. Status requests independently
check access again. The browser test exercises the controller validator with
fixture inventory; controller tests cover the authenticated HTTP endpoints.

For up to twelve requested facts, the resolver considers each advertised
provider once, retaining the lowest read count for each subset of facts. A tie
for the complete set stops the comparison. The current controller advertises a
combined status read, so normal comparisons use one request per node. When a
catalogue separates executable evidence, the graph joins a status read and an
opted-in `desktop.apps` read (`projection=apps`) for the same node. Only the
app list goes to the latter provider. A mismatched ID, overlapping projection
or unrequested app stops evaluation. Independent reads run concurrently in
the browser; shared graph steps reuse the same pending result. This does not
submit work to OzmaQueue.

`match_approval` compares a validated proposal with the frozen host review and
separately issued records in step order. Changed inputs or application scope
require new review. Approval lifetime is capped by the requested age. Providers
must independently verify the age of the underlying observations. The host
then constructs `ReadPlan` with the last record's UUID as its goal.

`registry` indexes trusted operations by output type. `resolvePlan` builds a
dependency graph without running handlers. `compose` evaluates only synchronous
local operations. Interactive previews and their short-lived observations stay
in the browser. There is no durable dispatch from typing or clicking Compare.

For an operator-hosted worker, `controller/intent_queue.py` adapts approved
read steps to the SDK's OzmaQueue and OzmaQueueActions. Use a dedicated local
queue database. The operator supplies an immutable approved-step lookup, live
permission check, prerequisite evidence lookup, and an idempotent read handler
per binding. These callbacks must be synchronous and must not write to the queue
database during admission. Route IDs and step UUIDs are host-issued. The action
payload is the step UUID; route metadata, expiry and receipts persist in SQLite.
Never pass prompts, browser-generated handlers or credentials to the queue.

The host calls `submit(step)`, `admit()` and `execute(step)` separately. A
finished receipt alone cannot release dependants. The host must observe a fresh
result. An uncertain outcome requires reconciliation through the SDK. No worker,
recurring schedule, HTTP submission route or broker is enabled by this adapter.

For a multi-step read, construct `ReadPlan` from a host-approved goal UUID,
one to 64 immutable `ApprovedRead` records and a `Binding` → `ReadProvider`
registry. All steps must contribute to the same goal and belong to one tenant
and principal. The host must restore only currently authorized route bindings
on restart. Use globally unique step IDs and preserve them across retries.

`submit_ready()` offers independent reads together using the SDK's SQLite
outbox transaction. The returned IDs are offers, not delivery confirmations.
For each provider, the host calls `plan.route(step).admit()` and executes the
**returned** action ID after mapping it to an approved step. Re-evaluate after
observations change. `complete()` checks the full chain of fresh evidence.
An empty offer list can also mean waiting for evidence or reconciliation.
An admitted action is never reissued to refresh expired data; a fresh read
requires a new approved identity. No browser plan is accepted as approval.

The pinned SDK includes OzmaQueue. From the repository root, run
`git submodule update --init sdk`, then
`PYTHONPATH="$PWD/sdk/python" python -m pytest tests/unit/controller/test_intent_queue.py`.
The integration suite skips when OzmaQueue is absent from the Python path.

Local operations cover counting and listing loaded devices, computers,
displays or audio outputs (up to ten names plus total count), and arithmetic
with two signed integers of up to seven digits and one operator. Live state
questions cannot use the inventory as evidence of connectivity. Typing triggers
no diagnostic checks, history reads or controller changes. Run
`node scripts/test-task-plan.mjs` from `controller/ui` for the planner tests.

### Checking a computer's recent status

For a signed-in user, “Is Atlas online?” or “Why is Atlas slow?” offers
**Check node status**. A unique node name or personal alias can preselect the
computer; otherwise select one explicitly. Clicking sends only the node ID to
`GET /api/v1/intent/status?node_id=…`. The controller requires a named JWT,
read scope and current use permission on that node. It returns a private,
non-cacheable snapshot. Setup discards displayed results after 30 seconds.

The controller uses its existing 60-second last-contact convention and reports
TCP connection observations from the existing health monitor. No probe starts
on demand. The newest sample must be within 20 seconds; each of the two latest
one-minute windows needs three successful measurements for a median. Failed
checks are counted separately. Changing a node host resets its monitor history.
This describes controller-to-node connection time. It cannot establish display
latency, a cause of slow performance or yesterday's baseline.

“What is Atlas's CPU usage?” uses the same check. `node_usage` reports CPU,
memory and GPU percentages when supplied by the existing `/agent/metrics`
poller. Memory requires used and total counters from the same response. Only
direct poll responses populate this 64-sample in-memory buffer per node;
generic pushes and imported metrics cannot supply these values. Samples must
match the current node ID, host, API port and owner. Each metric expires
independently after 20 seconds without a valid sample. The two minute windows
each need three samples for a median. Setup highlights current medians ≥85%
CPU or ≥90% memory/GPU as investigation hints. These thresholds are provisional.
The reporting node can be an SBC connected to a different computer. A high
reading cannot establish load on that computer. No observation triggers
automation or moves a session.

### One-time conditional video preview

In an Ocelot-enabled build, sign in, set **Here** to a video display and try
“If Atlas is overloaded and Vega is online, show Vega here”. **Check both nodes**
requests two permission-filtered snapshots in parallel. No prompt is sent.
Ocelot checks both nodes' recent contact and the reporting node's CPU, RAM or
GPU median against the thresholds above, then checks the candidate video edge.
Sample age includes request time. The proposal expires with the earliest evidence
used, or when the tab is hidden. Feasibility remains a separate manual check.

“If my workstation is overloaded and Vega is available, suggest moving my
session there” additionally requires a matching drawn picture. The only proposed
change is Vega video to **Here**. No app, input, permission, audio or session
is transferred. “Available” here means recent controller contact. This rule
does not infer spare capacity, diagnose a target attached to a separate node,
or schedule future work.

Two additional rules share the same evidence checks and Ocelot video validation:

- “Between Atlas and Vega, show whichever has lower CPU usage here” or
  “Show Atlas or Vega here, whichever has the lowest GPU load” checks both
  named nodes. A tie, missing reading or stale candidate produces no proposal.
- “Show Vega here only if its memory usage is below 70%” checks just Vega.
  Equality fails this strict comparison. Use 0–100% with at most one decimal.

Both rules accept CPU, GPU and RAM (or memory), and use the last-minute median
of at least three samples per node. Percentages are compared at the controller's
0.1 percentage point precision. “Lower” compares utilisation percentages, not
absolute free resources, performance or application capacity. No other nodes
are searched by these named comparisons.

### Selecting a computer in a room

Try “Find an available computer in the office with at least 16 GB of free
memory, less than 50% CPU utilisation and the lowest network latency.”
Setup lists the matching room assignments before **Compare room computers**
reads snapshots for up to eight nodes in parallel. The room must be assigned
explicitly (local settings override non-mobile user-configured graph rooms).
All filters are optional. Use “Show a computer in Office with
under 50% CPU usage and lowest latency here” for a video preview to **Here**.
A find-only request needs no display and produces no stream proposal.

Memory remaining is the last-minute median of paired total-minus-used bytes
from the reporting node, in decimal GB. It is not a reservation. Latency ranking uses
the median controller TCP connection time rounded to 0.01 ms, with at least
three successful samples in the last minute and a success within 20 seconds.
Recent failure alone cannot refresh the timing. No claim is made about video
delay or reliability. Ocelot checks inclusive minimum memory, strict maximum
CPU/GPU and TCP ceilings, and a unique best ranking value. Results expire and
do not activate a route. Other conditions remain review-only task descriptions.

For an alternative requirement, try “Find a computer in Office with (under
50% CPU usage or under 40% GPU load) and under 10 ms latency ranked by most
free memory”. Setup displays the parsed grouping before checking the room.
Use parentheses when combining AND and OR in the filters. Commas mean AND.
Up to eight filter terms and three nested parenthesis levels are supported.
Optionally end with one ranking: lowest latency, lowest CPU usage, lowest GPU usage or
most free memory. “Ranked by” separates the filters from the ranking; “and”
before the final ranking is also accepted.

Ocelot evaluates this positive expression twice, treating unknown predicates
as true and then false. If the two results agree, the missing readings cannot
change eligibility. For example, a low CPU reading suffices for the OR above
even without a GPU reading. A failed TCP ceiling excludes a candidate regardless
of either usage reading. Unresolved eligibility, missing ranking evidence for
an eligible node, and ties all withhold the recommendation. Unrequested metrics
do not affect selection. Percentages compare utilisation, not computing power.

### Activity goals and preferences

Candidate scope is independent of the criteria. For example, append “for
mapping with under 50% CPU usage ranked by lowest latency” to any of:

- “Find a computer” (all named nodes in the loaded inventory)
- “Find a computer in Office” (room membership)
- “Find a computer among Atlas and Vega” (explicit names or personal aliases)

Inventory, comparison and room-based video requests share the room assignments
and directed media ports in `entities.ts`. “In this room” uses the room of
the device assigned to **Here**. “In the same room as the current picture”
uses the room of the live picture source. Neither reference uses viewing
history. Try “List computers in this room”, “Find a computer in this room
with lowest latency” and “Show Vega in this room”. A personal assignment
overrides a fixed, user-configured location for the matching device ID and
name. A missing anchor cannot expand the search to all devices. Inventory
answers describe the loaded graph; comparisons still require an explicit check.

An ambiguous name or duplicate candidate stops the comparison. The same
eight-node limit applies to each scope. Review the listed candidates before
requesting observations. An inventory-wide comparison can include nodes that
are outside the current room.

`criteria.ts` combines trusted vocabulary entries into typed predicates.
Each phrase must have exactly one interpretation. The resulting selection
plan drives both the evidence checklist and Ocelot evaluation. Repeated facts
in requirements and preferences are collected once per candidate. To run
the bundled-model browser check against an Ocelot build without a compact
archive, use `python3 scripts/intent_cpu/browser_probe.py BUILD --selection-only`.

The selection engine takes candidates, required predicates, preferences and an
optional ranking. Evidence providers return normalized values, provenance and
remaining validity. The engine has no knowledge of activity names, applications,
hardware or media. Resolution of candidates, obtaining consent, collecting facts
and constructing any proposed route happen outside the engine.

An activity name can be new. Try “Find a computer in Office for cartography
with Blender installed and a dedicated GPU”. Without a preset, only explicit
criteria apply. Without a ranking, a unique match is required. Multiple matches
prompt for another criterion, and a new goal without criteria needs clarification.
The language parser still accepts a bounded set of predicates.

In Ocelot-enabled Setup, signed-in users can create, edit and delete personal
activities under **Activity goals**. For example, name an activity “animation”,
choose lowest TCP connection time, require “under 60% CPU usage” and prefer
“at least 16 GB of free memory”. Save the activity, then ask “Find a computer
in Office for animation”. Check the interpreted criteria before clicking
**Compare room computers**. Changing a saved activity invalidates the previous
comparison. Nothing runs automatically.

Extra requirements in the request are joined to the saved ones with AND.
An explicit preference or ranking replaces its saved counterpart for that
request only. Use a distinct name from the five built-ins. The editor accepts
up to 24 personal activities per account in this browser. Names and filter
text are saved in plain text in local storage, separately from device settings.
Deleting an activity removes it from that browser. These settings are not
synced across browsers, and local storage is readable by anyone with access
to the browser profile. Only validated measurement filters are accepted.

Try “Find a computer in Office for video editing with at least 16 GB of free
memory, prefer under 40% GPU usage”. The minimum memory is mandatory. A
confirmed preference match outranks an unknown or unmet preference. If none
matches, Setup ranks all eligible computers and explains the fallback. One
preference expression can use the same grouped filters as a requirement.

Activity names choose visible default rankings: video editing and software
development use most remaining memory; compiling uses lowest CPU usage;
3D rendering uses lowest GPU usage; gaming uses lowest TCP connection time.
These are provisional resource heuristics. They cannot verify installed apps,
GPU type, actual workload performance or capacity on a separate attached host.

Under **Rooms and personal names**, choose the reporting node, enter up to
32 comma-separated application names and set **Dedicated GPU** to Yes, No or
Unknown. Apply to preview, then optionally save device settings in this browser.
These are user declarations about the machine running the node. No software
scan or GPU inspection is performed. They may become stale without a rename.
By default comparison sends node IDs and the read graph structure. Personal declarations
remain local. Optional executable checks send the requested supported app names.

Try “Find a computer in Office for video editing with Blender installed and
at least 16 GB of free memory, prefer a dedicated GPU”. The same predicates
work in activity settings. Application names match exactly ignoring case;
use simple names without clause separators. Unlisted applications are unknown.
A GPU marked No fails the dedicated GPU predicate. Unknown required evidence
can block selection; unknown preferences cannot earn preference priority.
Review and update declarations after changing hardware or software.

### Optional desktop executable checks

In standalone mode the Python controller checks the per-node credential.
In core mode the Rust gateway handles both metrics and executable checks.
It requires a per-node credential distinct from the controller-wide fallback
for `/activity/apps`. Upgrade the gateway and Python adapter together: older
gateways lack that credential restriction. Gateway failures leave executable
evidence unknown. Per-user focus history is limited to standalone mode.

Start a Linux `ozma-node` with `--profile desktop --share-activity-apps`
and a configured per-node API credential also stored for that node by the
controller. Use a trusted private network for the controller-to-node HTTP
hop. This route is absent by default. It requires an authenticated node API
principal with `activity.apps.read` or `*`. The controller additionally requires
a named read-authorized JWT with current node-use permission and will not use
the controller-wide fallback token for this check.

In a room comparison mentioning Blender, Krita, GIMP, Inkscape or FreeCAD,
select **Also ask opted-in Linux desktops** before clicking **Compare room
computers**. The status request includes only the node ID and requested
allowlisted names. The controller queries `GET /activity/apps?apps=…` once
per eligible request, without following redirects. Names may appear in HTTP
access logs. The node looks for a regular file with an executable mode bit in
`/usr/bin` or `/usr/local/bin`. It never launches the app, enumerates packages,
or checks user directories. The controller checks the returned node ID and
requested names. A match supplies short-lived positive evidence labeled
“desktop reported … executable”. It does not establish version, usability,
license, GPU type or software on a separate attached host. Missing matches,
unsupported platforms and unavailable checks leave personal declarations as
fallbacks, otherwise unknown. A comparison never starts the workload.

An explicit ranking after the requirements overrides the activity default.

For an optional priority rule, append “, but prioritise responsiveness if any
eligible computer exceeds 20 ms”. This requires fresh TCP measurements for
every eligible computer. If any median is strictly above the requested value,
Setup ranks all eligible computers by lowest TCP time, overriding the preference
and default ranking. Mandatory filters still apply. The review shows this rule
before the check. Missing ranking evidence in the selected pool or a tie still
prevents a recommendation. The check runs once and changes no live routes.

### Request context

“Here” is the endpoint the user assigns to this Setup tab. It defaults to
**Ask me**: the host serving the UI can be different from the computer running
the browser. Setup's preselected first computer does not supply context.
“Show Atlas here” uses that explicit endpoint. “Put it on Lounge TV” can use
the current session's drawn picture, excluding replacement overlap and terminal
sessions. A user-selected **Follow up on this video preview** takes priority
over the picture. It retains the source and display IDs only. “Sound through
Headphones” can reuse that source, “Put Vega there” reuses its display, and
“No, Desk Display instead” proposes a corrected video destination. The preview
shows the source of inferred bindings. Neither a path check nor an edit records
an applied route. Clearing context, changing the origin or leaving Setup drops
the prior preview. Input requires explicit endpoints. No cross-tab request
history, active-route inference, or automatic undo is available.

“Switch back” and “Go back” preview only video from the previous distinct
computer seen in this tab to the explicitly assigned “Here” endpoint. When no
picture is open, the most recently viewed computer is the candidate. Only a
drawn picture enters this two-source history; a previous preview does not count.
Overlapping viewers suspend this lookup. Clearing context or changing the origin
clears recent sources. The current live picture remains available. Run
`node scripts/test-view-history.mjs` in `controller/ui` for the event tests.

### Rooms and personal names

In Ocelot-enabled Setup, choose a device under **Rooms and personal names**,
enter an alias or room, then **Apply to preview**. For example, label Atlas
“workstation” and assign Lounge TV to “Studio”. “Show my workstation in Studio”
then proposes Atlas → Lounge TV. “In” requires a room; a display name alone
does not establish its room. “Sound through my usual headphones” can use an
explicit alias when an audio source is available. These labels confer no input
authority. “Usual” is part of the label; no habits are learned.

For each reference the parser collects matching candidates. Ocelot checks that
exactly one candidate edge exists before reading the device ID. “The other
screen” excludes the selected preview display (otherwise the “Here” display)
and requires one remaining video sink in its room. A local room takes precedence
over `location.physical.space`; graph rooms require `quality: user` and
`mobile: false`. The controller builder currently has no automatic source for
these fields. Room labels are browser preferences, not proof of physical presence.

**Save device settings** explicitly stores the applied labels and “Here” in
plain-text local storage keyed by account on this browser. Anyone with browser
storage access could read them. Signed-out and anonymous previews are temporary.
Restoration requires a unique inventory ID with the saved name. **Forget device
settings** removes that account's saved settings. No prompt or history is saved.
Run `node scripts/test-endpoint-memory.mjs` in `controller/ui` for storage tests.

### Conversational graph editing

If a single request like “Show my workstation in Study” matches several
displays, Setup offers the candidate names and IDs. Click one, type its name,
or answer “the right one” when exactly one candidate has “right” as a word
in its name. These words do not describe measured physical positions.
“Neither” discards the preview. No connection is proposed while waiting.

Use **Reply to preview** and press Enter to edit a proposed video connection:
“And sound through Headphones” adds audio from the video source, “Actually,
sound through Speakers” replaces the proposed audio, and “Actually, leave the
sound alone” drops that audio change and records a preservation request.
Ocelot checks the retained video and the requested change together against the
loaded inventory. A failed reply leaves the last preview visible. Successful
edits discard previous path checks. No feasibility request runs automatically.

Try “Show Atlas on Left Monitor and Vega on Right Monitor”, then “Swap the
screens”. The two display destinations exchange places, while audio stays
fixed. “Remove Vega” removes its video proposal; “Move Atlas to Left Monitor”
then uses the freed display. “And show Vega on Right Monitor” adds another
video. “Keep the other one” needs exactly two videos and a previously singled
out source, for example the video just added. A simultaneous pair or a swap
alone supplies no such reference. “Move that” needs a unique subject.

An omitted audio source following multiple videos prompts for a source.
“Keep sound on Atlas” in a reply selects Atlas as the source of an existing
audio proposal, retaining its destination. To preserve live audio instead,
say “Leave the sound alone”. When a compound request needs several answers,
the preview rechecks the complete draft after each selection. Changed inventory
or contextual bindings invalidate pending answers. Unknown names and conflicting
destinations require a corrected request. No partial draft enters history.

The review lists added, removed and retained connections. **Undo** and **Redo**
or their typed equivalents navigate up to 20 earlier preview revisions. Editing
after undo clears redo. Canceling a pending edit returns to the last complete
proposal. Editing the main request or changing its context starts a fresh
interpretation. Input proposals are excluded from reply edits. All history
stays in memory and no live route is changed.

### Controller context snapshot

For directed stream previews, `contextGraph.ts` loads a second Ocelot seed into
the disposable routing graph. One Request node connects to the same Device
nodes the stream grammar checks. Its typed edges distinguish the tab origin,
current picture, previous picture, manually chosen controller source, selected
preview source/display, and video source in the current request. The TypeScript
parser identifies the reference. Ocelot evaluates the ordered evidence choices
and reads the bound device ID via graph traversal. A stale higher-priority ID
blocks fallback. Explicit names bypass context; input never uses these edges.

For video, a selected preview precedes a chosen controller source, then the
current picture. For omitted audio sources, video in the same request precedes
the selected preview and current picture; a controller selection alone cannot
supply audio. Each proposed stream records both evidence roles and displays
their explanations. The graph contains no credentials, raw route records,
personal identifiers or inferred rooms. Controller snapshots remain separate
until a user explicitly selects a source or origin.

![Context integration dependencies](../../scripts/intent_cpu/context-preview.png)

[Editable task DAG](../../scripts/intent_cpu/context.drawio). The three controller
branches join at `GET /api/v1/intent/context`. Setup requests a snapshot only on
**Check controller context**, without sending the prompt. Its display expires
after 30 seconds. A source deliberately selected from the snapshot remains a
manual choice until cleared, replaced or the page is closed. It can supply video
only. Controller focus never silently substitutes for the viewer's picture.

The read-scoped endpoint returns `private, no-store`. IDs are controller node
IDs; Setup joins them to `node:<id>` inventory entries. Evidence boundaries:

- A unique per-node bearer identifies the credential's node on this endpoint.
  A dashboard JWT identifies a user, not a physical device. Source IP, proxy
  headers and location guesses are ignored. Physical location is unknown.
- Named JWT users see active focus only with current node use permission.
  The activation endpoint records completed controller focus changes for the
  uninterrupted actor in process memory (maximum 32). The first selection
  establishes an anchor. Results stop at inaccessible endpoints. Restart,
  actor changes and unscoped switches can remove history. This is not media
  delivery evidence, input permission, or a history of every session.
- Only admin JWTs receive active stream and output counts from the router.
  No confirmed graph binding exists for arbitrary stream endpoints, so
  `device_bindings` is empty. No URLs or output names are returned.

Verification: run `tests/test_focus_history.py`, `tests/unit/controller/test_intent_context.py`,
`tests/unit/controller/test_context_provenance.py`,
`controller/tests/test_intent_routes.py`, `tests/unit/controller/test_jwt_key_separation.py`
and `tests/unit/controller/test_node_token_store.py` with pytest from the repository
root. The Chromium probe separately checks fixture-based context selection,
failure handling and the absence of a context request while typing.

From `controller/ui`, run `npm run build -- --outDir /tmp/opencode/intent-browser-build`,
`npm run stage:compact -- /tmp/opencode/intent-edge/ozma-gliner-compact.zip /tmp/opencode/intent-browser-build`,
then `python3 ../../scripts/intent_cpu/browser_probe.py /tmp/opencode/intent-browser-build`
with Playwright Chromium and the pinned archive available. `CHROMIUM` can point
to an alternate executable. The test serves fixture API responses, blocks the
app shell's existing Google Fonts request, checks same-size corruption, runs
the compact preview offline, exercises reload, hardware selection with simulated
browser hints, removal, failed download and retry. For a controller build omit
the output override from both build and staging. Staging is optional and must
follow each build because Vite cleans the output directory. The worker's TypeScript is
checked separately with `npx tsc --noEmit --strict --skipLibCheck --target ES2022 --module ESNext --moduleResolution bundler src/vite-env.d.ts src/intent/compact.worker.ts`.

## Bundled default

The Setup page now uses a local MiniLM sentence encoder to rank only the
built-in routing intent catalog entries that are also present in the live
`GET /api/v1/routing/intents` response. Its fixed examples are limited to
`control`, `preview`, `observe`, and `desktop`; model text cannot create an
intent, route, device ID, or action. Missing assets, initialization errors, and
inference errors use the existing local rule preview.

The preview applies an explicit conservative acceptance rule: cosine
similarity must be at least **0.48**, and the winning candidate must exceed the
runner-up by at least **0.055**. Below either threshold, it reports uncertainty
and makes no intent suggestion. These are initial engineering thresholds, not
empirically calibrated confidence probabilities; calibration against a
representative alpha phrase set and target hardware remains outstanding.
Device mentions are resolved separately and deterministically: a complete,
case-insensitive graph device name must occur as a phrase in the input, and it
must match exactly one current graph device. No fuzzy match, invented ID, or
device auto-selection is performed.

Typing does not change the selected goal or computer, check route feasibility,
request permissions, or start a session. The input is debounced. Inference uses
the local ONNX model and locally served WASM runtime; it makes no external
requests and does not send prompt text to a server. Static same-origin asset
requests are needed to load the packaged files.

## Reproducible packaging

From `controller/ui` after checkout, run:

```sh
npm ci
npm run fetch:intent-model
npm run build
```

`fetch:intent-model` downloads from immutable model revision
`cb3d680149bf9a3209564e1b27ab3bb355b65707`, verifies SHA-256 for every model
file, and copies the ONNX Runtime WASM files from the exact `onnxruntime-web`
version pinned in `package-lock.json`. The build's `prebuild` validation checks
required files and hashes, so a release build fails clearly if packaging was
skipped or files changed. `verify:intent-assets` runs that validation alone.
No runtime CDN or remote-model fallback is configured.

Current checked-in artifact sizes:

| Artifact | Size |
| --- | ---: |
| `model_int8.onnx` | 22,972,370 bytes |
| `vocab.txt` | 231,508 bytes |
| ONNX Runtime WASM SIMD threaded (WASM only) | 11,210,254 bytes |
| ONNX Runtime loader | 20,856 bytes |

Model SHA-256:
`afdb6f1a0e45b715d0bb9b11772f032c399babd23bfc31fed1c170afc848bdb1`.
The WASM runtime SHA-256 is
`71aef04959c5c1b6de461b6538e2058e306610034a85aad2742d0c7fd4533fe4`; its
loader SHA-256 is
`30dd851d9c00622940500f71ddd2ff8820c5cb65270816080175b958705385a8`.
Model, tokenizer vocabulary, and license provenance are recorded alongside
the assets under `controller/ui/public/models/intent/all-MiniLM-L6-v2/`.
The upstream model is Apache-2.0 licensed. The runtime package is
`onnxruntime-web` 1.22.0.

The WASM-only SIMD-threaded runtime is used because the preview selects only
the WASM execution provider; this avoids packaging the larger JSEP build. The
production build emits an approximately 11.2 MB WASM runtime rather than the
21.9 MB JSEP runtime.

**Developer workstation smoke (2026-12-03):** On a Linux system with an AMD
Ryzen 9 5900X, headless Chromium measured about 1.14 seconds for model startup
and the first preview, 5.6 ms warm median, and 8.1 ms warm p95. A hand-authored
set of eight obvious intent phrases and four unsupported phrases produced the
expected result for all 12; 24 concurrent preview calls completed in 157 ms.
The Chromium renderer/browser process-tree PSS increased by about 248 MB from
a blank page to the loaded model preview. This is an approximate, browser-wide
measurement on a high-end workstation, not an attribution to model weights or
a supported-device result.

Target alpha hardware, first-load time, memory, a representative phrase set,
output quality, and confidence-threshold calibration still need validation.
