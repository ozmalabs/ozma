# ozma-controller-auth

Controller core auth, plan node C1 (`docs/controller-capability-migration-plan.md`,
Lane C): what `controller/auth.py`, `users.py`, `permissions.py`,
`api_origin.py`, `audit_log.py` and the local-login part of `idp.py` did,
in Rust, reading and writing the same files and tokens. `ozma-controller`
uses it with `--core-auth` (experimental; see that crate's README).

Status: development. The Python controller stays the production default.

## Modules

| Module | Python | What |
|---|---|---|
| `users` | `users.py` | `users.json` store: `User.from_dict` defaults, entries without `id`/`username` skipped, `zone` kept, `flock` on `users.json.lock`, atomic replace through `users.tmp` (0600), written byte-identical to `json.dumps(data, indent=2)`. Re-reads the file when another process replaced it. |
| `password` | `auth.hash_password`, `verify_password` | Argon2id v19, m=65536, t=3, p=1, 16-byte salt, 32-byte tag, PHC form. Any other record (PBKDF2, other variant or cost, padded base64) fails without running the KDF. |
| `keyfile` | `key_at_rest.py`, `auth.load_jwt_keypair`, `pairing.MeshCA` (read) | AES-256-GCM envelopes (`purpose`, `kdf`, `salt` as AAD), raw/HKDF/scrypt master keys from `OZMA_CONTROLLER_MASTER_KEY_FILE`, `OZMA_CONTROLLER_KEY_PASSPHRASE_FILE` or `state/controller-master.key`, `O_NOFOLLOW` reads refusing group/other modes, atomic 0600 writes. Loads or generates `state/controller-jwt.key` (`OZMA_JWT_KEY_FILE`); reads the controller identity key from `mesh_registry.json`. A missing or wrong master key is an error, never a new key. |
| `jwt` | `create_jwt`, `verify_jwt`, `IdentityProvider.jwks` | Ed25519 `EdDSA`, header `{"alg":"EdDSA","typ":"JWT"}`, claims `sub, scopes, iat, exp[, aud, iss]`, unpadded base64url. JWKS `kid` = first 16 hex of SHA-256(public key). |
| `scopes` | `SCOPE_*`, `has_scope`, role mapping in `create_token` | owner → read, write, admin; guest → read; other roles → read, write. Hierarchy admin ⊇ write ⊇ read. |
| `authn` | `auth_middleware`, `_ws_auth_context`, `_node_bearer_identity` | Request identity: auth disabled, WireGuard bypass (10.200.0.0/16 plus the mesh ULA /48), bearer JWT, WebSocket `?token=`, node tokens (`node_tokens.json`, `OZMA_NODE_API_TOKEN`). JWTs are revalidated per request (D3). `CoreAuthenticator` implements `ozma_capability::edge::Authenticator`. |
| `api` | `/api/v1/auth/token`, `/api/v1/users*`, `idp.handle_login/logout/userinfo/jwks` | The core routes with Python's shapes; D6 on `PUT /api/v1/users/{id}`; local login on `SessionStore`. |
| `sessions` | `IdentityProvider` sessions | `ozma_session` cookie, TTL, 10 000 / 50-per-user caps. A session is never an API credential. |
| `permissions` | `permissions.py` | use < manage < admin < owner, parent-machine owner, unowned nodes; `authorize_owner_change` (D11). |
| `origin` | `api_origin.py` | `parse_https_origin`, `discovered_controller_origin`. |
| `audit` | `audit_log.py` | v2 chain (SHA-256 or HMAC-SHA-256, `OZMA_AUDIT_HMAC_KEY_FILE`), head-state sidecar with MAC, v1 verification with restart boundaries; `verify_file` gives `verify_chain`'s fields and reasons; `AuditLog` appends as `log_event` does and refuses to extend a chain that does not verify. |
| `rpc` | `users.authenticate`, `users.get_by_username`, `users.get_user`, `auth.public_key` callers | Core contract `users.authenticate` (allow-list, rate limit), `users.find`, `users.get`, `identity.public_keys` as a `CoreService`. |
| `legacy_policy`, `edge` | `_AUTH_EXEMPT`, `_NODE_TOKEN_PATHS`, `_ADMIN_PREFIXES`, `_required_scope` | Route classes of the `legacy` capability, its generated route table, and the edge step that authenticates for it. |
| `pyjson` | `json.dumps` | Byte-exact CPython JSON output (canonical, v1, indent=2, compact), `repr` floats via Ryu. serde_json is built with `float_roundtrip`: its default parser reads some timestamps one ulp off, which breaks audit preimages. |

## Defects fixed

| ID | Python | Core | Where |
|---|---|---|---|
| D3 | A JWT survives user deletion and role changes until it expires (24 h). | The token's subject must be a current user, and its scopes are capped at the current role, on every request. The legacy `sub: "admin"` token stays valid while a legacy admin password is configured. | `authn::CoreAuth::verify_token`, `scopes::effective` |
| D6 | `PUT /api/v1/users/{id}` is mapped to admin by the middleware, so members cannot edit themselves. | Write scope and the caller's own ID, or admin. Only admin may change `role` (ignored otherwise, as in the handler). | `api::update_user` |
| D11 | `PUT /api/v1/nodes/{id}/owner` needs write only, no user or per-node check. | Admin, or the node's (or its parent machine's) owner; an unowned node only by admin; a non-empty new owner must exist (400 `owner_user_not_found`, 403 `owner_change_forbidden`). The route is C2's; it calls the check. | `permissions::authorize_owner_change` |

## Tests and gate

* `cargo test -p ozma-controller-auth`: unit tests against Python-written
  fixtures in `tests/fixtures/python` (JWT key envelope and master key,
  tokens, password record, `users.json`, unkeyed/keyed/v1 audit chains),
  written by the controller's own modules with
  `tests/fixtures/make_python_fixtures.py`.
* `gate/compat.py CONTROLLER_DIR target/release/ozma-controller-auth`:
  both directions against the live Python modules (JWT, JWKS, key envelope,
  password records, audit verdicts on clean, tampered, truncated,
  stateless and wrong-key chains, mixed Rust/Python appends, API origins).
* `gate/run_gate.sh`: C0 scenarios 09, 10 and 14 through
  `ozma-controller --core-auth`, in a sandbox; `gate/check.py` accepts only
  the differences in `gate/expected-differences.json`.
* `gate/run_b3_core_auth.sh`: B3's gate with the full controller through
  `--core-auth`.

Results: `gate/RESULTS.md`. The binary `ozma-controller-auth` exposes the
formats for these checks (`jwt-issue`, `jwt-verify`, `jwks`,
`hash-password`, `verify-password`, `audit-verify`, `audit-append`,
`origin`).

## Not here

* Node registry and node tokens are C2's (`ozma-controller-core`); until
  then node credentials are looked up read-only in the Python token store.
* `audit.append`, the audit routes and the single audit writer move when
  the core takes `/api/v1/audit` (the Python `AuditLogger` still writes).
* Key store and scoped secret handles are C4's. `keyfile` reads only the
  two keys C1 needs and never hands out key bytes.
