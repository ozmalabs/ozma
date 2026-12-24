# Engine 24: Linux x64 libnode >= 24 for the existing Rust host

Scoped investigation under `js_runner/conversation/engine24/` only. The
existing 1.0.63 `npm-loader.js` (installed with `--omit=optional`) now runs under
the **unmodified** `../../host` Rust sources linked to a prebuilt Node 24
shared library. No Node source build was performed; the host bridge rebuild is
~0.9 s.

**Result: feasible with `@scriptc/libnode-linux-x64-gnu@0.6.0` plus official
Node v24.22.1 headers.** All 10 automated checks pass in an isolated
`unshare -Urn` run with no credentials, no login, and no external Copilot
executable.

## Portable source-demo build (`portable.sh`)

[`portable.sh`](portable.sh) is standalone for the extracted source-demo tree
(it expects the existing host sources at `../../host`, i.e.
`conversation/engine24/` beside `host/`). It has **no `/tmp/opencode`
dependency** and does not install or edit anything system-wide.

```sh
bash portable.sh /absolute/path/to/new-build-dir
```

- Accepts exactly one argument, `ABS_NEW_BUILD_DIR`: must be absolute and
  either not exist yet or be an empty non-symlink directory. Existing non-empty
  directories, files, symlinks, relative paths, missing parents and extra
  arguments are refused before downloads/temp work start, without modifying or
  deleting anything. No output directory is ever deleted.
- Downloads the fixed tarball URLs and verifies the pinned libnode tarball
  SHA-512 SRI `sha512-uXMo...` and SHA-1, the manifest file hashes plus pinned
  `libnode.so.137` SHA-256 `60cdfb20...`, and the official Node v24.22.1
  headers SHA-256 `322e0a27...` and header version/ABI `24.22.1`/`137`.
- All downloads, headers, Cargo target output, CXX wrapper and a private HOME
  live in a `mktemp` directory under `TMPDIR` and are removed on exit (trap
  only removes that private `mktemp` directory, guarded by name pattern).
- Preserves the caller's Rust/rustup toolchain: child builds use `env -i` with
  a private `HOME` but retain `PATH`, `CARGO`, `RUSTC`, `RUSTDOC`,
  `RUSTUP_TOOLCHAIN`, and `CARGO_HOME`/`RUSTUP_HOME` from the caller or
  inferred from the original `HOME` (`.cargo`/`.rustup`). Cargo uses
  `--locked --release --offline` against `../../host/Cargo.toml` unmodified;
  a private `CXX` wrapper appends `-std=c++20` for Node 24 headers.
- Output layout:

```text
ABS_NEW_BUILD_DIR/
  ozma-js
  libnode24/
    libnode.so.137
    LICENSE
    SCRIPTC_LICENSE
    THIRD_PARTY_NOTICES
    manifest.json
    package.json
```

- The host binary has an absolute RUNPATH to `ABS_NEW_BUILD_DIR/libnode24`, is
  verified with `--version` (`v24.22.1`), `process.versions` (`24.22.1`, ABI
  `137`), and `ldd` resolving `libnode.so.137` from that output directory.
  The unused scriptc bridge and the Copilot package are not included.
- Test in a simulated extracted tree (`host/` + `conversation/engine24/`):

```sh
python3 tests/test_portable.py
```

It checks refusal safety (sentinel preservation for non-empty/file/symlink
paths), private temp/HOME cleanup, unmodified copied host sources, pinned
runtime hash, runtime version/ABI, and RUNPATH/ldd resolution. Requires network
access to the two pinned HTTPS URLs plus `cargo`/rustup, `g++`, `ar`, `curl`,
`tar`, `python3` and bash. Passed in ~3.6 s on this host.

## Selected prebuilt libnode

