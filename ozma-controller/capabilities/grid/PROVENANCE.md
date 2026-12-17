# Grid contract copy (read-only input to P1)

Byte copies of the K-grid contract files, taken from
`/applications/data/projects/ozma/capabilities/grid/` (untracked in that
checkout, branch `main`, on 2026-12-15) so the P1 tests and gate are
reproducible from this branch. Do not edit; regenerate the source with
`tools/controller_migration/manifest_gen.py` and `fixtures/capture.py` there
and copy again.

| File | SHA-256 |
|---|---|
| `manifest.json` | `fb30b85d6bed40ce6fd1c8883260114c9521e61b0b50957f0fac515b5c1c16fa` |
| `contract.schema.json` | `e8b9390b04a3e179576d9e7c370311537df8f090097c7615c26c5b97faa3d644` |
| `fixtures/http.json` | `dcab392430d7f7f6c6167bb75d68bf6683d3bdb45c5b06c2fc09759f2178c9d0` |
| `fixtures/denied.json` | `2182641d35a806198965e78c0e708ae451e7dea209693855d60fefa23321c8ba` |
| `fixtures/events.json` | `7785245f20addf97c6de681bbb890fa57243be998deff9eabae67e8c931641e9` |

Not copied, read in place: `contract.md`
(`894d5dd9e996abb6be4f83e17bbe3e51f3a5cb6b2f4c00c1801e4b7ec4718601`),
`overrides.json` (`4a707118548c3e0815e205f94ed6f693837ad234425ccda0849b97c635955d3b`),
`fixtures/capture.py` (`521e668d4d473eda26a997b61877c6b71ad9e12e060efbeb06d46b47fb59edd9`).

The fixtures were captured from `controller/api.py` in process (FastAPI
`TestClient`, auth enabled, `GridService(name='Fixture Grid')`, no health
loop). The deployed controller cannot set the grid name (legacy defect 8:
`Config` has no `grid_name`), so replays through the edge see `Ozma Grid`
and normalise `/grid_name`.
