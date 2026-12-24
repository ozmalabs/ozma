# W6 I1/E1 read-contract evidence

This directory implements only **I1/E1** for the synthetic W6 read contract
described in [`ozma-web-client-intent-tiering.md`](../../../../docs/ozma-web-client-intent-tiering.md):
a browser-local synthetic L1 recorder/schema, a network-disabled Rust L2
offline replay runner, an independent oracle, and a Playwright test suite.

## What is exercised

- **Unmodified W6 site:** `fixture_extension.py` serves the existing
  `intent_pilot/index.html` and `components/` assets byte-for-byte from the
  parent directory. No site file is edited.
- **Two scoped tenants:** `north` and `south` run on separate loopback origins
  (ephemeral `127.0.0.1` ports) with separate persistent Playwright browser
  profiles. They overlap on channel labels (`a`, `b`), row IDs/revisions,
  authors, some row labels, and ARIA names, while differing in membership,
  message content, read markers, and presence.
  - `north` is a member of `a` and `b`; channel `b` is a valid **empty** view.
  - `south` is a member of `a` only; channel `b` returns **403 denied**.
  - Both tenants have edited, deleted, added events, a `older` cursor boundary,
    and cached return without a request.
- **Read-only guards:** the fixture server seeds read markers, presence, and a
  mutation log. Tests assert all three are byte-for-byte unchanged after L0 and
  L2, all requests are GET, and a separate guard-sensitivity test proves a
  POST read-marker mutation would be recorded on a throwaway server.
- **Browser-local L1 recorder:** `recorder.js` runs before site scripts inside
  the page and wraps `fetch` only to observe allowlisted request/response
  metadata. It stores route, method, allowlisted query names/values, status,
  row ID/revision, and SHA-256 hashes/lengths (no raw author, text, headers,
  cookies, storage, tokens or URLs with secrets). `recorder.js` validates its
  trace against a local schema before `dump()`; `recorder_schema.json` and
  `trace_schema.py` independently enforce the same allowlist in Python.
- **Independent oracle:** `oracle.py` does not import the fixture server,
  recorder, or Rust crate. It computes expected response envelopes, ordered
  `(tenant, channel, id, revision, author, text)` rows, cursors, status text,
  accessible names/roles, keyboard focus order, and empty/error views from the
  raw seed records in `seed.py`.
- **L2 offline Rust replay:** `rust_l2/` depends on the existing
  `intent_pilot` Rust crate and reuses its `model`, `state::Session`,
  `package` bindings/limits, and request target logic. It accepts only
  `--replay <manifest.json>`; there is no network argument or fetcher in the
  binary path. Before replay it loads `libseccomp.so.2` through Rust FFI and
  installs a seccomp-bpf filter returning `EPERM` for `socket` and `connect`
  (and related IP socket syscalls), failing closed if libseccomp is missing or
  the filter cannot be installed.
- **Negative denial proof:** `rust_l2 --prove-network-denied` installs the same
  filter and then calls `socket(AF_INET, SOCK_STREAM, 0)` and `connect(-1, ...)`;
  it succeeds only when both are denied with `errno == EPERM` (1). The test
  runs this proof under `strace` and asserts the syscall log actually contains
  denied `socket`/`connect` lines.
- **Fail-closed instrumentation:** tests run L2 with
  `strace -f -e trace=network` while fixture servers are still listening. If
  `strace` was requested but is unavailable or produces no log, the test fails
  instead of recording zero. Result fields report measured strace counts and
  measured fixture request deltas, not hardcoded zeros; missing inspection is
  never reported as a measurement.
- **Held-out revision:** tests run the normal workflow on seed revision `v2`
  (different IDs, author labels, content, and nonzero sequence boundary) with
  fresh profiles and origins; `v2` is not used to derive the recorder schema.
- **Accessibility, focus, empty and error:** L0 observations come from real
  Playwright Firefox ARIA snapshots, accessible names, DOM states, scroll
  anchors and actual keyboard Tab focus order. L2 produces the same typed view
  and accessibility/focus model. Both are compared independently with the same
  oracle, including empty (`north`/`b`) and denied error (`south`/`b`) states.
- **Wrong same-shape canaries:**
  - A same-shape event edit that skips a revision is rejected by the real site
    (atomic rollback, no event request reaches the server) and by Rust L2.
  - A foreign-tenant envelope is rejected by the real site.
  - A same-shape payload carrying the other tenant's otherwise-valid rows is
    **not** detectable by local shape/state checks. The independent oracle
    catches it; this is recorded as a suspended conformance dependency because
    server/profile authorization cannot be proven by a shape check.

## Run

From this directory on Linux with `libseccomp.so.2` and `strace`:

```sh
cargo build --offline --manifest-path rust_l2/Cargo.toml
./rust_l2/target/debug/w6-contract-l2 --prove-network-denied
python3 -m unittest -v test_contract.py
```

The suite rewrites the sanitized artifacts under `results/`:

- `results/contract-results.json` — pass flags, guard snapshots, canary
  dispositions, limitations, and marker-scan status;
- `results/l1_traces.json` — sanitized L1 traces (hashes, IDs, revisions,
  statuses only) for `v1` and evaluation-only `v2`.

## Last local run

Firefox 146.0.1 via Playwright headless, Linux loopback only, libseccomp.so.2
and strace available. All 7 tests passed in about 15 seconds:

- `v1`: L0 and L2 matched the oracle for both tenants across open, older,
  events, empty/denied switch, and cached return; L0/L2 made no mutation;
  L2 installed libseccomp denial before replay, made zero network syscalls
  observed by strace and zero fixture requests.
- Network denial proof: `socket` and `connect` both returned `EPERM` (errno 1)
  in the binary proof; strace independently observed one denied `socket` line
  and one denied `connect` line.
- Held-out `v2`: same oracle parity with fresh origins/profiles.
- Canaries: revision-skip rejected in L0/L2; foreign envelope rejected in L0;
  cross-tenant valid-shape content caught only by the oracle and recorded as a
  suspended conformance dependency.
- Fail-closed check: missing strace causes the strace-requested proof/replay
  paths to fail rather than report zero.
- Sanitization: no raw content/secret markers in generated result artifacts;
  recorder/schema tamper tests reject injected `headers`.

## Limitations

- The unmodified W6 page hard-codes the wire tenant field to `demo`. In this
  contract the two tenants are scoped by separate loopback origin and browser
  profile, while the oracle tuple carries the profile-scoped tenant ID
  (`north`/`south`). A live service would need real tenant authorization bound
  independently of shape.
- L2 only replays a fixed four-response read workflow. It does not establish
  writes, notifications, live event streams, reconnect semantics, arbitrary
  routes, rate limits, or L3 live promotion.
- Semantic checks in the reused Rust state machine cover sequence gaps,
  revisions, unknown delete/edit targets, duplicate rows, cursor order and wire
  envelope tenant, but **never prove server authorization or content
  provenance**. The cross-tenant same-shape canary is explicitly suspended.
- The seccomp denial and negative proof are Linux-specific and require
  `libseccomp.so.2`; the binary fails closed without it. Instrumented runs
  require `strace` and fail closed if it is unavailable. The filter blocks
  sockets/connect for the whole L2 process, including any future code path, but
  syscall instrumentation itself observes only the traced run.
- Accessibility evidence is one Firefox version's ARIA snapshot, focus order,
  empty and error states; it is not a cross-engine or full WCAG audit.
- There is no native channel view, performance/memory claim, E2/E3 result, or
  commit from this work. All new files are confined to this directory.
