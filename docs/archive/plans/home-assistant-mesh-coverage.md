# Home Assistant mesh coverage plan

**Product target:** Ozma and the SDK must cover all Home Assistant resources
and processes for the declared baseline. This is an explicit coverage and
workflow-parity commitment. Users can keep Home Assistant as an execution
provider where it is the best path, or move a workflow to qualified native
mesh execution. Report bridged and standalone coverage separately. No full
coverage or alpha support claim follows from this plan.

The [SDK Home Assistant profile](../../../sdk/spec/prose/profiles/home-assistant.md)
defines the shared semantics. Start from the upstream
[Core 2026.12.0 tag](https://github.com/home-assistant/core/releases/tag/2026.12.0),
commit `7574142344f54a1d052918c7ecb7c5172f2a7dcb`, reviewed 2026-12-06.
The non-truncated upstream commit tree contains **1,600 direct component
manifests** under `homeassistant/components/<domain>/manifest.json`. This
counts component manifests, including internal/platform components. It is
not a count of features, public integrations, or supported Ozma adapters.
The [generated source inventory](../../home-assistant-source-inventory.json) also
pins the frontend version required by Core (`20261125.4`), Supervisor
`2026.12.0`, the official apps repository, the documentation catalogue and
the Android and iOS companion releases.
It indexes component manifests, action descriptions, config flows and
blueprints, plus frontend source files, Supervisor API modules, official app
configs, catalogue pages and companion app manifests. Run
`python3 tools/home_assistant_inventory.py --check` from the runtime checkout
to verify the snapshot against its pins. The generator accepts `GH_TOKEN` if
GitHub's anonymous API limit is exhausted.
Literal catalogue slug differences are review inputs; they do not classify
integrations as missing or unsupported. Individual operations, mobile app
workflows and deployment-specific resources still need separate enumeration.

To reproduce the Core manifest baseline from an upstream checkout containing
the pinned commit:

```bash
git -C /path/to/home-assistant-core ls-tree -r --name-only \
  7574142344f54a1d052918c7ecb7c5172f2a7dcb -- homeassistant/components/ \
  | awk -F/ 'NF == 4 && $4 == "manifest.json" { print $3 }' | LC_ALL=C sort
```

## Coverage inventory

| Surface | What to enumerate and exercise |
|---|---|
| [Integration catalogue](https://www.home-assistant.io/integrations/) and pinned Core source | Every manifest domain; its entity platforms, discoverable/configurable entries, actions/events, options, diagnostics, dependencies, supported device or tenant variants, examples and qualifications. Reconcile the docs catalogue with source-only or internal components rather than silently dropping either. |
| [Entities and device registry](https://contributors.home-assistant.io/core/integrations/device-registry/), [REST](https://contributors.home-assistant.io/core/internals/rest-api/) and [WebSocket](https://contributors.home-assistant.io/core/internals/websocket-api/) | Registries, areas/floors/labels, target selectors, identity, state and availability, events, service actions and permissions. APIs have different authority and coverage; where an operation is missing, inventory the provider-side entry point or report the gap. |
| [Automations](https://www.home-assistant.io/docs/automation/), [scripts](https://www.home-assistant.io/docs/automation/building-blocks/), [scenes](https://www.home-assistant.io/docs/scene/) and [blueprints](https://www.home-assistant.io/docs/blueprint/) | All built-in trigger, condition and action families, scripts/scene semantics, templates, helpers, blueprint inputs, execution modes, traces, reload/restart and migrations. Include integrations that contribute their own operations. |
| [Dashboards](https://www.home-assistant.io/dashboards/), [voice](https://www.home-assistant.io/voice_control/) and companion apps | Built-in cards and views, rendering and interaction, Assist/pipelines, notification actions, device registration, presence and supported mobile inputs. Qualify background, offline and shared-display paths where applicable. |
| [Recorder](https://www.home-assistant.io/integrations/recorder/), [backup](https://www.home-assistant.io/integrations/backup/) and [installation](https://www.home-assistant.io/installation/) | Logbook, history/statistics, energy and long-term storage, backups and restore, discovery, onboarding, authentication, updates and supported deployment modes. Include Supervisor/app lifecycle where the selected installation supports it. |
| Custom integrations, cards, apps and project-specific YAML | An open ecosystem has no finite upstream list. Inventory everything actually installed in each declared deployment. Preserve native artifacts and delegate or execute them only where qualified; show per-item gaps, even if the base release inventory is complete. |

Maintain one record per scoped item or independently qualifiable operation:
`upstream_ref`, `kind`, `id`, `parent`, `operation`, `bindings`, `dependencies`,
`fidelity`, `disposition`, `evidence`, and `gap`. Count an item covered only
when its required operations are qualified. Count inventory completeness,
workflow coverage through any eligible route, and Home Assistant–independent
coverage separately. Include blocked, unsupported and unknown items in the
coverage denominator. Keep out-of-baseline entries visible in a separate
inventory rather than treating them as passed.

## First provider slice: entity observation

From the Ozma runtime checkout with controller dependencies installed, set
`OZMA_HA_TOKEN` to a Home Assistant credential and run:

```bash
python -m controller.home_assistant_observer \
  --origin https://home-assistant.example \
  --instance home --entity input_boolean.example --watch
```

Repeat `--entity` to choose additional exact entity IDs. The observer
requests a scoped initial snapshot and incremental changes over one Home
Assistant WebSocket subscription. It emits newline-delimited JSON containing
the configured instance, selected entity IDs, state and timestamps; it omits
attributes and context. It emits `disconnected` when observations become
stale, then a replacement snapshot on reconnect. It does not backfill missed
events. Omit `--watch` for a one-shot snapshot. A loopback URL may use HTTP;
other origins require HTTPS and redirects are refused.

This slice ends at the JSON stream. Mesh ingestion, registry identity and
renames, per-recipient controls, writes and workflow migration remain open.
An absent entity is not classified as unauthorized, nonexistent or renamed.

Add `--format sdk-draft` to emit the [SDK scoped observation draft](../../../sdk/spec/prose/profiles/home-assistant.md#scoped-entity-observation-draft-1)
as newline-delimited JSON. The default output is the legacy format. The CLI
binds `instance` and entity scope to local configuration, preserves the
reported provider version, and emits no registry identity. Each accepted
snapshot opens the next generation (starting at 1 per CLI process). A lost
connection invalidates only its established generation; failed startup or
reconnect attempts that never produced a snapshot emit no record and do not
consume a generation. A new snapshot replaces the old baseline. One-shot mode
emits only the snapshot and exits; consumers should treat EOF as loss of the
stream, and discard earlier stream state when attaching to a new CLI process.

To validate actual CLI output from the simulated provider against a checkout
containing the SDK draft schema, install `jsonschema` and `rfc3339-validator`
alongside the runtime test dependencies, then run from the runtime checkout:

```bash
OZMA_SDK_ROOT=/path/to/ozma-sdk python -m pytest -q \
  controller/tests/test_home_assistant_observer.py -k sdk_draft_cli
```

The stream is an ingress projection for a configured subscription. Its
instance value does not authenticate the provider or authorize a recipient.
Mesh ingestion, per-recipient authority, registry retrieval and rename
correlation still require a qualified runtime path.

Live evidence (2026-12-06): tested against Core `2026.12.0` in the Home
Assistant Container image, using two `input_boolean` helpers. Verified the
scoped snapshot, filtering of the unselected helper, omission of private
attributes, `unavailable` state, removal and reappearance, a severed
connection followed by a fresh snapshot, and rejection of an invalid token.
The test harness used the instance owner's credential to arrange the test
states. This did not verify permission denial for an individual entity or
qualify any Home Assistant write by Ozma.

## Build sequence

1. **Capture the upstream baseline and a real installation.** Produce a
   reproducible inventory from the pinned source and catalogue. Snapshot the
   deployed config and standard registries with scoped credentials, including
   installed custom resources. Diff additions, removals and semantic changes
   on each upstream baseline update.
2. **Qualify a live bridge.** Establish scoped discovery, snapshot plus live
   observation, safe reconnect and selected writes with readback. Exercise
   multiple instances, a rename, an offline entity and denied scopes. Use the
   Home Assistant adapter as a provider in the mesh, not a broad proxy token.
3. **Qualify workflows and move execution deliberately.** Reconcile templates,
   timers, scenes, group behaviour, scripts and supported state and event
   sources. Compare traces without running both writers; migrate an automation
   only after explicit ownership transfer. Include cancel, rollback, restart,
   missed events and unavailable providers in acceptance.
4. **Close coverage across all surfaces.** Build adapter and native fixtures
   from inventory gaps. Extend through UI, voice, notification, history,
   administration and installation cases, including recovery. Track a named
   owner and evidence per gap before accepting the baseline. An ESPHome entity
   adapter and Home Assistant dashboard imports are useful starting points;
   neither establishes a general live Home Assistant bridge today.
