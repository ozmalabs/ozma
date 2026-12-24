# W6 historical integration deficits before the GTK fixes

The subsequent run passed 486 checks. Only polite/atomic announcement semantics remain unverified. The observations below describe the earlier build.

Reproduced against the real `../view/target/release/w6-view` on both modes:

```sh
python3 ledger.py --output results/integration.json
```

Result: **484 checks, 8 failures, 30 missing observables**; `passed: false`.
The 8 failures are the remaining real focus differences (same in `native` and
`package`). The ledger corrected its own assumptions without suppressing those
differences and retained the redacted report format (checks names/ok only; no
raw bodies, AX trees, headers, or row content in saved evidence).

## Ledger assumptions corrected

- **Handoff/restore lifecycle:** `handoff` clears content/snapshot/anchor and
  focuses `Restore native view`; `restore` after handoff revalidates the
  previously loaded channel with a fresh `/history?channel=a` request returning
  the latest 2-row state. Cache cleared, then `b` fetches `/history?channel=b`,
  and the subsequent `a` is a cache hit. Requests are checked per phase rather
  than against the browser's four-request list.
- **Extra shell controls:** web actions (`Channel a`, `Channel b`,
  `Apply events`, `Load older`) are compared in order/state against the browser
  separately from native lifecycle buttons (`Open full site`, `Disable native
  view`, `Restore native view`, `Quit`). Unexpected extra buttons still fail.
- **Equivalent row text:** AT-SPI list items use their own accessible name
  (`author: text`); the visible `[id#rev] ...` label child is not concatenated
  into that name. Browser and native row text are compared after whitespace/
  colon normalization.
- **AT-SPI focus:** a focused `Messages` list is a valid focused control, not
  only push buttons.
- **Disable state:** web action controls disabled, rows hidden, `Restore native
  view` enabled/focused, `Quit` enabled, and snapshot/anchor cleared. Denied
  reads make no requests.

## Remaining real deficit: focus after web actions

Expected is Chromium's actual focused element; actual is the native GTK reply
`focus` and independent AT-SPI focused node (normalized in parentheses).
Both `native` and `package` behave identically.

| State / action | Chromium expected | Native actual | Check |
|---|---|---|---|
| `open` (`a`) | `body` (no focused control; AX RootWebArea) | `Channel a` (`a`, AT-SPI push button focused) | FAIL |
| `older` | `body` | `Messages` (`rows`, AT-SPI list focused) | FAIL |
| `events` | `body` | `Apply events` (`events`, AT-SPI push button focused) | FAIL |
| `b` | `body` | `Channel b` (`b`, AT-SPI push button focused) | FAIL |
| `return` (`a` cached) | `a` (`Channel a`, AT-SPI focused button) | `Channel a` (`a`) | pass |

Chromium moves focus to the document body because the focused button is
disabled while its async request is busy; the native view deliberately moves
focus to the triggering control / `Messages`. To match browser focus, GTK
would need to clear focus to the window/body after open/older/events/b (or the
ledger expectation would need an explicit product decision, not silent
normalization).

## Remaining missing accessibility observables

Recorded per mode and main state (browser observables with no native AT-SPI
equivalent):

1. **Channel pressed/selected state:** Chromium exposes `aria-pressed=true` on
   the active channel and `false` on the other. Native `Channel a`/`Channel b`
   are AT-SPI `push button`s with no `checkable`/`checked`/`pressed` state
   (only focus/enabled/sensitive). Expose toggle/checked state or equivalent.
2. **Heading role:** Chromium exposes `heading` `"Demo channels"`. Native AT-SPI
   exposes the text `"Demo channels"` under a `label` role (no heading role).
3. **Live-region metadata:** Chromium status is `role=status` with
   `aria-live=polite`/`atomic`; native has a `status bar` with matching status
   text but no live-region/atomic announcement metadata observable via this
   AT-SPI projection.

Everything else in the ledger passed on both modes, including snapshots,
anchored row position, request phases, shell/web control separation, lifecycle
handoff/restore/disable behavior, AT-SPI row text/status/buttons, and mode
parity.
