# Core contract copy (read-only input to INT-1 and C7)

Byte copies of `capabilities/core/core.json` (A3/A4 output: core contract
version, topics, reserved routes, extension points) and
`capabilities/core/contract.schema.json` (request and response schemas of
every core operation), taken from
`/applications/data/projects/ozma/capabilities/core/` (untracked in that
checkout, branch `main`, at `d6e7d6537`) on 2026-12-15 for C7, at core
contract minor 5 (GEN-7/GEN-8, ABI 1.4), so the integrated binary and its
tests are reproducible from this branch.

* `core.json`: the core serves the node, token and focus routes listed here
  (C2, C3, `src/core_nodes.rs`); every other reserved route still goes to the
  legacy capability. Minor 5 added the reserved routes `/auth/login`,
  `/auth/logout` and `/auth/jwks`, which C1's local login already serves.
* `contract.schema.json`: embedded by `src/contract.rs`; every core call's
  arguments are checked against `rpc.<method>.request`, and the C7
  conformance suite checks answers against `rpc.<method>.response`.

Do not edit; regenerate the source with
`tools/controller_migration/manifest_gen.py` there and copy again.

| File | SHA-256 |
|---|---|
| `core.json` | `41cb69db7e53c32460d631464314a7b7f0294a8bc7cb91d9257cae9fb7421ab1` |
| `contract.schema.json` | `fd42010fe4a9a61d9729a04997b3e15edd2c8d652b08fbe3d47ee77d87e6dd04` |

Not copied, read in place: `contract.md`
(`4d773b2c54812efe34b8b27f9702cd994634721c5bb85797e0bd88e686f7b238`) and
`overrides.json`
(`0a4cf1dbf6d36de9a00d2650ef353c3053e52d1dc1ee354ba478954d677f7d9e`).

INT-1 used `core.json` `f2823969039b95e2e573ea36867633597c16cd7c39d5740a5d188c3476c63822`
(core minor 4).

The C7 conformance input `tests/fixtures/c7/manifest-requires.json` holds
the core requirements, provided contracts and `setting`/`secret`/`network`
leases of the 25 manifests under `capabilities/*/manifest.json`, with the
SHA-256 of each source manifest.
