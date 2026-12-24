# Media implementation review

See the [remaining work DAG and execution plan](remaining.md) for dependencies,
current results and the decisions needed before production cutover.

These are proposed decisions for the media contract owners. They do not amend
the signed route set or authorize a production worker. The [candidate](candidate.md)
is a disposable build; its evidence applies only to the inventory it names.

## Control and delivery

| Issue | Proposed decision | Evidence needed for acceptance |
|---|---|---|
| MEDIA-BYTES | Keep the control response small. Give an authorized client a reference to a media listener; do not send segments, range bodies or provider tokens over the worker bus. | Exercise GET, HEAD, Range, invalid ranges, conditional requests and revocation through the actual listener. Verify redirect and cookie behavior separately for browser and Kodi. |
| MEDIA-CONTENT-COOKIE | Require a ticket bound to viewer, offer, grant and source revision. Check the active grant on access. For the eventual separate listener use a media-specific signing authority; never provide the controller signing key to a worker. | Reject a ticket presented for another offer and tickets from a replaced grant. Test expiry, key rotation, and long playback with a new range request after expiry. |
| MEDIA-JF-STREAM-CRED | Use the negotiated ABI 1.6 ordered sources on fallback routes. Require the receiving worker to validate order and source names; do not trust the compatibility alias alone. | Run the M0 cases against the deployed host and media worker, including the `/emby` aliases. The host's test worker is not the media worker. |
| MEDIA-JF-OZMA-FALLBACK | Preserve observed route-by-route credential precedence until owners approve any removals. Do not grant blanket controller access to compatibility paths. | Compare authenticated, anonymous, invalid and conflicting credentials on every protected route and distinguish denial from not-found. |
| MEDIA-HLS-PACKAGING | Accept asynchronous preparation for clients that request it. Bind the job to a viewer and exact offer, deduplicate equivalent requests and reauthorize when returning results. A client may poll a job; it must not repeat the original effect. | Check queue bounds, worker loss, restart, timeout, revocation, cleanup, duplicate submissions, and legacy synchronous clients. Validate storage ownership before distributing jobs. |
| MEDIA-STORAGE-LEASES | Treat controller catalog, compatibility DB, playback coordination and HLS packages as separate resources. The local registry coordinates players; it does not fence storage writes across Rust and Python owners. | Demonstrate storage leases, kill/restart, reopen of compatibility state, orphan package reclamation and denial of writes by a fenced worker. |
| MEDIA-TIMEOUTS | Use separate budgets for admission, preparation and delivery. Return unknown for an unconfirmed receiver mutation. Never replay it on timeout. | Record actual receiver and provider timings, including cold start, under intended deployment conditions. |

The [disposable delivery listener](delivery-listener.md) verified GET, HEAD,
byte ranges and grant revocation with separate test keys. `If-Range` selected
the expected partial or full response. Once the file and grant are verified,
a stale `If-Match` returns 412 and a matching `If-None-Match` returns 304
before range processing. The browser renewed a ticket signed with the
dedicated media key, and a simulated Kodi receiver fetched the expected
byte range. The controller login key could verify neither ticket. A host-only
cookie does not isolate two listeners on different ports. Physical Kodi
playback and coordinated key rotation still need deployment tests.

## Provider access

See [provider configuration and call sites](provider-decisions.md) for the
current separation between read-only media discovery and voice-owned work.

* **MEDIA-VOICE-PRINCIPAL:** A background job needs an explicit, bounded viewer
  binding. Refuse to act after the principal, library or target changes. Do not
  substitute a controller administrator.
* **MEDIA-RADARR-METHOD:** Keep the read-only queue observation while movie
  watches consume it. A queue estimate does not establish playable availability.
* **MEDIA-SHARE-TOKEN:** Leave the dormant share path disabled until it has a
  scoped credential exchange and tests proving isolation and revocation.
* **MEDIA-SEERR-CONFIG:** Move discovery configuration to media. Keep provider
  request mutations separately authorized. Missing fields in an explicit media
  configuration must not select another viewer through a legacy fallback.

## MEDIA-SIGNOFF and migration order

1. Review the candidate's inventory hash, scopes, library edge and provider
   decisions. Resolve remaining owner disagreements before replacing generated
   outputs. Record approvals against the exact reviewed revisions.
2. Review the [B1 inputs and open decisions](b1-review.md) and obtain the
   handoff identifying the supported host and core contracts.
   The standalone Rust parity crate is an offline comparison tool.
3. Qualify the isolated Rust worker against the same reference corpus. Shadow
   reads only, with no duplicate playback, provider requests or progress writes.
4. Require G-core and an exercised single-owner rollback before switching
   production traffic. The [local recovery rehearsal](rollback-rehearsal.md)
   verifies only the Python recovery path.

The [full lifecycle replay](core-replay.md) covered 16 scenarios and 307
steps per target. Python matched the C0 baseline. The judge explained 43 of
60 integrated differences and rejected 17 proxy response steps. Independent
checks verified 21 response URL fields and 41 event URLs. The baseline and
approved differences have not changed. G-core remains open.

The [focus latency check](focus-latency.md) ran all 27 steps on both the core
test server and a test build of the integrated controller. A private socket
exposes the recorder only in that test. The ordinary HTTP edge returned zero
stale immediate status reads across 500 switches. The supplementary
[proxy reconciliation](proxy-reconciliation.md) matched all 17 rejections
to the verified fields without altering the original verdict.

