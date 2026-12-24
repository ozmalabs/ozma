# Jellyfin compatibility credentials, authorization and range delivery

Run in `ozma-media-parity` with the controller virtual environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --test jellyfin
CARGO_BUILD_JOBS=2 cargo clippy --locked --offline --test jellyfin -- -D warnings
```

## Disposable credential mutations

`tests/jellyfin/mutations.rs` runs `scripts/jellyfin_fixture.py mutations` in a
separate empty private directory. Python creates two synthetic `UserManager`
accounts, authenticates them through `JellyfinCompatibilityRuntime`, and marks
`compat.sqlite` with a random per-run ID and the authenticated viewer's ID.
This mode does not build a controller, read controller login keys or pass
passwords to Rust. The peer exchanges temporary compatibility credentials over
private child pipes. The writer is separate from the HTTP and read paths.

`src/jellyfin/mutations.rs` checks the directory and existing private regular
database file, rejects symlinks and multiple links to the file, probes the marker
read-only and rechecks it inside each immediate write transaction. The marker
guards against accidental writes in a trusted test workspace. The launcher and
Python peer are trusted; anyone able to construct the fixture can set the marker.

Rust draws 32 bytes per secret from `/dev/urandom`, encodes unpadded URL-safe
Base64 and stores SHA-256 hashes. Issuance returns only after commit. Login
lifetimes are 60 seconds to 30 days, ticket lifetimes 60 seconds to four hours.
Cleanup and limits follow Python (64 active logins and 256 tickets per user,
4096 tickets overall). Rust checks the parent login in the ticket transaction
and restricts revocation to the marked viewer. Issuance accepts nonblank item,
offer and grant IDs; delivery separately validates those bindings.

Both runtimes issue tickets against the other's login. Python checks the Rust
ticket's parent hash, viewer, item, offer and grant. Each runtime revokes the
other's credentials and observes the committed results. Login revocation removes
child tickets and stops active sessions. Injected SQLite failures cover login
and ticket insertion after cleanup, the final session update during logout,
and a deferred foreign key failure at ticket revocation commit. An independent
connection or the Python peer verifies rollback. Limit checks use synthetic
bulk rows. Eight independent Rust connections then race for the final ticket
slot. Exactly one succeeds and seven hit the per-viewer limit. Another race
issues a ticket while revoking its login. Either order must leave no child
ticket and no usable credential. Cross-runtime writes remain sequential.

### Playback session lifecycle

`cargo test --locked --offline --test jellyfin sessions::playback_session_lifecycle`
uses the same marked writer and Python's `compat_sessions` table. Each explicit
creation allocates a UUIDv4, captures the binding, truncates device fields to
128 characters and starts in `created`. Only creation inserts a row. Playing
and Progress both set `playing`, matching the Python handlers' `start=True`.
Omitted fields retain their values. Positions clamp to the known duration;
backward seeks are allowed because these events carry no sequence number.
Stop is terminal. Missing, stopped, wrong-item and mismatched-login events
return false. An event more than 12 hours after the last update retires the
idle row and returns false. Each write checks the marked viewer and active
login inside the same immediate transaction.

Python maintains a separate reference session for comparison and checks Rust's
row, ticket binding, active list and total row count after each event. Both
runtimes update sessions created by the other. The test covers duplicate starts,
pause, seek, repeated stop, late events, foreign users, another login for the
same viewer, Python and Rust revocation and expired credentials. It also races
progress against stop on two connections, checks the 32-session viewer limit
and verifies rollback of idle retirement and 30-day stopped-row cleanup on an
injected creation failure. No second session store or provider progress write
is involved. The [Unix worker tests](progress-dispatch.md) separately cover
HTTP event dispatch and catalog grant authorization.

### Attached HLS stop, logout and recovery

`cargo test --locked --offline --test jellyfin hls::` uses a private HLS root
and two marked databases. Python reserves and publishes four synthetic packages
with `MediaIndex` and attaches them through `JellyfinCompatibilityRuntime`.
After the original grant is revoked and replaced, direct FastAPI progress
returns 403. The `/emby` stop still returns 204, detaches its package and
discards the scoped index row and directory. Canonical logout returns 204 and
stops the remaining session for that login. **Logout retains its attachment,
index row and package for expiry.** The tests check the same distinction on
separate Rust targets, including a sibling login that stays active.

The opt-in `HlsFixture` checks the pinned grant separately from stop, which
requires a live matching login, viewer, session and item. Stop commits the
session transition, detachment and pending cleanup record together. Recovery
checks the original play/package pair, scope, offer and grant, discards the
ready index row and records retirement in one index transaction. It rechecks
that no session has reused the ID or path before unlinking. Only then does it
clear pending work. This is a fixture-specific retry protocol across two
databases and the filesystem; Python's handler performs best-effort removal.

The parent kills a child with SIGKILL after the index commit and before unlink.
Python confirms both database transitions and the surviving directory. Reopen
and explicit recovery remove the intended package once; subsequent recovery
and duplicate stop leave unrelated data unchanged. Linux child launches use
`/proc/self/exe` so concurrent builds can replace the test executable. Other
Unix builds use `current_exe()`.

The original cases use a fixed `hls/<32 lowercase hex digits>/master.m3u8` shape.
The stored path is compared with the derived path and never used as a deletion
target. Private directory descriptors, package device/inode, a single-link
regular file and exact run-specific playlist bytes bound removal. Tests reject
traversal, path substitution, symlinks, hard links and extra entries. Cleanup
uses individual file and empty-directory removal, without recursive deletion.
This assumes a trusted private launcher and descriptor paths (`/proc/self/fd`
on Linux).

### FFmpeg packages and scheduled expiry

`cargo test --locked --offline --test jellyfin hls::ffmpeg_logout_expiry_and_restart`
requires `ffmpeg` with libx264 and AAC, and `ffprobe` on `PATH`. Python generates
a 2.5-second synthetic video with audio and invokes `package_hls_vod` for one
360p rendition with one-second segments. It copies that verified transcode into
four private reservations, inspects each copy with `inspect_published_hls_vod`
and records directory and file identities and file digests at publication.
Python's `cleanup_expired_hls_packages` checks logout retention one second
before expiry and removal at the deadline. Like Python, Rust leaves the
compatibility attachment after expiry. Explicit stop clears the attachment.

The test drives `HlsFixture::expiry_tick` with injected UTC seconds. SQLite
persists the next allowed scan time. Each tick selects at most one expired
ready package, ordered by deadline and ID. Repeated and backward clock values
cannot select another package. A pending deletion takes priority and can be
retried immediately. The index transition and pending state commit together.
The parent kills the worker after that commit, reopens the fixture and tests
path reuse, variant and segment symlinks, hard links, changed bytes, unexpected
files and a partially removed package. A second due package waits for the next
second. Python verifies the later-expiring sibling's package before Rust stops it.

Cleanup accepts no caller-selected path. The fixed profile allows a master,
one `360p/index.m3u8` and two to eight consecutive `segment_NNNNN.ts` files.
It bounds the inventory to 4 KiB and total file reads to a 4 MiB package plus
one overrun probe per file. All remaining entries must pass identity, privacy,
link and digest checks before any unlink. A failed validation leaves pending
work for retry and can delay other packages until repaired. This is a trusted
fixture with launcher-driven ticks. Production scheduling, abandoned builds,
other ladders and hostile concurrent filesystem mutation remain outside scope.

### SIGKILL at the commit boundary

`cargo test --locked --offline --test jellyfin crash::sigkill` runs twenty
disposable cases, ten each in WAL and DELETE journal modes. The parent
checks the selected journal mode and starts the ignored `crash::writer_child`
entry point explicitly in a separate process. Only that writer installs a
barrier after all mutation SQL and immediately before `commit()`, or after
successful commit and before the method returns. The barrier signals readiness
over a pipe and cannot resume the transaction. The parent sends SIGKILL,
reaps the child and verifies the termination signal. Secrets travel over
private pipes; the barrier sends only a fixed marker. Child diagnostics are
discarded. No credential is placed in arguments, environment or test output.

Python opens SQLite first after the kill, checks integrity and all credential
and session rows, then uses a fresh `JellyfinCompatibilityRuntime` to check
authorization. Each case preserves an unrelated viewer's login and ticket.

| Operation | Before commit | After commit, before reply |
| --- | --- | --- |
| Login revocation | Login and both active tickets usable, revoked ticket retained, both sessions unchanged | Login denied, all three child rows gone, both sessions stopped at the login revocation timestamp |
| Ticket issuance | Revoked ticket retained, no new row | Revoked ticket cleaned up, exactly one new hash with the requested binding and a future expiry |
| PlaybackInfo | Neither ticket nor session added | One ticket and one session with the expected binding |
| Progress | Both sessions unchanged | Only the requested session advances and pauses |
| Stop | Both sessions unchanged | Only the requested session stops |

The parent treats issuance without a reply as uncertain. It never retries or
returns a replacement secret. The committed hash can occupy a slot until
expiry or cleanup; its original bearer secret died with the child. Between
two independent Python readbacks the parent reopens the Rust writer without
issuing a command. The credential and session snapshots must remain identical.
This checks process loss and restart with no automatic replay. It does not
provide idempotency for an explicit second request or simulate power loss.

## Direct comparisons

`scripts/jellyfin_fixture.py` imports the [ControllerEdge fixture](../../ozma-controller/tests/fixtures/media_credential_edge.py)
and reuses its setup and 19 cases for both `/Videos/{item_id}/stream`
and `/emby/Videos/{item_id}/stream`. FastAPI runs in process with the real
`JellyfinCompatibilityRuntime`, two synthetic users, random logins and tickets,
a private catalog and a 16-byte local file. The child receives a clean environment
and uses a mode-0700 temporary directory. Credentials travel through a captured
pipe and stay out of test diagnostics. No provider or running controller is needed.

For each request Rust opens `compat.sqlite` read-only and uses one transaction.
It hashes the decoded ticket, checks the item and both ticket and parent login
lifetimes and revocations, and returns the ticket's offer and grant IDs. A failed
ticket lookup allows header fallback. Only the first occurrence of each header
is inspected. If `X-Emby-Token` is nonblank, it takes precedence over MediaBrowser
Authorization even when invalid. A valid foreign identity
stops fallback and fails the catalog viewer check. The item mapping must belong
to that viewer and scope. SQLite errors propagate. Rust also requires the parent
and ticket user IDs to agree, an issuance invariant in the Python fixture.

For authorized requests Rust opens `catalog.sqlite` read-only and uses the shared
`handoff_binding_active` reader in the same transaction as the offer lookup.
The compatibility mapping and offer must both identify `jellyfin:movie`.
The fixture normalizes `Tmdb` to `tmdb` and fills in video facts from its single offer
for the shared reader. Rust checks revision, freshness, readiness, grant scope,
permissions and validity. Tickets pin both IDs. Login requests can select a
replacement grant. The test synchronizes Python and Rust with a pipe after each
batch so both observe the same committed state in the same directory.

Rust reads only `source/sample.mp4` under the private launcher directory. The
request and the index cannot supply a filename. The reader checks the regular
file's device, inode, link count, size and both path and content SHA-256 against
the launch identity and current evidence. The comparison helper collects only
the original 16-byte fixture. It shares the streaming reader described below.

The test compares all **60** statuses, response header maps and body bytes,
including JSON errors, against direct FastAPI requests. Each alias has:

| State | Cases per alias |
| --- | ---: |
| Original credential matrix, full, partial and unsatisfiable ranges | 19 |
| Grant revoked: pinned ticket 403 even with login, login alone 404 | 2 |
| Replacement: old ticket 403, login and new ticket succeed, suffix, open-ended, clamped, matching and mismatched If-Range, multiple ranges | 8 |
| Same-size content change with unchanged evidence: 404 | 1 |

Rust-only checks reject a symlink to identical bytes, reverse duplicate headers, expire the login at the
exact comparison second, restore it, revoke it while retaining its tickets, and
break the ticket schema. The test compares compatibility database bytes across the initial reads.

## Loopback HTTP

`tests/jellyfin/loopback.rs` starts a separate private fixture. Python writes
128 distinguishable 64 KiB blocks (8 MiB) and publishes their digest through
the same index. A test-only ABI 1.6 in-process capability uses the two media
credential declarations and the capability edge's Axum router. It listens on
`127.0.0.1:0`. A TCP client sends HTTP/1.1 GETs to the assigned port. Both
aliases exercise first-header denial, invalid-ticket fallback, a five-byte
range crossing a block boundary, ETag, Content-Range and 416. A valid ticket
overrides a bad header on a full GET.

The reader verifies the complete file before responding, using a 64 KiB hash
buffer and a 16 MiB fixture size ceiling. Each positioned read is at most
64 KiB. A blocking worker rechecks credentials, the selected grant and exact
offer payload before each read, and checks descriptor and path identity plus
size, modification and change times around the read. The worker sends into a
one-slot channel; the capability stream window is two. The edge and TCP stack
have additional buffers. The client requests a 32 KiB receive buffer and
pauses for 250 ms after headers. The test checks that the producer has started
but has yet to enqueue all 128 blocks, then drains and hashes the full response.

Three separate 206 requests declare three blocks each. A test-only gate holds
the producer after block one until the client has received it and the test has
changed the source in place, revoked the ticket, or revoked the grant. The
client must see EOF or reset before any byte of block two. Subsequent requests
check 404 for changed content, 401 for the revoked ticket and 403 for the
revoked grant (404 with login alone). The gate makes the cutoff reproducible;
an ungated stream can already have bytes queued when revocation commits.

These socket checks use Rust with synthetic Python state. The 60 direct
comparisons remain the Python response oracle. The harness trusts the private
directory and synthetic user list, covers one offer and does not refresh users,
address hostile filesystem races, or change production dispatch. See
[credential edge](credential-edge.md) for the separate controller routing checks.
