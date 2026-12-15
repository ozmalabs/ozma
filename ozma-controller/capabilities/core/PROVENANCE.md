# Core contract copy (read-only input to INT-1 and C7)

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
| `core.json` | `1bd3eaf89efb039957f4b3079c341a2167ada401e54fbb8d50a51b7473bbf1f3` |
| `contract.schema.json` | `25bb485957bf0e5c41ff97043e965b2504c9ff3d69a0d6b0e74edf44a590111d` |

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
