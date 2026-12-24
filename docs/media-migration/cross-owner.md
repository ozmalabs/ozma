# Disposable Python → Rust → Python owner rehearsal

Run from the checkout root on Linux with Rust 1.89+ (`File::try_lock`), Cargo,
the packaged media service's Python dependencies, FFmpeg with libx264 and
ffprobe. The focused tests need only Python and pytest. They never launch a
service, invoke Cargo or require a compiled binary.

```sh
export PATH="../ozma/.venv/bin:$PATH"
CARGO_BUILD_JOBS=2 CARGO_NET_OFFLINE=true make media-cross-owner-test
```

For a custom target directory pass `--helper /absolute/path/to/debug/cross_owner_fixture`
pointing to the trusted binary just built. There is no root, data source, SQL,
credential or workload option. The binary is auto-discovered in the offline
parity crate only. No production service loads or registers it.

## Optional Landlock confinement

Run both crash paths with the actual Rust SQLite writer confined to a private
index directory for filesystem writes:

```sh
CARGO_BUILD_JOBS=2 CARGO_NET_OFFLINE=true make media-confined-owner-test
```

This requires Linux Landlock ABI 3 or newer, procfs and a supported 64-bit
target (x86-64, AArch64 or RISC-V). The fixture uses Linux syscall numbers
for these targets. A missing or blocked syscall, unsupported ABI or missing
denial proof fails the run. No elevated privileges or fallback are used.
The default command runs without Landlock. The marker binds the requested mode.

Only `--confined` changes the disposable layout. After setup and before scan,
the driver rewrites `OZMA_MEDIA_INDEX_PATH` in the generated `media.env`
to `index/media-index.sqlite` under the same root. Scan, both packaged Python
owners and Rust use that one path. No database or sidecar is copied or moved.
The driver also sets `OZMA_MEDIA_TICKET_KEY_FILE=<root>/state/media-ticket.key`
for the service to provision on startup. The normal rehearsal still uses
`state/media-index.sqlite` and leaves the separate ticket key disabled.

The first Python owner issues one native `ozma_media_content` cookie. The
driver clears the client's cookie jar and checks both before handoff and on
the fresh successor client before login: anonymous content must return 401,
and the original cookie alone must return 200 with the synthetic clip's SHA-256.
The ticket key must retain its identity, change time and contents through
restart. Success sets `original_media_cookie_recovered` in each confined case.

Landlock leaves previously opened descriptors usable. The driver first passes
a writable foreign sentinel descriptor deliberately and requires silent exit
76. For the real launch the descriptor remains inheritable in Python, but
`close_fds=True` removes it. Rust checks `/proc/self/fd` before opening the
fixture: only null stdin and the two output pipes may be inherited.

Under the owner lock, before opening SQLite, the single-threaded Rust helper
sets `no_new_privs` and applies a Landlock rule allowing file writes, regular
file creation, truncation and file removal only under `index/`. Rust requires
the index to be the sole entry at handoff. SQLite can create and clean up its
own journal, WAL and shared-memory sidecars there. The same process must get
`EACCES` for writable open, creation, path truncation and unlink in **each**
of the control root and `foreign/`, using disposable sentinels.

Rust probes the actual `state/media-playback.sqlite`, `state/jellyfin-compat.sqlite`, `state/controller-jwt.key`,
`state/controller-master.key`, `state/media-ticket.key` and every file in the single `hls/` package,
including the master, variant playlists and segments. For each file it requires
a successful write-only open before confinement, closes that handle immediately,
then requires `EACCES` for the same open under Landlock. These opens never
create, truncate or write. The registry's WAL, shared-memory and rollback
journal paths must also deny creation or writable open if present.
Only then can Rust open the index and report all
seven denial groups with the expected transaction phase. After SIGKILL Python
checks the protected files and sentinels for unchanged identity, change time
and contents and verifies neither attempted creation succeeded. Each passing case
reports `landlock_denials_verified` and `inherited_fd_refused` as true and
lists `control`, `foreign`, `compat`, `keys`, `ticket`, `hls` and `registry` in `landlock_denial_groups`.

The boundary covers Landlock ABI 3 filesystem write rights for the Rust turn.
It leaves reads, metadata operations such as chmod, networking and the Python
owners outside its scope. The grant covers the entire index directory and
all tables in the index, including HLS session metadata. The existing SQL
and compatibility audits still apply.
The policy persists until process death; the lock and confirmed SIGKILL
remain necessary for handoff.

## Shared playback across handoff

With the Python owner stopped, SQLite checkpoints the playback registry.
Rust refuses leftover sidecars before reading it immutably. It verifies the
viewer, grant, offer, session, generation, boot ID and live monotonic deadline,
then rechecks the index grant and revision inside the write transaction.
The deadline is checked again before commit. Each crash rehearsal first
rejects four mismatched markers (viewer, grant, generation and session) and
checks the index for changes. The root lock and stopped registry are required;
these checks do not create a transaction spanning both databases.

