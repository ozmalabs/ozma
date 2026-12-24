# Disposable Python → Rust → Python owner rehearsal

Run from the checkout root on Linux with Rust 1.89+ (`File::try_lock`), Cargo,
the packaged media service's Python dependencies, FFmpeg with libx264 and
ffprobe. The focused tests need only Python and pytest. They never launch a
service, invoke Cargo or require a compiled binary.

```sh
export PATH="../ozma/.venv/bin:$PATH"
python -m pytest -q tests/unit/test_media_cross_owner.py
cargo build --locked --manifest-path ozma-media-parity/Cargo.toml --bin cross_owner_fixture
python scripts/qualify_media_cross_owner.py
```

For a custom target directory pass `--helper /absolute/path/to/debug/cross_owner_fixture`
pointing to the trusted binary just built. There is no root, data source, SQL,
credential or workload option. The binary is auto-discovered in the offline
parity crate only. No production service loads or registers it.

Each invocation runs `after_commit` and `before_commit` once each, with separate
roots, users, clips and indexes. There is no write retry or replay. The JSON
report gives the results for each case separately. Both follow these steps:

1. Generate a private `/tmp/ozma-cross-owner-<128-bit nonce>` root, loopback
   setup, synthetic clip and local MediaIndex with the packaged Python tools.
   Log in, select the synthetic offer and POST native progress at 500/3000 ms.
2. Bind a private disposable marker to the nonce, index device/inode, source
   digest, local item ID, crash phase and Python timestamp. Rust must return 75 specifically
   for contention on the service root directory's exclusive advisory lock.
   Python GET must still return the seed. Stop and reap the Python process and
   hash a logical SQLite dump of the seed index in memory.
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
   across four workers. Check the stored row again after shutdown. Negative
   probes require rejection without a marker and with the wrong marker permissions.

The CLI reports fixed diagnostics or exception types, never child output or
credentials. The root is removed on normal completion and handled failures.
Run on a trusted local filesystem with a trusted same-UID environment. Private
paths, single-link files, a per-run catalog identity, sidecar rejection and
fixed SQL guard against accidental targeting; they do not sandbox malicious
same-user code or hostile mounts. Advisory locks require cooperative owners.

This checks process death with an open transaction and after SQLite closes.
SQLite may keep dirty pages in memory; the drill does not force a disk spill,
compare raw database bytes, or exercise power loss, distributed fencing,
concurrent writers, sustained traffic, playback leases, compatibility stores,
or a Rust service implementation. The result grants no deployment approval
or production writer qualification.
