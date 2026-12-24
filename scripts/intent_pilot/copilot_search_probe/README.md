# Copilot grep PATH delegation feasibility probe

**Feasible (P3 feasibility only, Linux, pinned GitHub Copilot CLI 1.0.129).**
With `USE_BUILTIN_RIPGREP=false`, Copilot's built-in `grep` tool delegates its
ripgrep invocation to `rg` on `PATH`. An isolated PATH entry can therefore hold
a silent Rust exec bridge that replaces itself with `/usr/bin/rg` while
preserving exact arguments, stdin, stdout, stderr, and exit status.

> **Scope note.** Copilot's `grep` tool already uses ripgrep natively. This
> probe checks only whether the documented external delegation hook works. It
> makes **no speed or memory claim**, and it does **not** propose replacing
> Copilot's main JS process.

## What was checked

- `copilot help environment` on the pinned binary documents:
  `USE_BUILTIN_RIPGREP`: when set to `"false"`, uses the ripgrep binary from
  `PATH` instead of the bundled version.
- The bridge ([`src/main.rs`](src/main.rs)) uses Unix `exec` to replace itself
  with `/usr/bin/rg`. It is Linux-only, has no unsafe code, writes no files or
  output, inspects no environment variables, and never decodes arguments,
  queries, paths, or search output. On exec failure it exits silently with 127.
- A synthetic OpenAI-compatible model server is bound only to `127.0.0.1:0`.
  It emits a fixed sequence of `grep` tool calls and then a final text reply.
- Every Copilot launch uses fresh temporary `HOME`, `COPILOT_HOME`, cache/XDG
  directories, `COPILOT_OFFLINE=true`, dead non-loopback proxies
  (`NO_PROXY=localhost,127.0.0.1`), and no inherited user environment or
  credentials. The scratch fixture is a disposable owned 0700 directory.
- Only the `grep` tool is visible and approved:
  `--available-tools grep --allow-tool grep`. No `--allow-all*`, `--yolo`,
  broad path grant, trusted user config, account, or web/GitHub MCP tool is
  used.
- Default and delegated runs execute the same four synthetic searches against
  identical fixed files:
  1. content search with line numbers;
  2. per-file count with a glob;
  3. case-insensitive files-with-matches search;
  4. no-match search.
- Default run: `PATH=/usr/bin:/bin`, no override. Delegated run:
  `PATH=<temporary-bin>:/usr/bin:/bin` (temporary bin contains only the `rg`
  symlink to the bridge) plus `USE_BUILTIN_RIPGREP=false`. `USE_TGREP=false`
  is set in both runs.
- A test-only inotify watch on the built bridge binary counts process opens
  externally. This is count-only observation; the bridge itself logs nothing.
  Default run: 0 bridge opens. Delegated run: 4 bridge opens, one per synthetic
  `grep` call. Both runs return identical synthetic tool results byte for byte.
- Direct bridge tests compare `/usr/bin/rg` and the bridge for exact arg,
  stdin (`-f -`), stdout, stderr, and status forwarding across statuses 0, 1,
  and 2.

## Results

Sanitized count-only report: [`report.json`](report.json).

| Evidence | Default | Delegated |
| --- | ---: | ---: |
| Synthetic grep calls | 4 | 4 |
| Model requests | 5 | 5 |
| Tool results captured | 4 | 4 |
| Tool execution complete events | 4 | 4 |
| Bridge opens (inotify count) | 0 | 4 |
| Tool result bytes | 104 | 104 |
| Results byte-identical | yes | yes |
| Copilot exit code | 0 | 0 |
| Copilot stderr bytes | 0 | 0 |

Direct bridge evidence: 3/3 cases exact, 3 bridge invocations observed, stdin
forwarded, stdout/stderr/status exact.

The report contains only versions, booleans, counts, and fixed scope labels. It
does not contain synthetic queries, fixture or temporary paths, tool-result
text, or environment values. Tests assert this sanitization.

## Files

| Path | Purpose |
| --- | --- |
| `Cargo.toml`, `Cargo.lock`, `src/main.rs` | Standalone silent Rust exec bridge (`rg-bridge`) |
| `probe.py` | Isolated synthetic loopback model, Copilot launches, direct bridge comparison, report writer |
| `test_probe.py` | Source audit, bridge passthrough tests, full probe assertions, report sanitization tests |
| `report.json` | Generated sanitized count-only report |
| `.gitignore` | Ignores `target/`, `__pycache__/`, and bytecode |

## Reproduce

From this directory, with the pinned binary at
`/tmp/opencode/e-copilot/node_modules/@github/copilot-linux-x64/copilot`:

```sh
cargo build --release --offline
python3 probe.py --report report.json
python3 -m unittest -v test_probe.py
```

`--copilot <path>` overrides the pinned binary path. The probe still launches
it only with isolated temporary homes and the synthetic loopback model.

## Limits

- Feasibility was demonstrated only on Linux x86-64 for Copilot CLI 1.0.129
  and `/usr/bin/rg` 14.1.0.
- The model was deterministic and synthetic; no real inference, external
  account, or network service was used.
- Counts and equality shown here do not measure startup cost, latency,
  throughput, or memory use.
- No runtime integration, production wrapper, or replacement of Copilot's main
  JS process is proposed.
