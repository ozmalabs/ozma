# Ozma JS preview (build, sandboxed demo, source release)

This directory contains the preview orchestration for the Linux x86-64
`ozma-js` host, `ozma-run` selection runner and `libozma_dispatch.so` dispatch
addon. It does not implement or modify those sibling components. It provides:

- `build.sh` — verifies pinned npm modules and builds all three components.
- `demo.sh` — runs `ozma-run` with the exact supported CLI shape under a
  fail-closed no-network sandbox.
- `package-release.sh` — deterministic, source-only release tarball builder.
- `package-lock.json` — minimal shipped pin file with only the two verified npm
  artifacts (no third-party node binary and no external absolute path).
- `preview.py`, `preview_sandbox.py` — standard-library-only helpers.
- `tests/test_preview.py` — mock-based script tests, extracted-tarball tests,
  and a live sandbox proof.

## Prerequisites and pins

Requirements: Linux x86-64, Python 3.9+ standard library, `npm`, Cargo/Rust,
C/C++ build tools for the host, `g++`/`ar`, `libseccomp.so.2`, and a kernel
with Landlock network rules (ABI >= 4; older kernels use a stricter seccomp
fallback as described below). No GitHub or Copilot account is used. Build,
demo and test paths are resolved relative to this directory or `TMPDIR`; there
are no external hard-coded temporary or workspace path dependencies.

Pinned npm modules, versions, SHA-512 SRI values and SHA-256 hashes match
`../demo.sh`. They are shipped in this directory's minimal
`package-lock.json`, which contains only these two npm artifacts:

| module | version | verification |
|---|---|---|
| `@github/copilot` | `0.0.369` | tarball `sha512` SRI from `preview/package-lock.json`, then `index.js` SHA-256 `8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf` |
| `@kungfu-tech/libnode-linux-x64` | `22.22.3-kf.4` | tarball `sha512` SRI from `preview/package-lock.json`, then `libnode.so.127` SHA-256 `835aaf1749fa8700ff2b636c3acf42d2becc6244d0069326ad116e7eea288bf6` |

`build.sh` resolves the shipped relative lockfile (`preview/package-lock.json`)
entries, refuses non-HTTPS/non-registry URLs or credentials in URLs, downloads
tarballs with proxies disabled, verifies each tarball's `sha512` SRI **before**
invoking `npm install`, then installs with `--ignore-scripts --offline` using
private empty npm config files and a private HOME/cache. It verifies the
installed package versions and the final `index.js` and `libnode.so.127` hashes
before any build uses them. No ambient npm tokens, `~/.npmrc`, or login state
are passed. The tarball SRI is checked on every build; an existing
`out/node_modules` is not trusted or reused without a fresh verified install.

The resulting `OZMA_LIBNODE` is the absolute path

```
<OUT>/node_modules/@kungfu-tech/libnode-linux-x64/dist/node/libnode.so.127
```

which is the same module-relative path as `../demo.sh`, pointing into the
preview output layout so the host's absolute `RUNPATH` remains valid. If `OUT`
is moved, rebuild.

## Build

```sh
bash build.sh --out "$PWD/out"
```

Output layout (not inside the source tarball):

```
OUT/ozma-js                         host binary
OUT/ozma-run                        selection binary
OUT/libozma_dispatch.so             dispatch library
OUT/dispatch/preload.cjs            dispatch preload
OUT/node_modules/...                verified pinned npm modules
```

### Output directory ownership and path safety

`build.sh` and `preview.py fetch-modules` will only write into an output
directory that is either **new/empty** or **owned by a prior preview build**,
identified by the regular marker file `.ozma-preview-build.json` containing
`{"owner": "ozma-js-preview", "schema": 1}`. A non-empty directory without that
marker is refused before downloads, temporary files or builds start; so are
marker-owned directories containing unowned entries, foreign `node_modules`,
or pre-existing staging/backup names. Nothing in a refused directory is
replaced or deleted, and a sentinel beside an unrelated `node_modules` remains
byte-for-byte unchanged.

Symlinks are refused for the output directory itself, the marker, every owned
top-level artifact, `node_modules`, `dispatch`, `preload.cjs`, and dispatch
entries. npm staging and replacement backups use unique private directories
from `tempfile.mkdtemp` (staging beside `OUT`, downloads under the private work
directory), never predictable names inside `OUT`; only directories created by
the current invocation are cleaned up, and an old `node_modules` is moved to a
unique backup only for a marker-owned prior build and restored if placement
fails. `build.sh` re-validates ownership before installing artifacts and
refuses symlink artifact targets.

