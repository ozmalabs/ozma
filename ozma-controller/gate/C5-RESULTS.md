# C5 results: core state import and reverse export

C5 imports the Python controller's core-owned state into the Rust core's
own directory, with a backup first, and exports it back in the formats the
Python controller loads, so the G-core cutover and a rollback lose nothing.
Branch `controller-migration/c5-state-import` on INT-2 (`d3b17888e`).
Recorded 2026-12-15 on a shared host. Every gate ran in a user and network
namespace (`unshare -rn`) or the gates' own bubblewrap sandbox; nothing
bound 7380, and the main checkout's `controller/` state, `scan_data` and
`msp_data` were not read or written (the Python code under test is this
branch's `controller/`; the C0 harness and scenarios were read from the main
checkout's `tools/` and `docs/`).

## Commands

| Command | What it does |
|---|---|
| `ozma-controller state import --from <controller dir> --state <dir> [--node-token-store FILE] [--mesh-ca-dir DIR] [--force]` | Validates the source in memory, backs it up to `<state>/backups/import-<ts>/`, builds `<state>/core` in a staging directory, opens it with the core's own stores, swaps it in with one `rename`. Prints a JSON report with counts. |
| `ozma-controller state export --state <dir> --to <dir>` | Writes a controller directory main.py loads unchanged, plus `ozma-core-export.json` with what only the core keeps. `--to` must be new or empty. |

Code: `ozma-controller/src/state_migration/` (`mod.rs` CLI and file
helpers, `legacy.rs` reading and validation, `import.rs`, `export.rs`,
`pyformat.rs` Python byte formats); `src/main.rs` dispatches `state` before
the server starts. Defaults follow the Python paths:
`--node-token-store` = `<from>/node_tokens.json` (`OZMA_NODE_TOKEN_STORE`),
`--mesh-ca-dir` = `<from>/mesh_ca` (`OZMA_MESH_CA_DIR`). They are flags,
not read from the environment, so an `OZMA_*` variable of a running
controller cannot redirect the source. The master key is the one the core
uses: `state/controller-master.key` (copied), or
`OZMA_CONTROLLER_MASTER_KEY_FILE` / `OZMA_CONTROLLER_KEY_PASSPHRASE_FILE`
(not copied; the operator keeps it).

Exit status 0 (imported, unchanged or exported), 1 (refused or invalid,
with the reason on stderr), 2 (usage).

## What is imported and exported, per file

`<state>/core` is laid out as a controller directory, so
`KeyPaths::for_controller(<state>/core)` and `UserStore::open` find the
shared-format files where they look. Directory 0700, every file 0600.

| Python file | Core state | Import | Export |
|---|---|---|---|
| `users.json` (password hashes, roles → scopes, email, connect account, times, zone) | `core/users.json` | byte for byte, after the checks below | byte for byte |
| `node_tokens.json` (tokens, source, `updated_at`, tombstones) | `core/nodes.json` `tokens`, sealed with the C4 node-token key | parsed | rendered as `NodeTokenStore._save` writes it (0600) |
| `nodes_meta.json` (`vm_guest_ip`) | `core/nodes.json` `meta` | parsed | rendered as `AppState._save_meta` writes it (0644, Python's mode) |
| `state/controller-master.key` | `core/state/controller-master.key` | byte for byte | byte for byte |
| `state/controller-jwt.key` | `core/state/controller-jwt.key` | byte for byte (required: Python creates it at boot) | byte for byte |
| `mesh_registry.json` (controller identity, Ed25519 mesh CA, paired nodes, revocations) | `core/mesh_registry.json` | byte for byte | byte for byte |
| `key_data/key.json`, `blob_auth.key`, `unlock_state.json` | `core/key_data/` | byte for byte | byte for byte |
| `mesh_ca/` (`OZMA_MESH_CA_DIR`: current, staged, previous, rotation state) | `core/state/mesh-ca-x509/` | C4.1 `mesh_ca_x509_import` (from the backup copy) | C4.1 `mesh_ca_x509_export` to `mesh_ca/` |
| core only: `state/controller-jwt.key.{ring,revoked}.json`, `state/controller-keystore.{key,json}` | same paths | byte for byte when present; the root is created when absent | byte for byte (Python ignores them) |
| core only: `state/mesh-ca-x509/` in the source (the integrated binary imported the CA already) | kept | kept if its current CA is the PEM directory's, else refused | via `mesh_ca/` |
| export sidecar `ozma-core-export.json` | `core/nodes.json` `nodes`, `focus`, `generation`; `core/settings.json` | parsed strictly | written (0600) |
| — | `core/import.json` | source and state digests, counts | not exported |

Core state with no persisted form, and what the import reports for it:

* Settings store (C7): Python has no settings file. Values a capability
  wrote through `settings.set` travel in the sidecar. The legacy env/config
  read-through values (`core_settings::legacy_values`: environment and
  `idp_config.json`) are not copied: the core keeps reading them in place at
  revision 0, so cutover and rollback both see the operator's current
  configuration (copying them would freeze them at revision 1). The report
  gives their count (`settings.read_through_in_place`, 7 on the fixtures).
* Resource ownership entries and extension registrations (C7): bound to a
  capability generation (RES-10: "removed when the capability unregisters";
  `extensions.register`: "dropped at drain"), so every restart starts empty
  and capabilities register again. Nothing to import or export.
* Login sessions: in memory in both controllers (`idp.py`,
  `ozma-controller-auth/src/sessions.rs`). Users sign in again after the
  cutover, as after any restart.
* Focus and the active scenario: Python persists neither (D4), so a Python
  source gives none; an export carries them in the sidecar.

Left in place and reported (`not_core_state_left_in_place`), migrated at
their owner's cut: `scenarios.json` (automation), `mesh_network.json`
(mesh-connect), `idp_config.json` (identity-services), `audit_logs/`.

## Validation (fail closed)

`legacy.rs` is stricter than the Python loaders, which skip what they do
not understand. Each case below is an error naming the file and the field,
never a value, and nothing is written (the staging directory, this run's
backup and any directory the run created are removed):

* any file: not JSON, a symlink, not a regular file, over 16 MiB;
* `users.json`: unknown top-level or user or zone field, no `users` list,
  a user without `id` or `username`, a repeated `id` or `username`, a role
  outside `owner`/`member`/`guest`, wrong types, a zone without `id` or
  `owner_user_id`;
* `node_tokens.json`: unknown field, empty token, a `source` outside the
  four the core has, a non-numeric `updated_at`, a tombstone for a node
  that also has a token, a version other than 1;
* `nodes_meta.json`: any key besides `vm_guest_ip`, an empty entry;
* `mesh_registry.json`: unknown top-level field; keys that do not decrypt
  under the master (the key store refuses to open);
* `key_data/key.json`: a blob `zk_store::validate_blob` refuses or the key
  store reports invalid;
* JWT key missing or not decrypting; master key missing;
  `state/controller-keystore-rewrap.json` present (interrupted re-wrap); a
  staged X.509 rotation (`next.json`); a mesh CA certificate without its
  key or unparsable PEM; the core's X.509 store and the PEM directory
  naming different current CAs;
* sidecar: unknown field at any level (a node record with `api_token` is
  refused), repeated node IDs, settings entries without `value`, revision
  ≥ 1 and writer.

Node IDs that fail NODE-ID-SEGMENT are counted
(`node_ids_not_one_segment`), not refused, as `core.json` asks of the
cut-over (0 in every fixture).

## Round trip

Each fixture goes import → export (E1) → import → export (E2).

* Every Python-written file in E1 is byte-identical to the source, except
  where a normalisation below applies.
* E2 is byte-identical to E1 (files and modes).
* The two core states are equal once unsealed: registry state (nodes,
  focus, tokens, tombstones, meta, layout flags, generation), every
  byte-copied file, the JWT `kid`, the X.509 CA (key IDs, certificate DER,
  previous key and overlap).

Normalisations (semantically equal; each is reported in the import's
`normalised` list when it applies):

| Field | Why it cannot be byte-identical | Handling |
|---|---|---|
| `core/nodes.json` sealed tokens, `core/state/mesh-ca-x509/*.json` envelopes | fresh nonces on every seal | compared unsealed |
| `node_tokens.json` in a form Python accepts but never writes: bare `{node: entry}` map, integer `updated_at`, missing `source`, whitespace around a token | `NodeTokenStore._load` tolerates them; `_save` writes the versioned, sorted, float form | rendered as `_save` writes it, the same bytes Python's next save would produce |
| `nodes_meta.json` key order | Python keeps insertion order, the core a map | node IDs sorted; Python's own reload gives the same dict (`python-unsorted-meta` fixture) |
| `mesh_ca/` with a staged pair, or a previous key past its overlap | `MeshCaIssuer.initialise` installs the staged pair and drops an expired previous key | C4.1 does the same at import; `mesh-ca.rotation.json` re-rendered as `_write_rotation_state` |
| `state/controller-keystore.{key,json}` from a pure Python source | Python has no core root; one is created at import | a new root per import of a Python directory; after the first export the root travels with it |
| sidecar focus naming a node not in the registry | inconsistent | focus cleared, reported |

Python defects that make a field non-round-trippable through Python, and
how they are handled:

| Defect | Effect on the state | Handling |
|---|---|---|
| D4 (registry, focus, scenario not persisted) | node records, owners, shares, seat configuration, capabilities, registration source, focus and the active scenario have no Python file | exported in the sidecar; Python ignores it (a rollback loses them in Python, as a Python restart does); importing the export restores them |
| D3 (JWTs not tied to users; no revocation or rotation) | the core's JWT ring and deny-list have no Python reader | exported beside the key, byte for byte; while Python runs after a rollback, revoked tokens and retired keys behave as in Python (revocations hold again after re-import) |
| D1, D2 (tombstone cleared, caller-chosen tokens) | during a rollback Python may rewrite `node_tokens.json` | re-import takes Python's current file; the sidecar's digest of the file it was exported with makes the import report "changed since the export" |
| D10 (capability order by hash seed) | none in Python files (Python does not persist capabilities) | the sidecar keeps the core's stable order |
| D5–D9, D11 | behaviour only, no persisted field | — |
| `UserManager._load` skips users without `id`/`username` and drops unknown fields; `NodeTokenStore._load` drops empty tokens and keeps any `source` string; `AppState._load_meta` treats a corrupt `nodes_meta.json` as empty and overwrites it later; an unknown role becomes `member` in the core | importing these as Python loads them would silently lose a user, token, tombstone or VM address, or change scopes | refused (see Validation) |
| `nodes_meta.json` is read relative to the working directory (`Path("nodes_meta.json")`) | a Python controller started elsewhere does not find it | the export writes it in the controller directory, where main.py runs |
| Python settings live in the environment | values written through `settings.set` cannot be expressed | sidecar only; Python uses its environment after a rollback |

## Gate results

| Gate | Result |
|---|---|
| `cargo clippy -p ozma-controller --all-targets -- -D warnings` | clean |
| `cargo test -p ozma-controller -p ozma-controller-core` | all pass: 15 test binaries, 135 tests, 0 failures (includes the C5 tests below and the unchanged C7 conformance, INT-2 and B5-real-core suites) |
| C5 unit tests (`--lib state_migration`) | 6 pass: validation rules, errors without values, Python byte formats |
| C5 integration (`tests/c5_state.rs`) | 8 pass (below) |
| C5 gate (`gate/c5/run_gate.sh`, `/tmp/c5-gates/run/report.md`) | **GATE PASS**: 18 fixtures, 0 failing (below) |
| C0 replay (`gate/int1/run_replay.sh`, `OZMA_GATE_C0_REPO` = main checkout, read-only) | **GATE PASS**; `report.md` byte-identical to `gate/int1/REPLAY-REPORT.md` (INT-1, C7, INT-2) |
| C1 gate (`ozma-controller-auth/gate/run_gate.sh`, foreground) | **GATE PASS**; `report.md` byte-identical to INT-2's (`/tmp/int2-gates/c1/report.md`) |
| C1 `compat.py` (`/usr/bin/python3`, under `unshare -rn`) | 56 checks, 0 failures |
| C4 gate (`ozma-controller-keystore/gate/run_gate.sh /usr/bin/python3 /tmp/c4-venv/bin/python`) | **PASS**: build, clippy, tests (keystore `ttl_close_and_limits` passed; run alone); `compat.py` 51 and 52 ok lines, `compat_mesh_ca.py` 30/30 with each interpreter, 0 failures (as INT-2) |

`tests/c5_state.rs` (fixture built in Rust in the Python formats: three
users with every field and a zone, four tokens from each source with
`updated_at` 0.0 and fractional, two tombstones, two `vm_guest_ip`s with a
non-ASCII node ID, JWT key and master, Ed25519 registry with a paired node,
a `none` key store blob, an X.509 CA rotated with a 30-day overlap):

| Test | Checks |
|---|---|
| `round_trip_is_lossless` | counts; then the core "runs" (two registry nodes with owner, shares, seats, capabilities, source; focus and a bound scenario; generation 7; two settings): E1's 13 Python files byte-identical to the source, export modes, S2 equal to S1 unsealed, E2 byte-identical to E1 |
| `the_core_opens_the_imported_state` | the binary's own `core_auth::setup` on `<state>/core`: every node token, the tombstones and meta through the registry, the same JWT `kid`, the controller identity, users with email; no plain token file in the core state |
| `idempotent_and_refuses_to_overwrite` | a second import reports `unchanged` and writes nothing; a changed core state is refused without `--force` and replaced with it (old state in `backups/…/core-replaced`); a core state the server created itself is refused |
| `bad_inputs_fail_closed_and_write_nothing` | 22 corrupt, partial, unknown-field and inconsistent inputs (list above): error names the file, no token in the message, no state directory created, an existing one unchanged |
| `a_kill_at_any_step_leaves_the_old_or_the_new_state` | SIGKILL of the binary paused after the backup, after the first staged file, after staging and after the swap, both for a first import and for `--force` over an existing state: before the swap the old state (or none) is intact, after it the new state is complete; the next run finishes, moves the leftover into `backups/` and the replaced state is kept |
| `permissions_are_private` | every file 0600 and directory 0700 under `<state>` (core and backup), also for a 0644 source file |
| `no_secret_is_printed` | stdout and stderr of import, export, a forced re-import and a failing import contain no token, password hash, master key (hex, base64), JWT key ciphertext or PEM key |
| `python_tolerances_are_normalised_and_reported` | bare-map tokens with integer times and padded tokens, unsorted meta: reported, exported in Python's own `_save` form |

C5 gate (`run_gate.sh`: clippy and the tests above, then `c5_gate.py`
under `unshare -rn`). Fixtures: `python-all-fields` and
`python-unsorted-meta` are written by the Python controller's own modules
(`make_fixture.py`: `UserManager` with owner, member, guest, migrated admin,
a login, a role change and a zone; `NodeTokenStore` with all four sources
and two tombstones; `AppState._save_meta`; `load_jwt_keypair`;
`pairing.MeshCA` with an approved and a revoked node; `key_store` password
blob with a failed unlock; `MeshCaIssuer` rotated with a 30-day overlap).
The 16 `c0/*` fixtures are the final state of every C0 scenario, run by the
C0 harness in process against this branch's controller (`capture_c0.py`).
"python checks" counts the `python_check.py` lines: byte comparisons plus
`UserManager`, `NodeTokenStore`, `AppState`, `load_jwt_keypair` (a JWT
issued with the source key verifies with the exported one),
`pairing.MeshCA`, `key_store.KeyStore` (unlocks with the password to the
same footage subkey) and `MeshCaIssuer` loading the export as the source.

| fixture | import | idempotent | round trip | E1 == E2 | Python loads, bytes equal | 0600/0700 | no secret printed | python checks | users | tokens / revoked | nodes_meta | mesh CA |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| python-all-fields | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 23 | 4 | 4 / 2 | 3 | yes |
| python-unsorted-meta | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 23 | 4 | 4 / 2 | 3 | yes |
| c0/auth-disabled | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 10 | 0 | 1 / 0 | 0 | - |
| c0/focus | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 9 | 0 | 1 / 0 | 1 | - |
| c0/heartbeat | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 5 | 0 | 0 / 0 | 0 | - |
| c0/node-fields | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 8 | 0 | 1 / 0 | 0 | - |
| c0/node-removal | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 9 | 0 | 1 / 0 | 1 | - |
| c0/node-removal-auth | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 10 | 1 | 1 / 0 | 0 | - |
| c0/node-sessions-errors | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 5 | 0 | 0 / 0 | 0 | - |
| c0/node-token-auth | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 11 | 1 | 2 / 0 | 1 | - |
| c0/node-token-open | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 8 | 0 | 1 / 0 | 0 | - |
| c0/register-profiles | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 9 | 0 | 1 / 0 | 1 | - |
| c0/reregister | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 8 | 0 | 1 / 0 | 0 | - |
| c0/restart-recovery | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 11 | 2 | 3 / 0 | 1 | - |
| c0/scenario-focus | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 9 | 0 | 1 / 0 | 1 | - |
| c0/status-events | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 10 | 2 | 1 / 0 | 0 | - |
| c0/token-fallback | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 10 | 1 | 0 / 1 | 0 | - |
| c0/users-scopes | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 10 | 4 | 1 / 0 | 0 | - |

On every fixture the export's Python files are byte-identical to the
source; the only normalisation that fired is the sorted `nodes_meta.json`
of `python-unsorted-meta`, which `AppState` loads to the same dict.

Notes on the runs: the first gate run failed on clippy (`needless_borrow`
in `import.rs`), the second on `c0/auth-disabled` because `python_check.py`
required at least one user (that scenario leaves an empty `users.json`).
Both were fixed; the full `run_gate.sh` run recorded here passed end to end.

## Remaining gaps

C6 and G-core:

* The running binary still reads `users.json` and the key files from
  `--controller-dir` (`core_auth::setup`, `KeyPaths::from_env`); only the
  registry (`nodes.json`) and the settings store are already read from
  `<state>/core`. G-core points `core_auth::setup` at `<state>/core`
  (`the_core_opens_the_imported_state` runs exactly that), which needs a
  configuration switch and main.py no longer writing those files (C6: the
  auth shim, `UserManager` re-reading `users.json`).
* `--legacy-node-tokens` still writes the plain `node_tokens.json` into the
  controller directory after every registry change (C6 turns it off).
* Python's `MeshCaIssuer` still rotates (C6). The import refuses when the
  core's X.509 store and the PEM directory disagree, so a rotation on one
  side between import and cutover is caught, not merged.
* Audit log (`<controller>/audit_logs`, C1's v2 chain, the core is its
  writer since C7) and `OZMA_AUDIT_HMAC_KEY_FILE` are not moved: the core
  appends in place.
* A source configured with `OZMA_JWT_KEY_FILE` outside `state/` is refused
  (no `state/controller-jwt.key`); copy the key there first. An external
  master key file stays where it is and must be configured for the core.
* Neither command locks against a running Python controller or core:
  stop both first (each Python file is replaced atomically, so a single
  file is never torn, but files could come from different moments). The
  import holds an `flock` on `<state>` against a second import.
* G-core's synthetic session-lifecycle replay (C0 method: register,
  heartbeat, focus switch, token rotation, restart) on an imported state is
  not done here; C5 provides its state export (`state export`), which the
  replay's `state_export_cmd` can use.

## Commits (on `d3b17888e`)

| Commit | Subject |
|---|---|
| `c4ed822c2` | feat(controller): import the Python controller's core state and export it back (C5) |
| `599633ba2` | test(controller): C5 round trip, fail-closed inputs, kill points and the Python loaders |
| (this file) | docs(controller): record the C5 results |
