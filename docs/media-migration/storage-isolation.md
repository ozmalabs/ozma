# Linux worker write isolation (MEDIA-STORAGE-LEASES)

`ozma-capability/tests/media_storage_isolation.rs` demonstrates a kernel
boundary for **distinct generation roots**. It complements the [Host handoff
tests](storage-handoff.md). The parent models one `media-index` grant with a
directory and a real `StorageMarker`. All files are synthetic and disposable.
There is no Host, production launcher, media worker or real store in this test.

## Reproduce and gate in CI

From `ozma-integration-20261218`, with locked dependencies cached locally:

```sh
CARGO_NET_OFFLINE=true CARGO_TERM_COLOR=always CARGO_BUILD_JOBS=2 make media-storage-isolation-test
```

The target builds first, then applies a 90-second timeout to the test run
and checks the summary for one pass and zero failures. To run Cargo directly
without the timeout or summary check:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline -p ozma-capability --test media_storage_isolation -- --ignored --exact private_root_handoff
```

Require **one passed, zero failed, zero ignored** on a dedicated Linux job.
Normal runs ignore this qualification; non-Linux builds compile zero tests.
A successful Cargo exit with zero tests provides no evidence. Use a finite CI
job timeout for the blocking pipe protocol. Run as an ordinary user with:

- Landlock enabled, ABI **3 or newer** (path truncation support, upstream
  Linux 6.2+), `PR_SET_NO_NEW_PRIVS`, `close_range(CLOSE_RANGE_CLOEXEC)`
  and seccomp policy permitting those operations and all three Landlock calls;
- `/proc/self/fd`, a re-executable test binary, and a local writable temporary
  filesystem supporting directory sync and Landlock enforcement.

The explicit Linux run fails if required controls are unavailable. There is
no fallback, privileged setup, mount change or host policy adjustment.
Verified locally as an unprivileged user on Linux x86-64, Landlock ABI 4.

## What the parent verifies

1. Prepare sibling `g1`, `g2` and `control` directories with same-UID writable
   seed files. Publish the epoch-1 marker in `g1`. Before exec, the child sets
   no-new-privileges and restricts itself to creating, writing and truncating
   regular test files under `g1`. Landlock handles the ABI 3 filesystem rights
   except read and execute. The parent stays outside the domain.
2. After the first write, the parent removes the JSON marker and verifies
   `StorageMarker::check` rejects the old grant. This simulates withdrawal;
   `g2` is still staging space. The live stale worker ignores markers entirely.
   Direct writable open, file creation, `truncate(2)` and unlink must each
   return `EACCES` in `g2` and `control`. It also appends through a held file
   and creates a new file in `g1`. Both succeed despite marker withdrawal.
3. The parent sends SIGKILL and waits for confirmed signal death **before**
   copying the synthetic state to a separate inode, publishing epoch 2 or
   starting the new worker. It reopens the late writes and the untouched
   successor seed. A fresh worker confined to `g2` verifies the copied bytes,
   updates them, and repeats the denial probes against `g1` and `control`.
4. After killing and reaping the second worker, the parent reopens both
   generations' data, checks the successor marker and epoch, verifies the
   control seed and absence of forbidden creations, then explicitly removes
   the temporary tree and verifies absence. These checks cover process death;
   they do not establish power-loss durability or safe migration of hostile data.

## Descriptor and revocation limits

Landlock does **not** retroactively revoke an already open writable file.
The launcher replaces stdin/stdout with private pipes and stderr with null,
clears the environment, and marks every fd above 2 close-on-exec in the child.
This preserves Rust's launch-error channel until exec. The test deliberately
clears `FD_CLOEXEC` on a foreign writable file in that child before the sweep.
After exec the worker counts exactly three standard descriptors plus the
temporary procfs enumeration descriptor. The protocol passes no file handles.

Rules are fixed for the lifetime of this worker. Changing a marker cannot
remove access to the original directory. Reusing that directory, renaming it
or sharing writable inodes would invalidate the handoff argument. In particular,
this layout cannot simply replace the stable bindings required by
[StorageEvidence](storage-recovery.md). The test assumes trusted paths, no
aliases, no descriptor transfers or shared mappings, and a single worker
process with no descendants. A production supervisor would need to contain
and reap all writers, prevent handle leaks and validate transferred state.
Reads, metadata changes such as chmod, IPC and general same-UID process
isolation are outside this demonstration. MEDIA-STORAGE-LEASES remains open.