Default `--out` is `preview/out`. Every Cargo build uses `--locked --release`
and a separate `--target-dir` under a private temporary directory
(`targets/host`, `targets/selection`, `targets/dispatch`) created under
`${TMPDIR:-/tmp}` and removed on exit along with temporary HOME, npm cache and
logs. Each build receives the same absolute `OZMA_LIBNODE` and derived
`OZMA_NODE_INCLUDE`; build environments are minimal (`env -i`) and do not carry
registry tokens or credentials.

Offline Cargo is attempted first (`--offline`, `CARGO_NET_OFFLINE=true`). If
offline resolution fails because dependencies are absent, the build fails with
an actionable error. Network dependency retrieval happens only when `--online`
is explicitly passed, and even then offline is tried first. The builder never
automatically retries online.

Sibling source layout expected under `js_runner/`: `host/Cargo.toml`
(`ozma-js`), `selection/Cargo.toml` (`ozma-run`), `dispatch/Cargo.toml`
(`libozma_dispatch.so`), and `dispatch/preload.cjs` (also accepted at
`dispatch/src/preload.cjs`). Both crates must carry `Cargo.lock`.

## Preview demo and allowed modes

```sh
bash demo.sh --version
bash demo.sh --help
bash demo.sh --interactive
bash demo.sh                     # same as --interactive
```

Only three entry modes exist, and arbitrary entry arguments are rejected:

- `--version` → `ENTRY --version`
- `--help` → `ENTRY --help`
- `--interactive` or no mode → `ENTRY` with no arguments

`demo.sh` accepts `--disable` (passed before `ENTRY`), opt-in `--low-memory`
(also passed to `ozma-run` before `ENTRY`, independent of `--disable`), and
controls stats: `--stats` is passed by default, `--no-stats` omits it. Stats
output is relayed without being dropped; in noninteractive mode stdout/stderr
remain separate, and in interactive mode stderr (where `ozma-run --stats`
reports) is relayed separately from the PTY stdout. `--usage` shows the preview
script's own help so `--help` can remain the Copilot mode. Any other flag,
positional argument, or account/login command is rejected. `demo.sh --out DIR`
runs an existing build layout; without `--out`, `demo.sh` builds into private
temporary storage and deletes it on exit.

The exact `ozma-run` invocation built for every run is:

```
ABS/ozma-run --host ABS/ozma-js \
  --preload ABS/dispatch/preload.cjs \
  --addon ABS/libozma_dispatch.so \
  [--stats] [--disable] [--low-memory] \
  ABS/node_modules/@github/copilot/index.js [--version|--help]
```

(All four paths are resolved absolute paths inside the verified output layout;
the entry has no extra argument in interactive mode.) `preview.py run` verifies
the layout, executable bits, module versions, entry hash and libnode hash on
every invocation before spawning.

Runtime isolation mirrors `../demo.sh`: minimal environment (`env -i`
equivalent) with only `HOME` in a private 0700 temp home, private `TMPDIR`,
private work directory, XDG directories under that home, `PATH=/usr/bin:/bin`,
`TERM=xterm-256color`, `LANG=C.UTF-8`, `COPILOT_AUTO_UPDATE=false`,
`COPILOT_OFFLINE=true` and loopback-closed HTTP/HTTPS proxies. No credential
variables, shell startup files, or user config are inherited. The temporary
root is created under `${TMPDIR:-/tmp}` and removed on normal exit, error, or
signal. Proxy settings are not a sandbox; the actual enforcement is described
next.

### Mandatory no-network CLI sandbox (fail closed)

After package retrieval and build, every CLI execution—`--version`, `--help`,
and interactive—is started through `preview.py sandbox-exec`, which installs
the sandbox before `execve`:

1. **libseccomp via Python stdlib `ctypes`** (`preview_sandbox.py`): seccomp-bpf
   rules deny `socket` and `socketpair` for `AF_INET`, `AF_INET6`, `AF_PACKET`
   and `AF_VSOCK` with `EPERM`, and deny `io_uring_setup`. `AF_UNIX` is allowed.
2. **Landlock network rules** (ABI >= 4): an empty ruleset handling
   `LANDLOCK_ACCESS_NET_CONNECT_TCP | LANDLOCK_ACCESS_NET_BIND_TCP` denies TCP
   connect/bind for the process and all descendants, even on a pre-existing
   TCP file descriptor, while leaving `AF_UNIX` socketpair/bind/listen/connect
   working. Plain seccomp cannot inspect `sockaddr`, so Landlock provides the
   connect denial without breaking Node Unix sockets.
3. **Fail closed**: if libseccomp is unavailable, rule creation/load fails,
   `PR_SET_NO_NEW_PRIVS` fails, or Landlock reports an unexpected error, the
   wrapper exits 125 and never execs the command. On kernels without Landlock
   network support (ABI < 4), seccomp additionally denies `connect` and `bind`
   globally; that remains closed but may make AF_UNIX client connect fail.
   No unprotected fallback exists.