Both commands enable the packaged service's optional `--shared-playback` setting
and verify `OZMA_MEDIA_PLAYBACK_DB` points to `state/media-playback.sqlite`.
One HTTP client retains the original bearer and lease in memory across the two
Python processes. It reconnects over loopback without logging in again. Rust
only reads the stopped registry. Python checks integrity, exact session rows including the
token digest and a logical dump across the Rust turn and successor startup.

Service restart preserves a live lease within its 60-second TTL. The successor
must observe `playing` at sequence 1 and 650 ms, refuse a competing open and a
duplicate-sequence close with HTTP 409, then accept pause and close at sequences
2 and 3. Only after close does the client reopen the same owner slot, receiving
a new session and token and the next generation. A fresh sequence on the old
session, a close using the old generation on the new session, and a read of the
old session must all return 409. The replacement stays at sequence 1 and 1000 ms
with an unchanged registry dump. After its own close, SQLite must show two
inactive, unexpired sessions: the invalidated original at 900 ms and its
successor at 1100 ms. These events leave native progress at 1750 ms after
commit or 500 ms before commit. Each case reports `shared_lease_recovered`,
`stale_commands_refused` and `replacement_closed`.

## Transfer and recovery checks

Each invocation runs `after_commit` and `before_commit` once each, with separate
roots, users, clips and indexes. There is no write retry or replay. The JSON
report gives the results for each case separately. Both follow these steps:

1. Generate a private `/tmp/ozma-cross-owner-<128-bit nonce>` root, loopback
   setup, synthetic clip, local MediaIndex, Jellyfin compatibility SQLite file
   and HLS directory with the packaged Python tools. No provider is configured.
   Log in, select the synthetic offer and POST native progress at 500/3000 ms.
   Use the same account for one compatibility login and one PlaybackInfo
   request forcing HLS. Start playback at 1234 session ticks, verify the user
   and session, and fetch the master, first variant and first MPEG-TS segment.
   Check the segment against the real FFmpeg package and retain response
   hashes in memory. Local items have no provider UserData; session ticks and
   native progress are independent.
2. Bind a private disposable marker to the nonce, index device/inode, source
   digest, local item ID, crash phase and Python timestamp. Rust must return 75 specifically
   for contention on the service root directory's exclusive advisory lock.
   Python GET must still return the seed. Stop and reap the Python process and
   hash logical SQLite dumps in memory. Install test triggers in the stopped
   compatibility database only, recording inserts, updates and deletes of
   tokens, tickets, sessions and HLS bindings. Rust rejects index triggers.
3. Under that same directory lock Rust opens only the existing index. It checks
   the local catalog item and conditionally updates one matching progress row
   in an immediate transaction to 1750/3000 ms, unwatched, with a fixed test
   timestamp. In `after_commit`, Rust commits and closes SQLite before signaling.
   In `before_commit`, Rust verifies autocommit is off after the one-row UPDATE,
   signals with the transaction still open and can only roll back if its 15 s
   deadline expires. Both cases hold the directory lock. After the expected
   signal, a competing packaged `run` must fail with the owner-lock diagnostic.
   The driver then sends SIGKILL to Rust and verifies the exit signal.
4. Check SQLite integrity, foreign keys and the exact single row. The committed
   case requires 1750 ms and a changed dump; the interrupted transaction must
   leave the entire logical dump unchanged, including the original 500 ms row
   and Python timestamp. The commit count is inferred from these checks and
   the single transaction path. Restart Python,
   authenticate as the same user and compare every field of 20 GET responses
   across four workers. Compare all other index rows, including the ready
   HLS row, and the entire compatibility dump across transfer and reopen. Negative
   probes require rejection without a marker and with the wrong marker permissions.
5. Require HTTP 401 for an invalid token on user, session and stop routes
   and an invalid ticket on the master. Reuse the original compatibility
   token, playback session and scoped ticket without another login or
   PlaybackInfo request. Require the same user, item, session position,
   binding and three response hashes. Check the single token and ticket
   hashes against SQLite and require an empty mutation log.
6. In `after_commit`, remove the package and require HTTP 404 for the
   original master. In `before_commit`, leave the package intact. Stop via
   the compatibility API in both cases. Require exactly one session update
   and one binding deletion, no active playback, package or HLS index row,
   and denial of the old playback URL. The login remains usable. Check native
   progress again and verify both stores after shutdown.

The CLI reports fixed diagnostics or exception types, never child output or
credentials. The root is removed on normal completion and handled failures.
Run on a trusted local filesystem with a trusted same-UID environment. Private
paths, single-link files, a per-run catalog identity, sidecar rejection and
fixed SQL guard against accidental targeting; they do not sandbox malicious
same-user code or hostile mounts. Advisory locks require cooperative owners.

This checks process death with an open transaction and after SQLite closes.
SQLite may keep dirty pages in memory; the drill does not force a disk spill,
compare raw database bytes, or exercise power loss, distributed fencing,
concurrent writers, sustained traffic, lease expiry, multiple real users,
full media decoding or a Rust service implementation. Compatibility auditing
starts after seed shutdown; it counts committed changes to the four tables
only. Native progress checks use final state and the constrained Rust update.
The result grants no deployment approval
or production writer qualification.
