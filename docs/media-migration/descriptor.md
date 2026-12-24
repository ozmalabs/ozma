# ABI 1.6 core descriptor preflight

**Blocked:** both isolated [candidate](candidate.md) tables would reserve 38
additional routes and change the topics advertised by `legacy::core_descriptor()`.
Installing either table could take requests away from legacy. Changing only the
ABI minor in a test host cannot establish that the generated table is safe.
The preflight returns no descriptor and leaves the deployed ABI at 1.5.

## Reproduce

From the repository root, use the absolute `OUT` from [candidate generation](candidate.md#reproducible-command).
The reviewed run used `OUT=/tmp/opencode/media-review.jgxy2Pfs`.

```sh
export CARGO_BUILD_JOBS=2
cargo test --locked --offline -p ozma-controller --test media_descriptor

MEDIA_CORE_JSON="$OUT/candidate/capabilities/core/core.json" \
  cargo test --locked --offline -p ozma-controller --test media_descriptor -- --ignored --exact isolated_core_preflight

MEDIA_CORE_JSON="$OUT/candidate/opt-in/capabilities/core/core.json" \
  cargo test --locked --offline -p ozma-controller --test media_descriptor -- --ignored --exact isolated_core_preflight
```

The first command runs two regression tests. Run the other commands independently:
each currently exits 101 and prints every unmatched row, including route ID,
path and methods. Only the ignored test reads `MEDIA_CORE_JSON`. Missing input,
invalid strict JSON, descriptor parse errors and mismatches fail the check.

## Results for the reviewed run

The two candidate files were byte-identical. Compared with the repository's
`capabilities/core/core.json`, only `contract` and `a3_inventory_sha256` changed.
The separate `ozma-controller/capabilities/core/core.json` has 23 topics and
omits `resource.grants_changed`. Neither checked-in file represents the live
legacy host's full descriptor. The comparison uses the Rust constructor directly.

| Field | Legacy runtime | Isolated candidate |
| --- | --- | --- |
| Capability ABI | 1.5 | 1.6 (required for this check) |
| Provided `org.ozma.controller.core` | 1.6 | 1.6 |
| Hosts | none | none |
| Reserved routes | 22 | 60, including all 22 runtime rows |
| Topics | 16 | 24, with 15 shared rows |

The extra reservations include `/api/v1/audit`, `/auth/login`, `/health` and
`/ui/{ui_path:path}`. Under `org.ozma.controller.core.` the candidate alone lists
`guest.invite.accepted`, `guest.invite.created`, `guest.invite.revoked`,
`push.registered`, `push.test`, `push.unregistered`, `resource.grants_changed`,
`share.created` and `share.revoked`. Only the runtime lists `mdns.service_changed`.
All these topics have major version 1.

The comparison uses `CoreDescriptor::from_value` and checks complete rows in
both directions, preserving duplicate counts and method order while ignoring
top-level row order. The parser excludes documentation such as the 68 `routes`
entries, inventory hash and local policy. A passing comparison would still
require separate provenance and policy review before any registration decision.