- Package: `@scriptc/libnode-linux-x64-gnu@0.6.0` (latest at investigation)
- Tarball: <https://registry.npmjs.org/@scriptc/libnode-linux-x64-gnu/-/libnode-linux-x64-gnu-0.6.0.tgz>
- Tarball size: 48,556,313 bytes
- SHA-1: `454fe1510693dbf1470dde6ab431b5f582fe87d2`
- SHA-512 SRI: `sha512-uXMoQ1c5qd5VRU+x77Dry6E822/efwG7FONR7F7IUycjB2Th2VpmedeVVPcM3puHUcTBCnSm9dVuw52omC2AJw==`
- Registry metadata: published 2026-12-15, repository
  `github.com/vercel-labs/scriptc`, license `SEE LICENSE IN LICENSE`, npm
  trusted publisher `GitHub Actions`, SLSA provenance URL and two registry
  signatures listed. Metadata is recorded in
  [`results/registry_metadata.json`](results/registry_metadata.json); registry
  signatures/attestation were **not** independently Sigstore-verified here.
- Extracted files (7): `libnode.so.137`, `libscr_node_bridge.so`,
  `manifest.json`, `package.json`, `LICENSE`, `SCRIPTC_LICENSE`,
  `THIRD_PARTY_NOTICES`. Both ELF SHA-256 hashes match `manifest.json`.
- Embedded Node: **v24.22.1**, module ABI **137**, V8 13.6.233.17-node.58,
  N-API 10 (confirmed at runtime via `process.versions`).
- Compatibility: SONAME `libnode.so.137`; exports `node::Start(int, char**)`
  (`_ZN4node5StartEiPPc`); NEEDED only `libdl.so.2`, `libm.so.6`,
  `libpthread.so.0`, `libc.so.6`, `ld-linux-x86-64.so.2` (`libstdc++` is
  statically linked); highest GLIBC symbol version **2.28**, matching the
  manifest's `minimumGlibc` 2.28. Test host is Ubuntu glibc 2.39, g++ 13.3.
- No headers are shipped in the npm package. The GNU-compatible bridge,
  `libscr_node_bridge.so` (scriptc bridge ABI 22), is unused by this host.
