# Core table copy (read-only input to INT-1)

Byte copy of `capabilities/core/core.json` (A3/A4 output: core contract
version, topics, reserved routes, extension points), taken from
`/applications/data/projects/ozma/capabilities/core/` (untracked in that
checkout, branch `main`, on 2026-12-16), so the integrated binary
(`src/core_nodes.rs`) and its tests are reproducible from this branch. The
core serves the node, token and focus routes listed here (C2, C3); every
other reserved route still goes to the legacy capability. Do not edit;
regenerate the source with `tools/controller_migration/manifest_gen.py`
there and copy again.

| File | SHA-256 |
|---|---|
| `core.json` | `f2823969039b95e2e573ea36867633597c16cd7c39d5740a5d188c3476c63822` |

Not copied, read in place: `contract.md`
(`4509dc2f7add9dca05954f2a189e5b7fa27a6f4ef5dd635261f4a4ac82462403`),
`contract.schema.json`
(`040f180d6245bc66acff3d94ccd8877abd22108c7fc4d6fbbb3f6bd1998219a8`),
`overrides.json`
(`495288d0facbc43b92c2702d71f5e337e59950308bf281d1623d1fd8eb331da2`).
