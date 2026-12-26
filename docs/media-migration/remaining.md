# Media cutover: dependency graph and execution plan

**Hold production traffic on Python.** The current [candidate](candidate.md)
has five sign-off findings and four manual gates: B1 handoff, G-core, Rust
parity and single-owner rollback. Twelve media issues feed the sign-off
decision. These counts describe different checks and must not be added.

## Decision log — 2026-12-24 · A · Deferred

At the project owner's direction, continue reversible implementation and
qualification without waiting for owner approval. Use both isolated ABI 1.6
variants described in the [inventory review](inventory-review.md) as working
inputs. Retain the deployed descriptor, Python writer, signed artifacts and
authoritative replay baseline. Record mismatches against the inputs tested.

Revisit the [decision matrix](owner-decisions.md) when the release inputs are
selected, before promoting contracts, replacing the baseline or changing
production ownership. If an owner chooses different inputs, regenerate the
affected variants and repeat the dependent checks. Record acceptance against
those revisions. This deferral gives no sign-off and has no expiry by silence.

An arrow means the source must finish before the destination can close.
Every incoming arrow is required. The graph shows remaining work for media,
using the [migration plan](../controller-capability-migration-plan.md) and
its completed P1 pilot as inputs. [Editable draw.io graph](remaining.drawio) · [PNG](remaining.drawio.png).

```mermaid
flowchart LR
  K["K · Candidate inputs"] --> B["B · Host admission"]
  K --> L["L · Probe linkage"]
  B --> A["A · Deferred review"]
  L --> A
  B --> I["I · Isolated Rust parity"]
  R["R · Rust shadow reads"] --> I
  T["T · Ticket rotation"] --> I
  S["S · Storage fencing"] --> W["W · Single-writer rollback"]
  I --> W
  I --> D["D · Deployment trials"]
  P["P · Replay provenance"] --> G["G · G-core verdict"]
  B --> G
  G --> C["C · Production cutover"]
  A --> C
  W --> C
  D --> C
```

## Wave 1 — parallel evidence

| ID | Assignment and result | Exit condition |
|---|---|---|
| K | Contract owners: both candidate inventories verified. | Pin both variants and their A3, A4, K-core, K-video-streams and M0 inputs. Rebuild on input changes. |
| R | Media: [shadow worker](../../ozma-media-parity/README.md) exchanges pagination cursors with Python in both directions. The 35 browse comparisons include filters, ties and revision changes. | Compare supported browse, playback, progress and Continue Watching results, permission failures and state changes with Python. Carry unsupported cases into I. |
| T | Service: [rotation](../../deploy/media/README.md) exercised with a dedicated signer and the previous public key. | Accept both cookies during overlap; remove the old verifier, restart, and require old/new status 401/200 with uninterrupted login validity. Passed on loopback. |
| S | Host: [four-store tests](multi-store.md) passed with disposable bindings. | Reject service on one missing, corrupt or stale binding; require complete retirement and explicit repair before readmission. Verify real filesystem enforcement separately in W. |
| P | Replay: the [provisional capture](provisional-replay.md) reproduced all 16 Python records and 307 steps. The [inventory check](replay-provenance.md) identifies two stale baseline keys. | Review the aligned provenance and Python capture together before replacing any authoritative evidence. |

## Wave 2 — owner decisions and integration

1. **B after K — host and media owners.** Pin the [handoff](b1-review.md),
   test admission against the served descriptor and track the [38 extra
   reservations and topic differences](descriptor.md) separately. Keep the
   deployed 1.5 default until accepted. Both manifests [passed provisional
   admission](provisional-handoff.md) on ABI 1.6. The Host enforces exact
   offer paths. The [offline compiler](egress.md) supplies five profiles
   from explicit origins. Deployment still needs approved destinations and
   a ticket name allowance; the generated policy contains neither.
2. **L after K — media and video-streams.** Review the [18 probe exports](probe-qualification.md),
   link both consumers and compare the approved FFmpeg and format fixtures.
   The [consumer harness](probe-consumer.md) matched Python decisions on one
   shared file. The Rust adapter reads serialized video and audio targets
   and agreed with Python across 74 supported cases. Subtitle selection and
   production video-streams linkage remain open.
3. **G after P and B — core owners.** Replay the candidate host revision
   against a disposable baseline. The [reconciliation](proxy-reconciliation.md)
   accounts for all 17 disputed proxy steps and 21 changed URL fields. The
   judge still rejects those steps. Resolve that verdict,
   WebSocket rejection semantics and outstanding state ownership checks.
   The [test-only integrated recorder](focus-latency.md) passed step 27;
   stock INT-1 still lacks this operation. Require an accepted judge result. B here pins the
   host under test; baseline preparation can proceed independently of K.