The filter is installed in the wrapper before `os.execve`, so `ozma-run`, the
host, Node/libuv and all children inherit it. The runtime also closes extra
file descriptors (`close_fds`, no `pass_fds`). The interactive PTY is
allocated by the preview, not inherited from the caller, and the caller's stdin
is never forwarded to the child.

### No account input / controlled PTY

`--version` and `--help` run noninteractively with stdin `/dev/null`, a 60s
timeout, and no PTY requirement. Interactive mode always allocates its own
controlled PTY and fails with a clear message if PTY creation fails (use
`--version` or `--help` on such a system). It:

1. starts at 40×120, waits for the original confirmation prompt,
2. resizes the PTY to 32×100 and observes the redraw,
3. sends Ctrl+C (`0x03`) and exits after at most two interrupts (kills the
   process group after a bounded timeout if it does not exit),
4. never reads or forwards user/account keystrokes.

A summary JSON line (`ozma preview PTY: ...`) is printed to stderr. The demo
returns nonzero for timeout, missing prompt/redraw, or non-clean exit. The
interactive flow is a startup preview only: do not sign in or approve tools.
No account workflows are enabled.

### Sandbox proof test

`tests/test_preview.py` includes a live proof (`NoNetworkSandboxTests`) that
runs a child through the same `sandbox-exec` wrapper and asserts:

- `socket(AF_INET)` and `socket(AF_INET6)` fail with `EPERM`;
- an inherited `AF_INET` socket cannot `connect` (`EACCES` from Landlock, or
  `EPERM` from the older-kernel seccomp fallback);
- `AF_UNIX` socketpair and `AF_UNIX` connect/send to a parent Unix listener
  still work;
- missing libseccomp fails closed via `SandboxError`.

## Source-only release tarball

Invoke once all sibling components are ready:

```sh
bash package-release.sh --out ./ozma-js-preview-source.tar.gz
```

The builder walks only `host/`, `selection/`, `dispatch/` and `preview/` using
an explicit source allowlist (extensions/basenames plus required files),
skipping hidden dirs, symlinks and forbidden directories (`node_modules`,
`target`, `results`, `vendor`, `out`, `build`, `dist`, `__pycache__`, `.git`,
`.cargo`, `copilot`, `@github`) and forbidden binary/archive suffixes
(`.so`, `.o`, `.a`, `.rlib`, `.node`, `.wasm`, `.bin`, `.pyc`, `.tgz`, `.gz`,
etc.). JSON source files are included, so `selection/*.json` files required by
`include_str!` are packaged; any `results/` directory (including JSON results)
is excluded. Files over 4 MiB, NUL-containing files and binary magic/content
are rejected, so copied Copilot artifacts, vendor binaries, result JSON and
target outputs are excluded. The builder requires `host/`, `selection/` and
`dispatch/` `Cargo.toml`, Rust source, `dispatch` `preload.cjs`, preview
scripts, the shipped `preview/package-lock.json`, and adds the project `COPYING`
and `LICENSE.txt` at the archive root under the single prefix
`ozma-js-preview/`.

The archive is written deterministically (sorted paths, mtime 0, uid/gid 0,
normalized modes) and then reopened and verified: every member must be a
regular file with a relative, normalized, safe path (`ozma-js-preview/...`, no
leading `/`, no `..`, no backslashes), allowed component/suffix, no binary
content, and all required files present. No publishing or commits are done.
Build/demo scripts and the shipped lockfile resolve relative to the extracted
preview directory; temporary storage uses `${TMPDIR:-/tmp}`. There are no
external hard-coded temporary or workspace path dependencies.

## Tests with mocks

```sh
python3 tests/test_preview.py
```

The test suite is offline and uses private temporary directories and mock
components/build outputs: it checks pin constants against `../demo.sh`, shipped
lockfile contents/SRI validation and rejection behavior, sandbox proof
(network denied, Unix sockets preserved, fail-closed), mock `build.sh` with fake
`cargo`/`preview.py` for separate target dirs and offline / explicit-online
behavior, output-safety negative tests proving unrelated directories with
sentinels/foreign `node_modules`/existing staging and backup paths and
symlinked targets are refused unchanged, mock `demo.sh` runs covering allowed
modes, exact `ozma-run` argv order, `--disable`/`--low-memory`/stats control,
no credential env, private
home removal, controlled interactive PTY resize/double Ctrl+C,
package-release filtering/deterministic relative archive paths, and an
end-to-end build/demo test run from a private extracted source tarball against
mock sibling crates with no external hard-coded temporary paths. All temp
directories are removed.
