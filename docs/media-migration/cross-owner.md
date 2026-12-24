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

After the build above, run both crash paths with the actual Rust SQLite writer
confined to the disposable `state/` directory for filesystem writes:

```sh
python scripts/qualify_media_cross_owner.py --confined
```

This requires Linux Landlock ABI 3 or newer, procfs and a supported 64-bit
target (x86-64, AArch64 or RISC-V). The fixture uses Linux syscall numbers
for these targets. A missing or blocked syscall, unsupported ABI or missing
denial proof fails the run. No elevated privileges or fallback are used.
The default command runs without Landlock. The marker binds the requested mode.

Landlock leaves previously opened descriptors usable. The driver first passes
a writable foreign sentinel descriptor deliberately and requires silent exit
76. For the real launch the descriptor remains inheritable in Python, but
`close_fds=True` removes it. Rust checks `/proc/self/fd` before opening the
fixture: only null stdin and the two output pipes may be inherited.

Under the owner lock, before opening SQLite, the single-threaded Rust helper
sets `no_new_privs` and applies a Landlock rule allowing file writes, regular
file creation, truncation and file removal only under `state/`. This permits
SQLite journals, WAL and shared-memory sidecars. The same process must get
`EACCES` for writable open, creation, path truncation and unlink in **each**
of the control root and its `foreign/` sibling of `state/`. Only then can it
open the index and report the denial proof with the expected transaction
phase. After SIGKILL the driver checks both sentinels' identity, change time
and contents and the absence of both attempted creations. Each passing case
reports `landlock_denials_verified` and `inherited_fd_refused` as true.

The boundary covers Landlock ABI 3 filesystem write rights for the Rust turn.
It leaves reads, metadata operations such as chmod, networking and the Python
owners outside its scope. The compatibility store shares `state/` and is
within the grant; the existing SQL and compatibility audits still apply.
The policy persists until process death; the lock and confirmed SIGKILL
remain necessary for handoff.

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
concurrent writers, sustained traffic, playback leases, multiple real users,
full media decoding or a Rust service implementation. Compatibility auditing
starts after seed shutdown; it counts committed changes to the four tables
only. Native progress checks use final state and the constrained Rust update.
The result grants no deployment approval
or production writer qualification.