4. **I after B, R and T — media implementers.** Build the isolated capability
   against the provisional manifest. Cover remaining read filters, identities and
   provider cases, then progress writes, playback leases, HLS jobs, delivery,
   Jellyfin compatibility, receiver commands and events. Compare scopes, faults
   and observable state per operation. Shadow only reads. Use separate disposable
   fixtures for effects and never retry an ambiguous mutation automatically.
   The [authenticated progress harness](progress-dispatch.md) matched 35
   Python cases in process. Loopback HTTP and a Unix worker now exercise
   four storage leases, including playback across retirement
   and rejection after grant revocation. Python can pause and close both
   generations of Rust-issued sessions on private registry backups.
   After a lost acquisition the caller waits for expiry. After a lost event
   the client reads the session through authenticated HTTP before advancing.
   Linux worker activation pins the kernel boot ID. The separate reboot trace
   checks previous-boot expiry, malformed registries and failed-commit rollback.
   Epoch drift before commit rolled back the row and audit trigger. Losing a
   response after commit returned 504 with no automatic replay.
   [Recovery](progress-recovery.md) covers grant races and four SIGKILL cases.
   [Playback writes](playback-writes.md) cover 56 steps, including acquisition,
   and eight-process contention. [HLS preparation](hls-jobs.md) and
   [delivery](hls-delivery.md) exercise synthetic CPU packages, including four
   filesystem changes during reads. [Receiver commands](receiver-execution.md)
   require a live playback lease on loopback. A durable journal lets a reopened
   receiver reconcile uncertain results without repeating the command.
   [Jellyfin delivery](jellyfin-reads.md) matches 60 credential, grant and file
   response cases. An 8 MiB loopback transfer covers slow clients and gated
   interruption on ticket, grant or file changes. SQLite reservations
   survive HLS queue recreation and publisher SIGKILL on either side of commit.
   The recovered package passes authenticated loopback delivery, viewer
   isolation and mid-segment revocation checks. A fresh process recovers after
   queue-owner loss using independent supervisor authorization. English and
   French [subtitle bundles](hls-subtitles.md) pass authenticated HTTP discovery
   and Chromium cue checks. The Unix worker streams HLS segments in 16 KiB
   blocks and joins producers during retirement. Dropping the HTTP response
   causes the Host to refuse unread data frames. Separate credential tests
   cover Python/Rust issuance, revocation, concurrent ticket limits and twenty
   WAL/DELETE crash cases. Both Jellyfin aliases serve authenticated ranges,
   PlaybackInfo and logout across Unix worker replacement under the A4 profile.
   PlaybackInfo commits the ticket and session together. Playing, Progress and
   Stopped work through both aliases across worker replacement. A replaced
   grant blocks progress while the owning login can still stop the session.
   Multi-block direct streams exercise slow clients, ticket and grant revocation,
   and producer shutdown during worker retirement. The compatibility fixture
   recovers interrupted HLS cleanup after stop and retains logout packages for
   expiry. A persisted schedule retires one verified FFmpeg 360p package per
   injected tick and resumes after process death or partial deletion. The Unix
   worker checks all four leases at tick entry and joins the schedule on drain.
   Expiry shares the worker's compatibility database, media index and HLS
   directory. Missing attachments roll back the tick. An unrelated HLS package
   and the original PlaybackInfo ticket remain usable across three worker
   generations. Both authenticated Stopped aliases detach only the owning
   login's package. After a crash between index retirement and unlink, startup
   completes pending cleanup without replay or a clock tick. Playback opens
   resolve the requested offer. Reads and events recheck all eight persisted
   fields and the selected grant. Definitive denials invalidate the matching
   lease; transient failures preserve it. The replacement worker reconciles
   lost progress responses through authenticated progress and Continue Watching
   reads on the shared index. Grant revocation hides the item while retaining
   native progress. Native and Jellyfin progress now share a read transaction;
   22 Python comparisons cover competing positions, stale and malformed rows,
   and replacement. Catalog browse matches 19 Python cases, including scoped
   Jellyfin progress fields. Sixteen unsupported or malformed references fail
   closed without exposing private metadata. Signed cursors
   survive worker replacement and return 409 after a catalog revision change.
   [Provider sync](provider-sync.md) matches 17 inbound scenarios using
   loopback peers. Preserve the controller's `provider-read-only` behavior:
   native progress stays local. The disposable SQLite writer publishes the
   catalog and cursor atomically. Python verifies both viewers after each
   call. Launcher ticks drive full and incremental scans through the Unix
   worker. It rechecks all four leases before publication, cancels stalled
   scans on drain and resumes from the persisted cursor. The SQLite reader
   accepts `Tmdb` and `tmdb` while rejecting conflicting IDs. Bounded
   unattended polling checks identity each cycle, waits after completion and
   recovers from credential rejection. A separate test stops on revocation.
   Seventeen source discovery passes verify one synthetic movie per viewer,
   including range evidence, five-minute grants and rejection of a changed
   catalog revision during verification. Thirteen paginated discovery calls
   across three Python restarts cover five movies per viewer, independent
   positions, limits and catalog changes. The leased worker discovers two
   items after a successful sync and resumes across replacement. Drift in any
   storage epoch rolls back offer and grant publication. With the fixture-only
   evidence extension disabled, authenticated playback open, event and GET
   routes verify the discovered grant, preserve sessions across replacement
   and reject expired or withdrawn grants. Native content GET and HEAD serve
   discovered offers, including ranges, conditional requests and verification
   after worker replacement. The worker verifies files up to 10 MiB in 64 KiB
   blocks and streams large responses. Dropping the HTTP body stops delivery
   on an outstanding or subsequent data frame. An idle sender with no pending
   frame receives no standalone cancellation. The Rust test edge verifies Python-issued
   content cookies and forwards only an opaque binding digest. Ticket access
   survives worker replacement but fails after grant withdrawal and reissue.
   The signed worker issues tickets over loopback HTTP with a dedicated key.
   Chromium stored the host-only cookie and used it for a byte-exact 206
   response. A private TLS relay verifies mandatory `Secure` filtering and
   Chromium's refusal to send the ticket on HTTP downgrade. The relay's
   upstream hop remains loopback HTTP. A separate opt-in HLS cookie experiment
   uses a test edge adapter. With the marker removed, generation three rejects
   the cookie and continues accepting a valid controller JWT. The production
   Host permits only native content-ticket cookies. Without the experiment,
   synchronous HLS POST creates a 240p FFmpeg package (201) and reuses it
   after replacement (200) when requested indices match the stored selection.
   Drain reaps the encoder. A durable reservation
   lets a replacement remove the verified uncommitted package after SIGKILL
   or reuse a committed session without replaying the POST. Before FFmpeg
   starts, the worker reserves the staging tree. Linux terminates the encoder
   on worker death; recovery verifies partial bytes before deletion. Six
   initialization crash cases cover durable intent before `mkdir` and file
   identity recording before linking. A directory created before its identity
   commit blocks startup pending manual repair. The fixture requires procfs
   and a filesystem supporting linkable `O_TMPFILE` files.
   `Prefer: respond-async` returns 202 and a status URL; polling a ready job
   returns 200. The worker deduplicates jobs within one generation and rejects
   excess work with 429. Published-session DELETE follows Python; pending-job
   DELETE is a fixture-only extension. Synchronous and asynchronous requests
   select English or French audio and optional Spanish text burn-in. Omitted
   and null audio share an async job but miss a ready row storing index 1,
   matching Python. The ten-second CPU fixture serves 360p and 240p renditions
   with three segments each. Both switching sequences span worker replacement.
   Playlists match Python, and decoding verifies frame timing, continuous
   audio and subtitle visibility at both switches. Remaining work includes
   idle senders without a pending frame, deployed provider policy,
   other manifest operations and qualification outside the two synthetic
   catalogs. Authenticated track discovery matches Python for the synthetic
   H.264 MP4, and its returned indices drive HLS preparation across replacement.
   Catalog search, provider item lookup and offer selection match Python for
   synthetic Jellyfin movies with ASCII title keys. Signed pagination survives
   replacement, and withdrawing a grant blocks selection and playback.
   Collections, members, library access and identity candidates match Python
   on the disposable catalog. Review the Python member response before release:
   populated entries swap `provider` and `provider_item_id`, affecting `edition_id`.
   The fixture reproduces this only for that response; ordered IDs are correct.
   Identity and metadata PUTs match Python across eight tables on synthetic
   movies with a fixed review clock. Commit failures roll back; a lost reply
   after commit leaves one update without automatic replay.
   Watchlist GET, POST and DELETE and the two additional Python movie-watch
   operations cover concurrent changes and lost replies. A foreign admin-only
   token receives 403 from both implementations; Rust reports insufficient
   scope while Python reports a movie-watch user mismatch.
   Seven workflow routes cover job and tuner state through inert queue admission.
   Successful resume remains unverified: Python's lease and resume checks require
   disjoint states. Cancellation leaves indexed state unchanged and submitting
   `{}` returns 500. Review these [workflow findings](progress-dispatch.md#workflow-jobs-57027af9f)
   before qualifying execution and scheduler recovery.
   Six placement and optimization routes cover policy revisions, shared capacity
   and job cancellation. A rejected policy PUT can create a capacity row. Python
   commits the refresh separately; the fixture uses one transaction. Recovery
   between those commits and live copying or eviction remain unverified.
   Both workers register all native GETs. Acquisitions, artwork, Seerr discovery,
   admin health and search match Python on synthetic inputs. Denied requests
   never reached the fake providers. Live ranking and retries remain unverified.
   Playback, offer playback and control POSTs match Python responses and ordered
   fake receiver calls, including lost replies without automatic replay. Live
   receivers, concurrent device commands and series selection remain unverified.
   Jellyfin discovery, login and user lookup use the A4 error profile. The
   legacy profile requires controller authentication before public discovery.
   Login persists across replacement; a lost response causes no automatic
   reissue. Deployment TLS and atomic activity and token updates remain open.
   Jellyfin views, item queries, filters, Resume and UserData pass with private
   synthetic catalogs. Pagination survives replacement. Grant withdrawal removes
   playability while preserving catalog visibility. Mixed providers and catalogs
   above 1,000 rows remain unverified.
   Session visibility, capabilities, related media and client preferences match
   Python, including endpoints that return empty results. Bitrate tests cover
   5,000,000 bytes and midstream logout. Live SyncPlay remains unverified.
   The [route inventory](route-coverage.md) records all 130 manifest operations
   in the signed `media` test worker: 43 native and 87 Jellyfin, including
   aliases. Host admission checks both variants; `probe` intentionally excludes
   native content-ticket issuance. The final six GETs cover images through 8 MiB
   and HLS delivery for an existing session. [HLS credential differences](progress-dispatch.md#jellyfin-images-and-hls-525374d2c)
   block full parity: the Host selects the first nonempty `api_key`, Python the
   last, and login-only requests return different 401 details. PlaybackInfo
   now creates a 240p package from a synthetic MP4. Both aliases deliver
   decodable audio and video, and stop cleans up after replacement. Master
   and variant playlists match Python after scoped links are normalized for
   the single-segment 320×240 CPU profile. The worker checks H.264 and AAC
   properties before advertising 510,400 bit/s. A ten-second Jellyfin fixture
   matches all three Python playlists and decodes six segments across 360p and
   240p. Explicit switches in both directions preserve timing across replacement;
   live adaptive selection remains unverified. Across 22 SIGKILL
   interruptions, recovery removes incomplete issuance, preserves committed
   bindings and finishes interrupted stops before serving. After a lost reply,
   replacement or explicit preparation reclaims the expired slot without private
   client lookups. Independent four-hour package and ticket lifetimes and the
   12-hour idle boundary match Python under a controlled clock. The worker
   detaches the expired binding that Python retains. A real timer reclaims
   expired playback without requests and prunes stopped history in bounded
   batches after 30 days. Python prunes history on session creation or listing.
   Production scheduling remains unverified. Artwork delivery checks file
   integrity, viewer access and storage epochs per 16 KiB block. Jellyfin logout
   interrupts the affected transfer. Native JWT revocation blocks new requests
   but the worker cannot observe it during an admitted response.

## Wave 3 — release rehearsal and decision

* **W after I and S — storage and operations.** The disposable writer rehearsal
  recovered the original client lease in both crash cases. A replacement
  generation rejected stale commands with 409. The [signed Unix handoff](progress-dispatch.md#python--signed-unix-worker--python-3da1eab6b-dag-w)
  now repeats the [crash matrix](cross-owner.md) with four leased stores.
  Python recovered 899 ms before commit or a watched 1,000 ms after commit,
  with zero or one audit row respectively. The original lease, login and HLS
  ticket survived. The test uses advisory exclusion and separate Python test
  applications. The confined variant applies Landlock before worker startup,
  rejects an inherited writable descriptor and checks denied access to keys
  and foreign databases. It allows SQLite writes to the prepared index and
  registry files only. The Host and Python remain trusted. Independently admitted
  Hosts under one supervisor refuse a second writer during service and after
  worker death until retirement is proven. A successor at epoch 2 retains the
  client credentials. Restoring any one stale epoch blocks further admission.
  Two simultaneous Host processes yielded one successor holding all four leases
  under a fixture supervisor lock acquired before grant publication. The loser
  left the winner's evidence intact. Production must supply this external lock;
  the provider mutex is process-local. [Supervisor death during publication](progress-dispatch.md#supervisor-death-during-publication)
  leaves partial evidence intact and blocks admission pending manual review.
  A complete grant witnessed before Register can be retired explicitly after
  both processes exit and all four records agree. A separate orderly rehearsal
  starts the source-tree Python service CLI before and after Rust. HTTP clients
  retain their JWT, Jellyfin login, playback lease and HLS bytes. Audit triggers
  confirm one Rust update. One HTTP client uses the same loopback address through
  sequential Python and Rust binds, with a brief refusal window between owners.
  An idle read-only connection keeps the validated index WAL available for
  progress reads before and after playback observation and pause. The packaged
  service also recovers 899 or 1,000 ms after Rust dies
  on either side of commit. Killing Python between requests and reopening the
  stores preserves the original session. A test-only SQLite wrapper pauses the
  first Python service before or after commit. Rust and the unmodified returning
  CLI recover the original or committed row, respectively, without replay.
  A supervisor-owned loopback proxy stays bound across both transfers. It drains
  admitted GETs and returns eight local 503s, including four progress mutations
  that never reach an owner. A second rehearsal holds admitted Python and Rust
  writes before commit and before reply. Ownership remains exclusive until
  the reply completes. Six rejected mutations leave no audit records. The
  backend still rebinds. A separate HTTP frontend keeps one sequential HTTP/1.1
  client connection open across both transfers and opens fresh connections to
  each backend. It rejects six mutations without replay. The test supervisor
  closes admission on observed backend exit and verifies retirement before
  restarting. Missing retirement evidence or exhausting the two-restart budget
  keeps admission closed. A separate rehearsal persists the fixed launch sequence
  across supervisor processes. Only one contender reserves the last slot. Missing
  or inconsistent history and a reservation without retirement block admission.
  After frontend failure during a Rust write, the replacement refuses requests
  until the driver confirms ownership and reads back the outcome (875 ms after
  rollback or 1,000 ms after commit). Clients reconnect without replay. The
  address is briefly unbound. With the driver and Host alive, ordered frontend
  and worker termination yields the same two recovery outcomes. Withholding
  the retirement snapshot prevents Python takeover. On supervisor loss between
  requests, the frontend closes admission while Python retains the writer lock
  and remains reachable on private loopback. The charged reservation blocks
  takeover until a surviving witness verifies shutdown and manually records
  retirement. When the supervisor exits during an admitted Python write, the
  frontend rejects new mutations while the original write finishes. The witness
  checks the 875 ms result and shutdown before recording retirement. Missing
  shutdown evidence blocks takeover. For a stalled write, the fixture returns
  504 after one second and keeps admission closed. A trusted witness must reap
  the backend and reconcile the attempt log, audit and progress row before
  retirement. Missing evidence blocks takeover. Recovery without a witness or
  with a backend that cannot be terminated remains open. Drain encoders,
  revoke grants, stop and reap the previous process, enforce filesystem isolation,
  then reopen. Require one writer and recover committed state on either side of
  the commit boundary. Keep writes disabled if retirement cannot be proved.
* **D after I — deployment owners.** On authorized staging hardware exercise
  physical Kodi across expiry, HTTPS redirects, audio/display removal, sustained
  hardware HLS and controlled Jellyfin failure and recovery. Capture latency,
  cleanup and credential containment. Recheck [browser cookie boundaries](browser-cookie.md).
* **A after B and L — deferred owner review.** Select the release variant,
  resolve the 12 issues and five sign-off findings, then record K-media,
  B1 and consumer acceptance. The provisional branches can run in parallel.
* **C after A, G, W and D — release owners.** Check the pilot still applies,
  confirm all nine findings closed for the exact release inputs and obtain
  deployment authorization. Stop Python writes before granting Rust ownership.
  On scope drift, duplicate effects or recovery failure, halt admission and
  return ownership to Python only after proving Rust has stopped.

## Reproduce the local checks

From the repository root use the [media test prerequisites](../media-intent.md).
Keep HEAD stable during capture. The provenance command in the linked report
should currently return 1; it must never rewrite the baseline.
On GitHub, manually dispatch **Media intent** with `admission` enabled to
run the full candidate generation and admission check. Routine pushes run
the synthetic Host regression and the endpoint compiler unit tests.

```sh
make media-candidate-test
python -m unittest discover -s ozma-controller/gate/int1 -p 'test_*.py'
python -m pytest -q tests/unit/test_media_ticket_authority.py
make media-parity-test
make media-confined-owner-test
```