- npm registry `_nodeVersion` is 24.22.3 (the publisher's npm CLI Node), while
  the library string, manifest and matching headers are all **24.22.1**.

## Headers

Official headers from <https://nodejs.org/dist/v24.22.1/node-v24.22.1-headers.tar.gz>
were downloaded privately and verified against `SHASUMS256.txt`:

- SHA-256: `322e0a27db9088093ab8347bdc8c7e0aaa21dc9ed548390bf06b394494c09267`
- `include/node/node_version.h`: 24.22.1, `NODE_MODULE_VERSION 137`

The header tarball layout puts `node.h` in `include/node/`, so `OZMA_NODE_INCLUDE`
points at that directory. `../../host/build.rs` checks `<include>/node.h` and
passes `-I <include>`, so no host source change is needed.

## Host build (sources unmodified)

```sh
bash scripts/build_host.sh
# equivalent:
# CXX=/tmp/opencode/ozma-engine24/cxx-cxx20.sh \
# CARGO_TARGET_DIR=/tmp/opencode/ozma-engine24/cargo-target \
# OZMA_LIBNODE=/tmp/opencode/ozma-engine24/pkg/extracted/package/libnode.so.137 \
# OZMA_NODE_INCLUDE=/tmp/opencode/ozma-engine24/pkg/headers/node-v24.22.1/include/node \
# cargo build --release --offline --locked \
#   --manifest-path ../../host/Cargo.toml
```

- Node 24 headers require **C++20**; the unmodified host `build.rs` passes
  `-std=c++17`, which fails with `v8config.h:13: #error "C++20 or later required."`.
  A private `CXX` wrapper appends `-std=c++20` after the build-script flags.
  No `../../host` file was edited. Adopting Node 24 natively later requires
  updating that flag in host `build.rs`.
- Output binary:
  `/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js` (443,232 bytes,
  SHA-256 `39fc8a2de280e91d00d836e330ab744b9b95f5ecbeac6464a69b75676b46ca8f`).
- ELF: `NEEDED libnode.so.137`, RUNPATH
  `/tmp/opencode/ozma-engine24/pkg/extracted/package`, `ldd` resolves the
  private library.
- All 24 non-`target/` files in `../../host` match the pre-work SHA-256
  baseline in [`results/host_sources_baseline.json`](results/host_sources_baseline.json).
- `../../host/target` was not used; `CARGO_TARGET_DIR` is private.

## Unmodified Copilot 1.0.63 loader verification

Package root: `/tmp/opencode/ozma-js-newer/node_modules/@github/copilot`
(316 files, tree SHA-256
`067ea5edc3979a266acf42298ea95308a5cb38a4c5df073807c6b5d2a29657f9`,
unchanged before and after every run). Entry hashes still match:

| File | Bytes | SHA-256 |
|---|---:|---|
| `index.js` | 16,030 | `b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d` |
| `app.js` | 9,904,363 | `4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03` |
| `npm-loader.js` | 1,310 | `75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b` |

Optional packages `@github/copilot-linux-x64` and
`@github/copilot-linuxmusl-x64` are absent; under the embedded host
`import.meta.resolve` returns `ERR_MODULE_NOT_FOUND` for both. Thus the
loader's platform-binary branch is skipped and Node 24 passes its version gate
(`process.versions.node` is 24.22.1), so it imports `./index.js`.

All runs used `unshare -Urn`, only loopback brought up, no default route,
external connect denied (`ENETUNREACH`), closed proxies with loopback
`NO_PROXY`, a disposable `HOME`/`TMPDIR`/work directory, fixed minimal
environment with no credential variables, and `COPILOT_OFFLINE=true` /
`COPILOT_AUTO_UPDATE=false`.

### Version and help

```text
$ ozma-js .../@github/copilot/npm-loader.js --version
GitHub Copilot CLI 1.0.63.
Run 'copilot update' to check for updates.
exit 0, stderr 0 bytes
```

- `--version` and `--help` both exit 0 with empty stderr and are
  **byte-identical** to running the same host against direct `index.js`.
- `--help`: 14,033 stdout bytes, SHA-256
  `1d5f4d3d9d5b6f7007b6d8e4881f2e7eb079f90a533c9cf13b556bc994cf3f30`,
  starts `Usage: copilot [options] [command]`.
- `strace -f -e trace=execve` for both `--version` and `--help` shows exactly
  **2** `execve` calls, both the same `ozma-js` host binary. No `node`, `bun`,
  `copilot` or other path is executed. The second call is the 1.0.63
  `index.js` wrapper re-invoking `process.execPath` (our embedded host) for
  its non-prompt path.

### Noninteractive execution proof (`-p`, synthetic loopback BYOK)

Using the documented account-free BYOK environment
(`COPILOT_PROVIDER_BASE_URL` at ephemeral `127.0.0.1`, `COPILOT_PROVIDER_TYPE=anthropic`,
`COPILOT_MODEL=claude-sonnet-4.6`, `COPILOT_OFFLINE=true`,
`COPILOT_AUTO_UPDATE=false`) against a synthetic Anthropic Messages server:

```text
ozma-js .../@github/copilot/npm-loader.js -p "Reply OK" \
  --disable-builtin-mcps --no-auto-update --model claude-sonnet-4.6
```

- Exit 0, stdout contains reply `OK`, stderr contains local usage stats only;
  no `/login` prompt.
- Exactly **1** provider request: `POST /v1/messages`, model
  `claude-sonnet-4.6`, `stream: true`, `messages: 1`, **no auth headers**.
  No GitHub/provider token was set.
- Log markers: `Running in offline mode` and
  `Using custom provider: type=anthropic`.
- While the request was blocked, the process tree had **1** process:
  `exe_basenames: ["ozma-js"]`, cmdline entry `npm-loader.js`, exe SHA-256
  equal to the host binary, `libnode.so.137` mapped, no credential env.
  Copilot-related mappings were only the package's own `runtime.node` prebuild
  addon and disposable-home `session-store.db-shm`; `external_copilot_binary_seen:
  false`, `native_copilot_mappings: 1` (the addon).
- Disposable home had 7 files created; `trustedFolders` was not persisted;
  work directory remained empty.

### Automated checks

[`tests/verify.py`](tests/verify.py) re-execs itself under `unshare -Urn`,
verifies package/headers/ELF/host/copilot hashes and runs the cases above,
writing [`results/verification.json`](results/verification.json). 10/10 checks
passed (~8 s):

1. user/network namespace isolation
2. npm package SRI/shasum/manifest hashes
3. official Node 24.22.1 headers hash/version
4. libnode ELF symbol/ABI/glibc floor
5. unmodified host sources + private target build
6. Copilot 1.0.63 unmodified + omit-optional state
7. embedded Node version/ABI + optional modules absent
8. loader version/help exit 0/empty stderr/bytes equal direct index
9. strace execve only `ozma-js` for loader version/help
10. `-p` loopback provider session, no login, no external binary

Run from this directory:

```sh
bash scripts/build_host.sh   # downloads/verifies into /tmp/opencode/ozma-engine24 if absent
python3 tests/verify.py      # writes results/verification.json
```

Requires Linux x86-64, `cargo`, `g++`, `ar`, `unshare`, `strace`, Python 3,
and the existing `/tmp/opencode/ozma-js-newer` install described in
`../../session/newer/README.md`.

## Documented limitations and exact boundaries

- **Headers are not in the npm package.** `@scriptc/libnode-linux-x64-gnu@0.6.0`
  has no `include/`; building requires a second matching header artifact. This
  used official Node v24.22.1 headers verified against `SHASUMS256.txt`.
  Mixing headers from another Node version is untested/unsupported.
- **C++20 requirement vs unmodified host `build.rs`.** Direct unmodified build
  fails (`-std=c++17`); the private `CXX` wrapper resolves it for verification.
  Native Node 24 adoption needs a host `build.rs` change later (not made here;
  RC1 untouched).
- **Loader native-binary branch must stay disabled.** With `--omit=optional`
  and glibc, `@github/copilot-linux-x64` is absent and the loader falls back to
  `index.js`. If optional platform packages are installed, the unmodified loader
  would execute that external native binary instead; that path was not tested
  and was intentionally avoided to meet the no-external-executable constraint.
- **Self re-exec of `process.execPath`.** `--version`/`--help` cause the Copilot
  `index.js` wrapper to re-exec the embedded host binary (2 execve calls, both
  `ozma-js`). `-p` ran in one process. Process policies must permit host
  self-exec for the non-prompt wrapper; no external Copilot executable appears.
- **Third-party prebuilt distribution.** `libnode.so.137` is a stripped Node
  24.22.1 shared build from the scriptc package, not an official Node.js or
  distro package. Only Ubuntu glibc 2.39/x64/g++ 13.3 was tested; other
  environments, older glibc, musl and other architectures are untested. No
  Node source build was performed. The scriptc bridge `libscr_node_bridge.so`
  was not used or qualified.
- **Binary RUNPATH is private.** The built host points at
  `/tmp/opencode/ozma-engine24/pkg/extracted/package`; moving/removing that
  directory breaks the binary. It is evidence tooling, not a redistributable
  artifact.
- **Synthetic scope.** Provider verification is one deterministic synthetic
  Anthropic Messages loopback request in `-p` mode; no real inference, account,
  login, token, tools, interactive TUI/multi-turn, ACP, update or performance
  claim. Help/version output does not establish general application equivalence.
- **Licensing.** Package `LICENSE` is Node.js MIT plus bundled third-party
  licenses; `libscr_node_bridge.so` is Apache-2.0 (`SCRIPTC_LICENSE`). Check
  notice/redistribution obligations before shipping any runtime.
- **No system/config/RC1 changes, no commits.** All new repo files are under
  this `engine24/` directory; scratch downloads/extractions/build output are
  under `/tmp/opencode/ozma-engine24`; no system package install or config edit
  was made; no sibling/RC1 sources were modified.

## Files

| Path | Purpose |
|---|---|
| `README.md` | Findings, boundaries, reproduction |
| `portable.sh` | Standalone source-demo builder into `ABS_NEW_BUILD_DIR` (pinned hashes, private mktemp/HOME, rustup preserved) |
| `scripts/build_host.sh` | Private prebuilt/header verification and unmodified-host build |
| `tests/verify.py` | Isolated end-to-end verification harness (re-execs under `unshare -Urn`) |
| `tests/test_portable.py` | Extracted-tree end-to-end test for `portable.sh` (refusal safety, cleanup, runtime) |
| `results/verification.json` | Generated check results, hashes, version/help/strace/proc/provider evidence |
| `results/registry_metadata.json` | Sanitized npm registry metadata snapshot (SRI/shasum/attestation listing) |
| `results/host_sources_baseline.json` | SHA-256 baseline of the 24 existing non-`target/` host files |
