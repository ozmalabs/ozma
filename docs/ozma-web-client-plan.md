# ozma-web-client: local application and web content plan

**Which client is available?** For the normal dashboard use the [React controller UI](../controller/ui/README.md). The [Rust WebAssembly session demo](../web/README.md) handles a different task. This checkout does not contain the proposed W2 `ozma-web-client` entry point or `web/controller/` application. Keep W0–W5 as acceptance requirements. For B0–B3, consult `apps/ozma-browser/plan/README.md` on the OzmaOS Browser research branch. Linux host measurements and companion guest boot leave physical 8 GB and managed desktop qualification open.

2026-12-16 · proposed delivery track · first consumer: controller node and focus management

**Two primary deliverables, developed in parallel:** an everyday OzmaOS browser
for 8 GB machines (B0–B3 below) and a standalone, locally executing Rust/WASM
client (W0–W5). The browser must be useful without a controller, including
ordinary websites that have no Ozma integration. Use the same task model
from native widgets, TUI and CLI. A controller user needs a browser
and a reachable service for live operations, not a browser extension, remote
desktop, embedded Chromium installation or agent.

## OzmaOS browser — 8 GB reference class

Target a laptop doing real work alongside other applications. The [MacBook Neo](https://www.apple.com/macbook-neo/specs/)
has 8 GB unified memory, an A18 Pro and hardware video decoding. Use **MacBook
Neo running Gravity Linux** as the physical ARM64 reference. [Gravity's 13 Dec
2026 alpha](https://gravitylinux.org/blog/m4-release/) explicitly lists the Neo
as core-team tested with accelerated graphics. Record Gravity image, kernel,
Mesa, page size, display scale and compositor. Start with KDE and native ARM64
builds; verify actual GPU composition and video decode separately. Compare
idle and active power against a same-OS stock browser before comparing macOS.
Use repeatable local content or 5 GHz Wi-Fi; test reported 6 GHz instability
and webcam noise separately. Gravity results qualify the browser on that host;
boot, drivers, suspend and power on an OzmaOS image require separate evidence.

| Gate | Deliverable and evidence |
|---|---|
| B0 — baseline now | Compare stock browsers, then W6 engine candidates with identical content, viewport and cache state. Include system WebKit on macOS as a native baseline. Publish exact builds, sandbox, GPU and codec configuration. |
| B1 — daily browser | Native Rust shell using Ozma widgets for tabs, address/search, history, bookmarks, permissions, downloads and restore. One maintained engine provider per session, shared across tabs with browser-managed sandbox and site isolation. No second engine or web-rendered shell resident by default. No remote browsing dependency. |
| B2 — resource policy | Map ozmad pressure notifications to engine-supported background throttling, then freeze inactive tabs, then discard eligible tabs and restore on demand. Keep active media, calls, downloads, dirty forms and pinned work protected. Do not discard a tab if eligibility is unknown. Expose exceptions and recovery state. Verify no lost edits or replayed POSTs after pressure or crashes. |
| B3 — selection | Test two consecutive 30-minute runs of normal browsing and a pressure/restore cycle on physical 8 GB hardware. Reject a candidate that misses essential compatibility, isolation, update or recovery requirements before ranking by memory, energy and responsiveness. Ship one default. |

### Proposed performance targets (not measurements)

- Budget **2 GiB** for OS, compositor and background services, **2 GiB** for
  the browser under ordinary load, **3 GiB** for other applications and **1 GiB**
  of headroom. Count shared graphics allocations once. Browser targets: ≤350 MiB
  on an idle new tab, ≤2 GiB steady with eight representative tabs, ≤3 GiB
  transient when adding 1080p playback. Stress pages may exceed these; recover
  without killing foreground work or sustained swap churn.
- Eight tabs: two articles, search, mail, an edited document, map, shopping
  and the local WASM dashboard. Add a video, then a separate call stress run.
  Require working sign-in, uploads/downloads, keyboard and screen-reader access,
  JS/WASM, modern CSS, audio/video and WebRTC. Record unsupported DRM separately.
- Aim for cold usable shell ≤2 s, warm tab switch p95 ≤100 ms, local input
  response p95 ≤100 ms, and <1% of one CPU core averaged over 60 s on a quiet
  static tab. Compare energy per workload to the stock browser on the same
  machine at fixed brightness; record dropped frames and actual decoder path.
- Measure total browser process-tree PSS on Linux, plus system available memory,
  pressure stalls, swap I/O and incremental GPU usage not already included.
  On macOS report physical footprint and system pressure separately. Record
  cold/warm cache, peaks, discarded tabs and restoration time. Never compare
  a headless synthetic run directly with the complete desktop budget.

## Initial investigation

| Existing asset | Reuse boundary |
|---|---|
| `ozma-web/src`, `web/main.js`, `web/build.sh` | Existing WebTransport/WebCodecs session client and wasm-bindgen build pattern. Load on demand for a live session; keep capture and decoder initialization out of management startup. |
| `ozma-client-core/src` | Session framing, candidates and transport. Keep management queries independent of media and device channels. |
| `web/display`, `renderer`, `ozma-display-ir` | Reuse widget semantics, presentation examples, interaction fixtures and accessibility. Display registration is not management authorization. The local UI needs no screen server. |
| SDK main `f0126b9` includes application draft `29707a1` and WebMCP `05c9462` | Serde types in `rust/ozma-interaction`, controller trace, `@ozma/sdk` bridge and `spec/prose/profiles/webmcp.md`. Reconcile the actual SDK gitlink before adopting; don't replace existing protocol pins. |
| Rust controller C2/C3 | Verify actual node identity, list, inspect, focus, permissions and event contracts against the integration branch. SDK examples use illustrative task IDs, not deployed HTTP paths. |

### Local evidence, Linux headless, 2026-12-16

`python3 scripts/browser_memory_probe.py chromium --executable /path/to/chrome`
and `python3 scripts/browser_memory_probe.py firefox` (Playwright and psutil).
One development run each, concurrent on Linux x86_64, 64,222 MiB host. Each
tab renders 500 synthetic text rows on a distinct intercepted HTTPS origin.
Median browser tree PSS in MiB, three samples per stage, excluding the driver:

| Build | One page | Eight pages | After closing seven |
|---|---:|---:|---:|
| Chrome for Testing 159.0.8154.6 | 329.9 | 446.5 | 338.7 |
| Playwright Firefox 146.0.1 | 388.1 | 745.2 | 459.0 |

These exercise the measurement harness, not representative workloads or a
provider ranking. Repeat separately with production sandbox settings, physical
display, realistic content and constrained RAM before B0 sign-off.

On a synthetic HTTPS page intercepted by Playwright, both Chrome for Testing
159.0.8154.6 and Firefox 146.0.1 instantiated a minimal WASM module and exposed
`VideoDecoder`, `WebTransport`, `BroadcastChannel` and `AbortSignal.any`.
Only this Chromium environment exposed `navigator.gpu`. Neither exposed
WebMCP at defaults. Presence does not prove working hardware, codecs or sessions.

The SDK's `conformance/webmcp_browser.py` ran the actual compiled bridge
against Chromium 159. With WebMCP flags the browser exposed the flat
`document.modelContext` API, not the [editor's draft](https://webmachinelearning.github.io/webmcp/)
`window.toolManager` registration shape. Same-window discovery, one synthetic
`nodes.inspect` and removal passed. No controller, external agent or embedded
engine was involved. Keep WebMCP optional and feature-detect both directions.

### Browser provider shortlist

| Candidate | Investigation and disposition |
|---|---|
| [CEF-RS](https://github.com/tauri-apps/cef-rs) | First full-site compatibility experiment. Test [accelerated paint](https://github.com/chromiumembedded/cef/blob/master/include/cef_render_handler.h) with Ozma compositor, CPU fallback, accessibility, focus and crash recovery. Handles cannot be retained outside the callback; measure copies and synchronization rather than assuming zero-copy. |
| [Servo 0.9](https://servo.org/blog/2026/12/11/servo-0.9.0-release/) | Rust embedding experiment. Qualify forms, JS, WASM, text, media and accessibility against the same pages. Track features requiring experimental flags separately. |
| [Blitz](https://github.com/DioxusLabs/blitz) | Evaluate Taffy/Parley/Vello and CSS interoperability for native Widget IR layout. Not a substitute for executing arbitrary websites. Compare with native widget rendering before adding a dependency. |
| [WPE WebKit](https://wpewebkit.org/) / [Cog](https://github.com/Igalia/cog) | Embedded Linux/ARM ozmaOS experiment. Measure startup, GPU buffers, input and media on target hardware. |
| [Wry](https://github.com/tauri-apps/wry), [Electrobun](https://github.com/blackboardsh/electrobun) | Compare platform webviews and optional bundled engine packaging, isolation and update ownership. |
| [Carboxyl](https://github.com/carboxyl-rs/carboxyl), [TermSurf](https://termsurf.com/), [Lightpanda](https://github.com/lightpanda-io/browser) | References for terminal fallback, surface ownership and headless workloads respectively. Keep CLI operations semantic; don't derive authority from rendered pages. |

These are source reviews, not provider benchmarks. No local pkg-config entries
were found for `wpe-webkit-2.0`, `webkitgtk-6.0`, `webkit2gtk-4.1` or `libcef`.
Do not commit to a Chromium fork before demonstrating a gap in supported APIs.

## Delivery order and acceptance

| ID | Owner / dependency | Deliverable and pass condition |
|---|---|---|
| W0 | SDK + controller / now | Map real operations, scoped IDs, auth, denial, uncertainty, restart and target revisions to the SDK fixture. Record exact pins and unresolved differences. Run a renderer-free Rust trace; no new controller state owner. |
| W1 | Application / W0 fixtures | Shared Rust reducer for selection, search, drafts, validation, pending requests and service snapshots. Run the same list → inspect → denied focus → confirmed focus trace in native, TUI, CLI and WASM. Zero effects on navigation, exactly one authorized change. |
| W2 | Web / W1 | Add `ozma-web-client` WASM entry point and `web/controller/` static shell. Bundle local IR, fonts and assets. Use accessible DOM controls and browser history. Boot disconnected with no controller, then load fixture data and disable the network. Search, sort, resize, switch cards/table and edit locally without requests. Preserve stable selection and drafts. |
| W3 | Controller + web / W2, integrated C2/C3 | Bind same-origin authenticated management API and events. Deny stale targets and cross-session updates. After dropped replies reconcile before another activation. On reconnect refresh an authorized snapshot; logout purges private data and pending handles. Compare headless, Chromium and Firefox traces against controller evidence. Gate production authority on G-core. |
| W4 | SDK + web / W2, W3 for live actions | Offer one opt-in read-only `nodes.inspect` tool. Bind one independently provided tool to a reviewed task. Validate matching schemas, origin, owning window and registered handle; revoke on navigation, replacement, logout or grant change. Pass with WebMCP absent, rejected and revoked. Mutations require separate policy, trusted confirmation and lost-reply tests. |
| W5 | Session + media / W3 | Lazy-load existing `ozma-web` for an explicit live session. Request devices only on user action. Verify unsupported codec/transport and session failure leave management usable. Route media fulfilment through its own capability and cutover gates. |
| W6 | Desktop + ozmaOS / start with B0 | Embed one unmodified site and one cooperating fixture beside native widgets. Compare CEF-RS, Servo and WPE on Linux. Use separate profile storage and sandboxed processes. Host crash, cross-origin navigation and revoked grants must not affect controller ownership. Consider a stock-browser extension only for a measured missing capability. |

## Evidence and rollout

- First PR: W0 mapping and trace runner against an isolated SDK revision. Second:
  W1/W2 static app with a local fixture provider. W3 enables live reads before
  writes. Keep the existing dashboard and session client independently selectable.
- Record app, SDK, controller and browser revisions, flags, OS/GPU, cold and warm
  startup, bytes transferred, memory per surface, p50/p95 input-to-paint, network
  and effect counts, keyboard/accessibility results, reconnect and crash traces.
  Compare identical workloads; mark unsupported, simulated and native separately.
- Roll back by selecting the prior static build and revoking bridge lifetimes.
  Never resubmit pending effects. Package embedded engine updates independently
  of application releases and keep the ordinary browser path available.
