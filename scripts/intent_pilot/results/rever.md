# Rever Browser and stock Servo capture suitability

Checked 23 December 2026 against public sources only. No engine was installed or built, and no real site was contacted.

## Pinned sources

- Rever Browser: [`greekr4/rever-browser` @ `0f2063c`](https://github.com/greekr4/rever-browser/tree/0f2063cf6fff25efbbdf4f37a33fb1adcbc7cf82) (pushed 2026-12-23; MIT; 86 stars, 12 forks, 2 open issues).
  - [README](https://github.com/greekr4/rever-browser/blob/0f2063cf6fff25efbbdf4f37a33fb1adcbc7cf82/README.md), [Cargo.toml](https://github.com/greekr4/rever-browser/blob/0f2063cf6fff25efbbdf4f37a33fb1adcbc7cf82/Cargo.toml), [LICENSE](https://github.com/greekr4/rever-browser/blob/0f2063cf6fff25efbbdf4f37a33fb1adcbc7cf82/LICENSE), [NOTICE](https://github.com/greekr4/rever-browser/blob/0f2063cf6fff25efbbdf4f37a33fb1adcbc7cf82/NOTICE).
  - [`crates/rever/Cargo.toml`](https://github.com/greekr4/rever-browser/blob/0f2063cf6fff25efbbdf4f37a33fb1adcbc7cf82/crates/rever/Cargo.toml), [`crates/rever/src/main.rs`](https://github.com/greekr4/rever-browser/blob/0f2063cf6fff25efbbdf4f37a33fb1adcbc7cf82/crates/rever/src/main.rs), [`scripts/apply-rust-patches.sh`](https://github.com/greekr4/rever-browser/blob/0f2063cf6fff25efbbdf4f37a33fb1adcbc7cf82/scripts/apply-rust-patches.sh), [`patches/`](https://github.com/greekr4/rever-browser/tree/0f2063cf6fff25efbbdf4f37a33fb1adcbc7cf82/patches).
- Servo: [`servo/servo` @ `7007132`](https://github.com/servo/servo/tree/7007132e880b46402da44b0e5db5177b16a1275c) (version 0.9.0, MPL-2.0, rust-version 1.89.0).
  - [README](https://github.com/servo/servo/blob/7007132e880b46402da44b0e5db5177b16a1275c/README.md), [servoshell prefs/flags](https://github.com/servo/servo/blob/7007132e880b46402da44b0e5db5177b16a1275c/ports/servoshell/prefs.rs), [`headless_window.rs`](https://github.com/servo/servo/blob/7007132e880b46402da44b0e5db5177b16a1275c/ports/servoshell/desktop/headless_window.rs), [AI usage policy](https://book.servo.org/policy/ai-usage.html).

## Local environment checked

Linux x86-64, 64 GiB RAM. Present: `cargo`/`rustc` (`~/.cargo/bin`), system Firefox and snap `geckodriver`, Playwright with cached Firefox/Chromium builds, Node/npm, Python 3.12, git. Absent: `servo`, `servoshell`, `rever`, `revb`, system Chromium/Chrome. No Rever or Servo build exists locally.

## What Rever actually is

- A **desktop GPUI application wrapping a vendored, patched Servo 0.9**, not a CLI capture engine. Releases are **macOS only (Apple Silicon)**; README mentions building from source on Windows but documents no Linux target. The only CI job is `cargo fmt --check` on Ubuntu; the full clippy/test build (quoted as a 16–40 minute cold Servo compile) is disabled.
- `revb` is a thin CLI talking to an **already-running** Rever app over a token-protected Unix socket (`crates/rever-control/src/socket.rs`, `crates/revb/src/launch.rs`). Cold-starting the app through `revb` shells out to macOS `/usr/bin/open` and explicitly returns `"revb starts the app on macOS only"` on other OSes. External processes get read/drive access; the app's own process tree gets full access.
- Advertised capabilities: request/response body recording, API Map, agent-driven API Scan (capture-not-send fence for writes), Red Team checks with aggressive probes restricted to loopback/lab hosts, Repeater, request replay, cookie/web-storage reads, CLI export, agent chat over ACP (Claude Code/Codex). Safety rules: sign-in is human-only (password/OTP/card fields reject agent keys), uploads and cookie/storage clears require an in-app Allow, tabs are agent-owned, and README says arbitrary page script evaluation/probing is refused with exit status 3.
- Source nuance: `crates/rever-tools-browser/src/browser.rs` registers a `browser_evaluate` tool and `cdp_eval.rs` calls `browser.evaluate`; refusal appears to be policy/profile-gated rather than absent. Not tested.
- Capture-oriented test hooks: `rever --self-check=DIR` writes `frame.png` and `state.json` after 8 seconds for a port harness. This still opens GPUI windows kept far offscreen and uses macOS AppKit/CoreGraphics (`crates/rever/src/shot.rs`); it is not a headless browser mode.
- Capture depends on **Rever's own Servo patches**. The workspace `[patch.crates-io]` includes a `servo-net` patch described as "Network tap: hands request and response bodies to the embedder", plus patches for memory reporting, session history, lazy images, AVIF, animation timing, inline SVG/masks, color scheme, devtools stack frames, surface presentation, wheel scrolling, session storage lifetime across window.open/close, and origin-scoped storage clearing.

## Stock Servo capabilities relevant to capture

From `ports/servoshell/prefs.rs` and `desktop/headless_window.rs` at the pinned commit:

- `--headless`/`-z` (software rendering), `--output`/`-o <path>` (rendered PNG/image after stable image), `--exit`/`-x` (exit after stable image), window-size argument (default 1024x740), `--screen-size`, `--device-pixel-ratio`.
- `--webdriver <port>` starts a remote WebDriver server (`ports/servoshell/webdriver.rs`, `components/webdriver_server/`), and `--devtools <addr>` starts remote devtools.
- `--userscripts <dir>`, `--prefs <file>`, `--tracing-filter`, multiprocess/sandbox flags.
- No stock request/response body tap: the network tap is Rever's `servo-net` patch. Stock `servoshell` emits one rendered image after stability, not a scripted multi-step interaction trace. Driving clicks/typing requires WebDriver commands or embedding the `servo` crate directly; Playwright cannot attach to it (no CDP/WebDriver-BiDi compatibility).

## Same synthetic loopback fixture: feasibility

The fixture (`fixture.py` + `index.html`) is plain loopback HTTP GET JSON plus a JS UI, so an engine only needs local HTTP, JS/fetch, DOM/keyboard events, and rendering.

- **Rever as-is:** theoretically usable only on macOS with a running app and an agent driving `revb`; it is not deterministic and not applicable to this Linux host. `revb` alone cannot run headless.
- **Stock `servoshell`:** first build is heavy (`./mach bootstrap && ./mach build`; Linux is documented by Servo), and no binary is installed. A single-shot loopback load and `--headless --output out.png --exit URL` is plausible, but the pilot's five-step keyboard-driven workflow (open A, older, events, switch B, return A) cannot run through the existing Playwright `verify.py`. It would need a new WebDriver client (capabilities/action support not verified here) or a custom Rust embedder. The fixture server already records `server.requests`, so request-order parity does not require an engine network tap; response bodies still come from the fixture, not the engine. Reusing Rever's `observe.py`/memory harness would require replacing the browser driver layer entirely.
- **Stock Servo embedding:** the `servo` crate with default features needs `subtlecrypto`/`webgl` explicitly for some pages (per Rever's Cargo comments); it has no body tap, and reproducing Rever's usability would mean carrying a large patch stack.

## Patch burden

- 18 patches total: 14 Servo/Stylo patches (13 `servo-*` + `stylo@0.25.0`, about 216 KB) and 4 GPUI/font-kit patches (about 16 KB). `scripts/apply-rust-patches.sh` downloads exact `.crate` archives from crates.io, verifies SHA-256 from `patches/SHA256SUMS`, extracts to `vendor/`, and applies patches. It assumes macOS `shasum` (Linux usually has it via Perl, not checked here).
- Rever and Servo are tightly coupled to `=0.9.0`; the patches touch layout, script, net, storage, paint, constellation, styling, and devtools. Adopting stock Servo 0.9 avoids that patch maintenance but also loses the capture tap, history/storage fixes, and memory reporting. Upstreaming fixes means engaging Servo's review process and policy.

## License

- Rever: MIT (Copyright 2026 TaeVirus). Bundled Servo/Stylo and the patches under `patches/` remain MPL-2.0 (file-level copyleft); GPUI patches Apache-2.0; `zed-font-kit` MIT/Apache-2.0; `THIRD_PARTY_LICENSES.html` covers shipped crates.
- Servo: MPL-2.0. Servo's published **AI Usage Policy prohibits LLM-generated contributions** (code, docs, issues, PRs, comments), with a limited exception for minimized test cases; AI may be used to understand code or find bugs, but issue prose must be human-written. Any plan to upstream AI-assisted Servo patches is a blocker.
- NOTICE is stale relative to the pinned tree: it cites `servo-*@0.8.0.patch` and `stylo@0.23.0.patch` while `patches/` contains 0.9.0/0.25.0. License identification is clear; attribution text needs fixing if redistributed.

## Evidence gaps

- No build, launch, or execution of Rever or stock Servo was attempted; compile success on Linux, actual runtime behavior, and binary/RSS size are unmeasured.
- README's "build from source on Windows" claim is unverified and sits awkwardly with macOS-only dependencies (`gpui_platform_macos`, AppKit/CoreGraphics in `shot.rs`, macOS-only launcher).
- Exact CLI flag names such as `--window-size` are inferred from bpaf field derivation rather than observed from a built binary.
- Stock Servo headless rendering of the fixture (JS fetch timing, stable-image detection, fonts) is untested; WebDriver action coverage and devtools network visibility are unverified.
- No evidence on whether Rever's control socket can serve a synthetic fixture without its agent/scan machinery; its tool schemas include `browser_evaluate` despite the README refusal claim.
- Servo's AI policy was read from the Servo Book, not legal review; MPL-2.0 obligations for embedding/redistribution were not analyzed in detail.

## Go/no-go

- **Rever Browser on this Linux pilot as a capture runner: NO-GO.** macOS-only packaging and launcher, GPUI desktop dependency, no headless mode, agent-oriented control, and no local binary. Not worth a port for a fixture loop.
- **Rever as a read-only design reference (capture tap, snapshot tooling, permission fences, `--self-check` idea): GO**, with attribution and MPL-2.0 awareness if any patch text is reused.
- **Stock Servo as the main capture harness for the existing fixture: NO-GO.** No local binary, multi-tens-of-minutes engine build, no request/response body tap, and a fresh WebDriver/embedder interaction harness would be required; existing Playwright Firefox/Chromium already covers the loopback fixture and memory/switch probes. A large Servo build would also add maintenance and upstream-policy friction for marginal evidence.
- **Stock Servo as a later, isolated single-shot rendering spike: CONDITIONAL GO only if** a separate question requires Servo layout parity. Timebox one build of servoshell 0.9 on Linux, load `http://127.0.0.1:<port>/` with `--headless --output out.png --exit`, confirm JS-driven rows and PNG content, and stop if it needs patches or custom code. Do not adopt it for the interactive loop or attempt upstream contributions under this pilot.
