# Core contract copy (read-only input to INT-1, C7 and INT-2)

Byte copies of `capabilities/core/core.json` (A3/A4 output: core contract
version, topics, reserved routes, extension points) and
`capabilities/core/contract.schema.json` (request and response schemas of
every core operation), taken from the C7 integration and extended for C6.1 on
`controller-migration/c6-1-node-gateway` (base `e0d0c2ff3`) on 2026-12-16,
at core contract minor 6. `nodeView.registered_host` is the C6.1 additive
minor-6 field; other schema entries are retained from GEN-7/GEN-8 (ABI 1.4).

* `core.json`: the core serves the node, token and focus routes listed here
  (C2, C3, `src/core_nodes.rs`); every other reserved route still goes to the
  legacy capability. Minor 5 added the reserved routes `/auth/login`,
  `/auth/logout` and `/auth/jwks`, which C1's local login already serves.
* `contract.schema.json`: embedded by `src/contract.rs`; every core call's
  arguments are checked against `rpc.<method>.request`, and the C7
  conformance suite checks answers against `rpc.<method>.response`.

The contract schema is embedded by `src/contract.rs`; update its provenance
hash whenever this integration copy changes.

| File | SHA-256 |
|---|---|
| `core.json` | `16430ceda82fe1e413b3912143f810ea8603d1453447dcc5e2fe6200760ffe28` |
| `contract.schema.json` | `38122faad6fda00c19bfe1ae16bf7365e5b87d4a12e4375fc8dadd7c9c98818a` |

Not copied, read in place: `contract.md`
(`d61b50d0d87ae990a1d8b64881801e44087fe02824f176e06f4b46f8a8a2b50b`) and
`overrides.json`
(`3e26c9d6a64d3753406b64d3cbf5a2004c9fe896d12b294df8e44177a901e9a4`).

INT-2 refreshed both copies from the set regenerated on 2026-12-15 at 20:41
(A3 inventory `f1c50218…`, still core minor 5): `core.json` changes only
`a3_inventory_sha256`; the schema adds descriptions to `nodeView`
`machine_class`, `vnc_host` and `vnc_port` and `minLength: 1` on `vnc_host`
(the core already omits an empty one). C7 used `core.json`
`41cb69db7e53c32460d631464314a7b7f0294a8bc7cb91d9257cae9fb7421ab1` and
`contract.schema.json`
`fd42010fe4a9a61d9729a04997b3e15edd2c8d652b08fbe3d47ee77d87e6dd04`.

INT-1 used `core.json` `f2823969039b95e2e573ea36867633597c16cd7c39d5740a5d188c3476c63822`
(core minor 4).

The C7 conformance input `tests/fixtures/c7/manifest-requires.json` holds
the core requirements, provided contracts and `setting`/`secret`/`network`
leases of the 25 manifests under `capabilities/*/manifest.json`, with the
SHA-256 of each source manifest.

C8 added `mdns-delta.schema.json` next to the copies. It is not a copy: it
is C8's proposed additive delta (`mdns.browse`, topic
`org.ozma.controller.core.mdns.service_changed`, proposed x-ozma-minor 6,
decision DISC-MDNS-CORE), which `src/contract.rs` merges into the
contract's `$defs` (a delta definition never replaces a contract one).
Delete it when the generator adopts the delta and the copies are refreshed
(`gate/C8-RESULTS.md`, *Contract delta*).