The [shared probe qualification](probe-qualification.md) exercised all 18
declared exports, including the four GPU helpers omitted from the older
generated contract. Python and Rust agreed on the synthetic presentations
and FFmpeg inventory. Consumer linkage and contract review remain open.

### Ownership boundaries for rollback

The [cross-owner rehearsal](cross-owner.md) stops the packaged Python
service, admits a Rust test writer on the same root, then restarts Python.
Killing the fixture before commit preserved 500 ms; killing it after commit
preserved 1750 ms. Each successor returned the expected position on all 20
authenticated reads. The original Jellyfin token, viewer and HLS session
survived both transfers. Python verified the package contents and rejected
invalid credentials. The Rust fixture updates one synthetic progress record;
it does not own compatibility mutations or provider writes.

| Boundary | Evidence | What remains to verify |
|---|---|---|
| A named player for one viewer | [SQLite process handoff](process-handoff.md) rejects stale playback events after expiry and reacquisition. | Other stores can still have independent writers. |
| A packaged service root | The [service launcher](../../deploy/media/README.md) holds a local directory lock while serving. | Different roots can refer to the same external storage. A process that ignores the advisory lock can still open files. |
| A capability generation | [Host lease tests](storage-handoff.md) check grants, epoch changes and ordered replacement over a private Unix socket. The [opt-in provider](storage-recovery.md) publishes evidence before registration. | Production must enforce ownership for each writable resource, including after a crash. |
| A Linux worker process | [Landlock confinement](storage-isolation.md) denied writes to the successor and control roots. In the [confined transfer](cross-owner.md), Rust could write the index, while the compatibility database, controller keys and HLS files refused writable opens. | The grant covers every table in the index. Stop and reap the writer before transferring its writable state. |

Before switching writers, drain the old owner, stop its encoder processes,
and confirm it can no longer write the catalog, compatibility store or HLS
root. Only then issue the replacement grants and reopen storage. If release
cannot be confirmed, keep writes disabled. Recovery must preserve viewer
isolation and must not replay an uncertain provider or receiver command.

### Isolated progress writes

A [test-only writer](../../ozma-media-parity/README.md) compares 35 native
progress POSTs against FastAPI, including the status, response and persisted
rows after reopening SQLite. The direct test uses fixture identities. The
[Axum dispatch test](progress-dispatch.md) verifies JWTs with Rust CoreAuth
and routes requests through an in-process ABI 1.6 Host. [Recovery tests](progress-recovery.md)
cover concurrent revocation, commit failure and process death on both sides
of commit in DELETE and WAL modes. The Unix worker test also loses a reply
after commit. A 504 leaves the outcome uncertain; readback and the mutation
log confirm that the update committed once. Production dispatch remains open.

### What the current shadow tests establish

The [credential edge test](credential-edge.md) checks all 12 canonical and
`/emby` fallback vectors through Axum and an ABI 1.6 recording worker. A
separate 38-request comparison exercises Python compatibility validation
through that edge, including expired and revoked credentials. The stock
controller still advertises ABI 1.5. The isolated ABI 1.6 descriptor retains
the existing runtime routes and topics. The [descriptor comparison](descriptor.md)
identifies additional route and topic differences that block replacing it
with the generated tables.

The [parity crate](../../ozma-media-parity/README.md) compares Continue
Watching, playback and progress reads with a temporary Python controller.
It covers 52 observations across eight scenarios, including cross-viewer
denial and stale provider data. Additional tests query native progress and
playback sessions from private Python-created SQLite stores for all three
routes. In SQLite mode, playback and Continue Watching load the current
catalog, offers and grants from the synthetic Python-created index. Playback
rechecks authorization after reading the separate session store. Those reads
cannot provide an atomic snapshot across databases. The reader supports
Jellyfin movies with TMDB identities and unreviewed `ozma-local` movies
without metadata overrides. It checks the indexed evidence; file changes
become visible after a new scan publishes the revision.
The separate-process tests use a private Unix socket and a test manifest.
They exercise ABI 1.6 admission, mutation
refusal, disconnect and fencing of an in-flight read. On worker loss the test
issues a fresh GET to a disposable Python controller. Marking one edition
watched changes the list, and revoking a grant changes playback from 200 to
404. Each fallback records one read and zero mutation requests. Production
routing and a live storage handoff remain outside this test.
Placement-backed offers, arbitrary catalog projection, media delivery and
provider effects remain outside that worker's scope.

The [compatibility store reopen test](compat-reopen.md) covers durable
MediaBrowser tokens, user isolation, stream tickets, direct progress and HLS
bindings. A missing package requires a new preparation. These observations
are for the existing Python implementation. They do not confer write access
to the shadow worker or prove a storage lease changed hands.

The OzmaOS `o1-p2-dev-endpoint` was built from the sibling `ozmaos` checkout
with `qemu-smoke` and exercised unprivileged using private temporary state.
Both optional `ozma-capability-workload` endpoint tests passed: readiness,
revoke and stop, and committed prepare replay after reopening the backend.
This exercises the development endpoint only. It does not demonstrate
containment or media storage leasing on a production appliance.
