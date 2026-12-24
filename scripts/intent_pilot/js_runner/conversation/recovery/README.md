# Copilot 1.0.63 `-p` recovery injections (J11)

Separate research only, confined to `conversation/recovery/`. The unchanged
official `@github/copilot@1.0.63` direct entry (`index.js`, metadata commit
`c440c72e8c`) is run through the embedded host at
`../../host/target/release/ozma-js` and through a Node 22 reference executable.
Existing preview pins, sibling files, the package tree and the host binary are
not edited.

## Isolation and fixture

- Re-exec under `unshare -Urn`; only loopback is up, there is no default route,
  and an external `192.0.2.1:443` connect fails with `ENETUNREACH`.
- Fresh disposable `HOME`, `TMPDIR`, XDG dirs and empty work directory per case,
  removed afterward. No ambient environment, user home, credentials or tool
  grants are passed. Proxies point to loopback-closed `127.0.0.1:1` with
  loopback `NO_PROXY`.
- Fixed minimal env includes `COPILOT_OFFLINE=true`,
  `COPILOT_AUTO_UPDATE=false`, `COPILOT_PROVIDER_TYPE=anthropic`,
  `COPILOT_MODEL=claude-sonnet-4.6`, and an ephemeral local
  `COPILOT_PROVIDER_BASE_URL` (URL/port not stored in evidence). No token,
  provider API key or bearer token is set.
- Command: `index.js -p "Reply OK" --disable-builtin-mcps --no-auto-update
  --model claude-sonnet-4.6`. The prompt is fixed synthetic text; no real
  prompt or user data is used or stored.
- Local synthetic Anthropic Messages server counts real `POST /v1/messages`
  requests and TCP connections, checks request shape/no auth headers, and never
  stores request bodies. Hard wall bound is **20 s per case**; expiry kills the
  process group (`SIGKILL`) and is reported.

| Injection | Server/probe behavior |
| --- | --- |
| `401` | HTTP 401 JSON `authentication_error`, no `Retry-After`. |
| `malformed_stream` | HTTP 200 complete `text/event-stream` body whose first event data is malformed JSON. |
| `connection_drop` | HTTP 200 SSE headers plus one valid `message_start` event, then TCP RST (`SO_LINGER`). |
| `held_ctrl_c` | Request recorded, response bytes held; probe sends `SIGINT` to the process group 500 ms later with non-TTY stdin. |

## Results

Full report: [`results/recovery.json`](results/recovery.json). One sample per
case (4 injections × 2 runtimes). "Req (retries)" are real model requests and
`max(0, requests - 1)`; every case had equal TCP connection count.

| Injection | Runtime | Req (retries) | Exit | Wall | CLI retry notices | Observed marker |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| `401` | ozma-js | 3 (2) | 1 | 3564 ms | 2 | auth error |
| `401` | node22 | 3 (2) | 1 | 3274 ms | 2 | auth error |
| `malformed_stream` | ozma-js | 6 (5) | 1 | 7848 ms | 5 | stream parse error |
| `malformed_stream` | node22 | 6 (5) | 1 | 7097 ms | 5 | stream parse error |
| `connection_drop` | ozma-js | 6 (5) | 1 | 7576 ms | 5 | connection reset |
| `connection_drop` | node22 | 6 (5) | 1 | 7433 ms | 5 | connection reset |
| `held_ctrl_c` | ozma-js | 1 (0) | 0 | 1943 ms | 0 | cancelled by user |
| `held_ctrl_c` | node22 | 1 (0) | 0 | 1834 ms | 0 | cancelled by user |

- Both runtimes matched on request/retry counts, CLI retry notices, sanitized
  markers and exit behavior for all four injections. Embedded Node was
  `v22.22.3`; the reference executable was Node `v22.23.3` running the same
  `index.js`.
- `401`: the CLI printed two retry notices (auth classified as transient) and
  exited 1 after 3 real requests with an authentication error.
- `malformed_stream` and `connection_drop`: 5 retries each (6 total requests),
  CLI reported "retried 5 times" (JSON stream parse error / connection reset)
  and exited 1.
- `held_ctrl_c`: `SIGINT` during the held request produced one request, no
  retry, "Operation cancelled by user", and exit 0.
- No timeouts, forced kills, handler errors, cleanup failures, trusted-folder
  persistence, workdir changes, auth headers or cross-runtime mismatches
  occurred in this run. Package tree (316 files, SHA-256 `067ea5ed...29657f9`)
  and entry hashes were unchanged before/after.

## Tests and reproduction

```sh
cd ozma/scripts/intent_pilot/js_runner/conversation/recovery
python3 recovery_probe.py                 # 8 cases -> results/recovery.json (~45 s)
python3 recovery_probe.py --net-check-only
python3 recovery_probe.py --only 401 --only held_ctrl_c --output /tmp/opencode/subset.json
python3 test_recovery.py                  # 8 tests, including live 401 + held Ctrl-C subset (~14 s)
```

Requirements: Linux x86-64, Python 3.10+, `unshare` with unprivileged
user/network namespaces, the existing built host at
`../../host/target/release/ozma-js`, the existing npm-installed package at
`/tmp/opencode/ozma-js-newer/node_modules/@github/copilot`, and a local Node 22
binary (`--ozma-js`, `--package`, `--node22`, `--output` override defaults).

`test_recovery.py` checks the stored report invariants and sanitizer, the
validator's negative controls, loopback-only network policy, and a live pair
(`401` + `held_ctrl_c`) across both runtimes.

## Known gaps and limits

- Only noninteractive `-p` mode, one fixed synthetic prompt, empty disposable
  work and synthetic loopback provider were tested. No real model inference,
  login, token, API key, tool grant, file edit, multi-turn/PTY session or ACP
  was used.
- Each injection is a single point-in-time failure. Other HTTP statuses
  (429/5xx), timeouts, TLS errors, partial valid streams, retry jitter variants
  and abort during retries are untested.
- Ctrl-C is `SIGINT` to a non-TTY process group, not a terminal Ctrl-C byte or
  a PTY foreground-group event; raw-mode/terminal behavior may differ.
- Node 22 reference is a separate executable (`v22.23.3`) while the embedded
  host maps libnode `v22.22.3`; matching behavior is one local sample, not a
  cross-version guarantee.
- Retry counts and wall times are single-sample observations under a 20 s cap,
  not latency benchmarks or production safety claims.
- Stored evidence is sanitized and compact: no raw stdout/stderr, prompt text,
  provider URL/port, absolute workspace path, credential or user data. Network
  denial applies only inside this probe's private namespace.
