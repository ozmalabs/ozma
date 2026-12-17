# Discovery contract copy (read-only input to B6)

Byte copies of the K-discovery contract files, taken from
`/applications/data/projects/ozma/capabilities/discovery/` (untracked in that
checkout, branch `main`, on 2026-12-15) so the B6 tests and gate are
reproducible from this branch. Do not edit; regenerate the source with
`tools/controller_migration/manifest_gen.py` there and copy again.

| File | SHA-256 |
|---|---|
| `manifest.json` | `a1554690627a58c31750b4092c820706562ffac95a92920e3ccf1aeabdcdb559` |
| `contract.schema.json` | `eb36d3014ccd45c4b326b611f9d140ccf808ffcc9cae7884a5c1043869dee83c` |
| `overrides.json` | `b3f73b8376d25c2c175b953f3e5e0538745b530f8a1a160748b62eccf925e8f2` |

Not copied, read in place: `contract.md`
(`a095c8847e4f43f467f7cdded6b0e6e57d12c2a95ee66b41ba0cb4b6c4842810`).

The fixture `fixtures/http.json` is captured by the B6 gate
(`gate/b6_gate.py series` against main.py served directly in the gate
sandbox, with the auto-configure state `gate/b6_gate.py devices` writes);
it is not part of the K-discovery output.
