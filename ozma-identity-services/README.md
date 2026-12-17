# ozma-identity-services

Rust implementation of `org.ozma.controller.identity-services` 1.0 (plan node
`R-identity-services.impl`): the 11 routes (12 route/method pairs) A3 assigns
to identity-services, the provided method `idp.validate_session` (the
contribution to the core's `auth.browser_session` extension point), and the
Vaultwarden manager, as an `ozma_capability::Capability`. It runs in process
(`Host::attach_in_process`) or as the process capability

```
ozma-identity-services-capability --manifest <signed manifest>
    [--state-dir <dir>] [--idp-config-dir <dir>] [--vault-data-dir <dir>]
    [--docker [--docker-binary <path>]]
```

Contract inputs: `capabilities/identity-services/` (ABI 1.1, revision 6;
copied to `fixtures/contract-manifest.json` and
`fixtures/contract.schema.json`), `capabilities/core/` (K-core.5 shapes, the
`auth.browser_session` point of K-core.2) and C1's `ozma-controller-auth`
(branch `controller-migration/c4-keystore`, commit `dcda0fe24`) for the JWT,
JWKS and session formats.

## What it does

| Legacy | Here | Notes |
|---|---|---|
| `idp.IdentityProvider` sessions | `src/sessions.rs` | In memory, `token_urlsafe(32)` IDs, the TTL in force at creation, 10 000 / 50-per-user caps with oldest-first eviction, expired sessions deleted on validation. Same format and caps as C1's `sessions.rs`. |
| `login_page`, `_safe_redirect` | `src/page.rs`, `src/page_template.rs` | Byte-identical page (the template is generated from the f-string in `idp.py`). |
| `handle_login` | `src/handlers.rs`, `src/form.rs`, `src/cookies.rs` | Starlette `request.form()` (python-multipart splits on `&` and `;`, last value wins, multipart text fields), `users.authenticate` in the core, 303 with the Starlette cookie layout. |
| `handle_logout` | `src/handlers.rs` | Revokes `context.session` when `auth_method` is `browser_session`; 303 to `/auth/login` with the deletion cookie (D-COOKIE-DEL). |
| `userinfo_endpoint` | `src/handlers.rs` | The principal the edge established (browser session or controller JWT) → `users.get` → `{sub, preferred_username, name, email}`; an OIDC access token when the `authorization` header reaches the capability. |
| `oidc_discovery`, `jwks`, `api.py` minimal discovery | `src/oidc.rs`, `src/jose.rs` | Legacy documents; JWKS from `identity.public_keys` (purpose `jwt`; the current key, then keys still in `verify_until`). |
| `token_endpoint` (501), `/auth/authorize` (advertised, not served) | `src/oidc.rs` | **Opt in** with `oidc_clients`: the authorization-code flow (below). Without clients `/auth/token` is legacy's 501, byte for byte. |
| `social_redirect`, `social_callback` | `src/federation.rs`, `src/jose.rs` | Legacy behaviour by default (no outbound call). **Opt in** with `federation_exchange`: PKCE + nonce, code exchange, ID-token verification, account links. |
| `IdentityProvider.validate_session` | `src/rpc.rs` | `idp.validate_session {session_id}` → `{valid, user_id}`; callers `core` and `network-services` only. |
| `vaultwarden.VaultwardenManager` | `src/vault.rs` | Status, backup paths, SSO config, start, health loop; Docker opt in twice; secrets sealed under the declared leases and passed as files. |
| `api.py` Vaultwarden routes | `src/handlers.rs`, `src/pydantic.rs` | `VaultOidcRequest` validated as FastAPI does. |

### Keys and secrets

No private key is in this process.

| Key or secret | Where | How it is used |
|---|---|---|
| JWT signing key (Ed25519) | core (C4 ring) | JWKS from `identity.public_keys`. ID tokens through the **proposed** `secrets.open {key: "jwt", operations: ["sign"]}` + `identity.sign {handle, domain: "oidc-id-token-v1", claims_b64}` → `{token}`: the core writes the header (`alg`, `typ`, `kid` of the current key) and refuses claims without `iss`/`sub`/`aud`/`iat`/`exp`, with `scopes`, or living more than 3600 s. |
| Vaultwarden admin token | `<state>/vaultwarden_admin_token.sealed` under `vault-admin-token` (AAD `org.ozma.controller.identity-services/vaultwarden/admin_token`) or setting `admin_token_sealed` | Opened at start and written to `<state>/vaultwarden-secrets/admin_token` (0600, directory 0700) for the container. A legacy plaintext `vaultwarden_admin_token.txt` in the state directory is sealed and removed. |
| Vaultwarden SSO client secret | `<state>/vaultwarden_oidc.json` `client_secret_sealed` under `vault-oidc-client-secret` | Opened at start, written to `vaultwarden-secrets/sso_client_secret`. |
| OIDC client secrets | `idp_config.json` `client_secret_sha256` | Compared by SHA-256 in constant time; never stored in clear. |
| Social client secrets | `idp_config.json` `client_secret` (legacy, plaintext) or `client_secret_sealed` under the **proposed** `social-client-secrets` lease | Only with `federation_exchange`. |

Handles are closed (`secrets.close`) after each use.

### Settings and storage

* `identity-services.idp`: `{enabled, issuer_url, session_ttl_seconds,
  public_origin}`. `enabled` replaces `Config.idp_enabled and
  Config.auth_enabled`; `issuer_url` and `session_ttl_seconds` override
  `idp_config.json`; `public_origin` names the controller in the minimal
  discovery document when the IdP is off (default `http://<Host header>`).
* `identity-services.vaultwarden`: `{enabled, data_dir, port,
  admin_token_sealed, oidc_enabled, oidc_client_id,
  oidc_client_secret_sealed, oidc_issuer_url, signup_disabled,
  org_creation_disabled, runtime}`; `runtime: "docker"` is one half of the
  Docker opt-in.
* `idp_config.json` (the `idp-config` storage lease, `--idp-config-dir`):
  the legacy members, plus `social_providers[].{issuer, authorize_url,
  token_url, jwks_uri, userinfo_url, client_secret_sealed}`,
  `federation_exchange`, `federation_links: [{provider, subject | email,
  user_id}]`, `oidc_clients: [{client_id, redirect_uris,
  client_secret_sha256?}]`, `id_token_ttl_seconds` (300),
  `access_token_ttl_seconds` (3600), `code_ttl_seconds` (60). A file that
  fails to load leaves the defaults, as `main.py` did.
* `--state-dir`: sealed Vaultwarden secrets and the materialised secret
  files; `--vault-data-dir`: the `vault-data` lease (default
  `<state>/vaultwarden-data`). Directories stand in for storage leases until
  the host delivers them.

### Authorization-code flow (opt in)

With `oidc_clients` configured:

* `GET /auth/authorize` (route `auth.authorize.public`, **proposed**, not in
  the contract and not in `manifest.json`; dispatched by
  `IdentityServices::dispatch`): `response_type=code` only; unknown
  `client_id` or a `redirect_uri` not exactly registered are answered with
  400, never redirected; `scope` must contain `openid` (others than
  `openid profile email` are dropped); public clients need PKCE `S256`,
  `plain` is refused; `state` returned verbatim, `iss` added (RFC 9207);
  repeated parameters are `invalid_request`; without a browser session 303
  to `/auth/login?redirect_to=<this request>`, or `login_required` with
  `prompt=none`; only a `browser_session` caller is signed in (a JWT caller
  is not a browser login).
* OIDC `auth_time` is emitted only when the core supplies verified end-user authentication time. The browser-session context currently carries no such evidence, so it is omitted. Session creation time is not a substitute. `max_age` fails closed with `login_required` when evidence is absent. A versioned optional browser-session context field is required before this capability can make freshness claims; `prompt=login` must not be enabled until reauthentication can update that evidence without redirecting in a loop.
* `POST /auth/token`: `authorization_code` only; `client_secret_post`, or
  `client_secret_basic` when the header reaches the capability, or `none`
  for public clients; codes are single use (a replay is `invalid_grant` and
  revokes the access token the code produced), bound to client and
  `redirect_uri`, live 60 s; the PKCE verifier must match the challenge, and
  a verifier without a challenge is refused; `Cache-Control: no-store`.
  The ID token has `iss`, `sub`, `aud` = client, `iat`, `exp`, optional
  verified `auth_time`, `nonce` and the profile claims of the granted scopes, and **no `scopes`
  claim**, so `auth.verify_jwt` and the core's verifier refuse it as an API
  credential. The access token is opaque, in memory, and good only for
  `/auth/userinfo`.
* Discovery adds `code_challenge_methods_supported`,
  `token_endpoint_auth_methods_supported`, `claims_supported` and
  `authorization_response_iss_parameter_supported`.

No consent screen: relying parties are configured by the operator.

### Federation (opt in)

With `federation_exchange: true` the redirect adds `code_challenge`
(`S256`) and `nonce`; the callback exchanges the code
(`client_secret_post` with the verifier), verifies the ID token against
the provider's JWKS (`RS256`, `ES256`, `EdDSA`, each only with a key of
its type; `none` and `HS*` refused; `kid` selects the key) and its `iss`,
`aud`/`azp`, `exp`, `iat` and `nonce`, or for an OAuth 2 provider without ID
tokens (GitHub) reads the user endpoint. It signs in the local user that
`federation_links` names for the subject, or for an e-mail address with
`email_verified: true`, after `users.get` confirms the user. No link, no
sign-in; users are never created. States are single use, bound to their
provider, live 600 s and are capped at 1000. Outbound HTTP: one request per
connection, no redirects, no proxy, 10 s, 1 MiB, rustls with the Mozilla
roots (`src/net.rs`).

### Vaultwarden and Docker (VAULT-DOCKER)

Docker socket access is root-equivalent, so the Docker CLI is used only when
the process is started with `--docker` (the operator admits the `docker`
device lease) **and** the setting says `runtime: "docker"`. Otherwise an
enabled Vaultwarden is reported as `error: "container runtime not admitted
(VAULT-DOCKER)"` and nothing runs. The runtime is a trait
(`vault::ContainerRuntime`), so the VAULT-DOCKER proposal (a supervised
service template from service-dispatch) is a second implementation, not a
rewrite. With Docker, `docker run` gets `ADMIN_TOKEN_FILE` and
`SSO_CLIENT_SECRET_FILE` (Vaultwarden's `*_FILE` convention) and a read-only
mount of the secrets directory instead of `-e ADMIN_TOKEN=...`, so the
secrets are no longer in the process list or `docker inspect`; they are
still plaintext files on the host while the container runs.

## Layout and shared code

* `src/pyjson.rs`, `src/pyhttp.rs`, `src/out.rs`, `src/request.rs`,
  `src/pyextra.rs`, `src/net.rs`: copied unchanged from `ozma-mesh-connect`
  (branch `controller-migration/r-mesh-connect`, commit `4929e3b60`; a
  provenance note with the sha256 prefix at the top of each, followed by
  that copy's own note: nodes-proxy `e5af47c06`, observability
  `aec270d8d`). `src/pydantic.rs`: the same file with the mesh-connect
  models replaced by `VaultOidcRequest`.
* Own workspace (excluded in the root `Cargo.toml`) with its own
  `Cargo.lock`: serde_json `preserve_order` and `arbitrary_precision`.

```bash
cd ozma-identity-services
cargo build --offline
cargo clippy --offline --all-targets -- -D warnings
cargo test --offline
python3 fixtures/capture.py [--ozma-repo PATH] [--check]   # about 20 s
```

## Fixtures

`fixtures/capture.py` builds the legacy FastAPI app in process (auth on, a
per-run JWT key, three users) against a copy of `controller/` (default: this
worktree; `idp.py`, `vaultwarden.py`, `users.py`, `auth.py` and the IdP route
block of `api.py` are identical to the main checkout's), wired like
`main.py`, in three scenarios: `off` (no IdP, Vaultwarden off), `http`
(issuer `http://ctrl.example.test`, Google and GitHub, Vaultwarden on with a
fake Docker CLI and a fake health endpoint on an ephemeral 127.0.0.1 port)
and `https`. It never binds 7380 and makes no outbound call. Its TestClient
cookie jar is cleared before every step, so each step sends exactly the
cookie it names.

* `http.json`: 83 steps (all 12 route/method pairs, `idp.validate_session`
  on the legacy object, a session expiry), with the Docker commands, the
  generated admin token and the health hits.
* `interop.json`: the JWT key seed (test only), Python's JWKS, a Python
  controller JWT and its claims, Python session IDs and `Set-Cookie`
  values, and external ID tokens signed by `cryptography` (RS256, ES256).
* `verify_rust.py`: checks Rust artefacts with the controller's Python
  (`IdentityKeyPair.verify`, `auth.verify_jwt`, `SimpleCookie`).

`tests/fixtures.rs` replays every step through the B1.1 host, an edge model
(`tests/support`: A4.4 browser sessions through `idp.validate_session`,
scopes from the mock core, the Origin check) and the mock core (the
capture's users and JWT key). Normalisations: **N1** session IDs and OAuth
states bound per side and replaced by placeholders; **N2** the fake
Vaultwarden port and data directory masked, `last_healthy`
(`time.monotonic()`) compared by type; **N3** the deletion cookie's
`expires` (now) masked; **N4** browser-session writes carry
`Origin: <issuer>` (a browser sends it); **N5** answers the edge produces
are compared by status. Headers are compared on the capability's raw
response (before the edge filters `set-cookie`).

Result: **83 steps: 69 exact, 9 classified, 5 compared by status (edge
scope denials).** `vault_docker_commands` matches the legacy Docker
commands after D-VAULT-SECRETS.

Other suites: `tests/oidc.rs` (conformance: code flow, PKCE, nonce, state,
redirect URIs, audience, client authentication, replay and expiry, signing
refusal, legacy 501), `tests/federation.rs` (fake external OIDC provider with
EdDSA and ES256 keys, GitHub-style user endpoint, links, every ID-token
check), `tests/cookies.rs` (http and https issuers under the B1.1 edge and
the A4.5 rule, Origin check), `tests/interop.rs`, `tests/behaviour.rs`
(validate_session callers and schema, extension registration, TTL and
setting overrides, rate limit, sealed secrets and their migration,
persisted SSO settings, process mode), `tests/contract.rs` (manifest deltas,
payload schemas), and unit tests in the modules.

## Manifest

`manifest.json` is the contract manifest with `implementation:
rust-process`, `entrypoint: ozma-identity-services-capability`, no
`worker_group` (python-process only) and four more required core methods:
`identity.sign`, `secrets.seal`, `secrets.unseal`, `secrets.close`. Routes,
resources, provides and dispatch are the contract's (checked by
`tests/contract.rs`).

## Differences from legacy

Classified in the fixtures:

| ID | Steps | What | Class |
|---|---|---|---|
| A44-EDGE-401 | 4 | `/auth/userinfo` without a valid session (none, unknown, revoked, expired): the edge answers 401 instead of the handler's `{"error":"unauthenticated"}`. | Contract (IDS-COOKIE, resolved) |
| A44-LOGOUT-401 | 1 | `POST /auth/logout` without a valid session: 401 at the edge instead of 303 + deletion. | Contract (IDS-COOKIE) |
| A44-USERINFO-JWT | 1 | `/auth/userinfo` with a controller JWT answers the user's claims (legacy: 401). | Contract (IDS-COOKIE) |
| D-COOKIE-DEL | 3 | The deletion cookie adds `HttpOnly`, and `Secure` with an https issuer, so an A4.4 edge forwards it on TLS. | Intentional (cookie rules) |
| N5 | 5 | Scope denials (`denied-*`): same status, the edge's body. | Edge |
| D-VAULT-SECRETS | Docker | `ADMIN_TOKEN=<token>` becomes `ADMIN_TOKEN_FILE=/run/ozma-secrets/admin_token` plus a read-only secrets mount (and `SSO_CLIENT_SECRET_FILE` for the SSO secret). | Intentional (security) |

Not in the fixtures (configuration-gated, error paths or limits):

| ID | What | Class |
|---|---|---|
| D-VAULT-OPTIN | An enabled Vaultwarden starts only with `--docker` and `runtime: "docker"`; otherwise `error: "container runtime not admitted (VAULT-DOCKER)"`. | Intentional (security) |
| D-VAULT-TOKEN | The admin token is sealed at rest; a legacy plaintext file in the state directory is migrated and removed. | Intentional (security) |
| D-VAULT-SSO | `POST /api/v1/vault/oidc` is persisted (sealed) and survives a restart. | Fix |
| D-CODE-FLOW | With `oidc_clients`, `/auth/token` implements the flow and discovery gains four members. | Opt-in feature |
| D-FEDERATION | With `federation_exchange`, the callback signs users in. | Opt-in feature |
| D-THROTTLE | The core's login rate limit shows `Too many sign-in attempts. Try again later.` | New (core limit) |
| D-AUTH-UNAVAILABLE | A core fault on `users.authenticate`, `users.get` or `identity.public_keys`: 503 `Identity service unavailable` (legacy could not fail this way). | New failure mode |
| D-LOGIN-LIMITS | Username over 128 or password over 1024 characters: denied without a core call (contract limits); form bodies over 64 KiB: 413. | Contract limits |
| D-FORM-FILE | A multipart file part is dropped (legacy stringified an `UploadFile`). | Unreachable from the login page |
| D-STATES | OAuth states expire after 600 s and are capped at 1000 on every redirect (legacy pruned only on a callback). | Fix (memory) |
| D-DISCOVERY-ORIGIN | IdP off: the minimal document names `public_origin` or `http://<Host>`; legacy used `request.base_url`, which is https under a TLS uvicorn. | Needs a forwarded origin (below) |
| D-JWKS-ROTATION | JWKS also lists JWT keys still in `verify_until` after the current one. | Only after a rotation |
| D-VALIDATE-SCHEMA | `idp.validate_session` refuses an empty or over-long ID, extra members and callers other than the core and network-services. | Contract schema |
| D-USERINFO-EMAIL | `email` comes from `userView`, which the core contract does not define yet; without it `email` is `""`. | Needs from core |
| D-SESSION-IP | The session record's IP is the first `x-forwarded-for` entry or empty (not observable). | Edge forwards no client address |

## Security notes

* No private key here: the core signs ID tokens and writes their header;
  JWKS comes from the core. ID tokens carry no `scopes`, so they are not
  controller API credentials (checked against both Python's
  `auth.verify_jwt` and the C1 verifier).
* The code flow follows RFC 6749/7636/9207 and OIDC Core where it applies:
  exact redirect URIs, no redirect for client errors, PKCE `S256` required
  for public clients, downgrade refused, single-use 60 s codes bound to
  client and redirect URI, replay revokes the token, `iss` in the response,
  confidential secrets stored as SHA-256 (use secrets of at least 32 random
  bytes; the hash is unsalted).
* Federation trusts only signatures by the provider's keys with the
  expected algorithm family; it never creates users and links by e-mail
  only when the provider says it is verified.
* Sessions: 256-bit random IDs, in memory, capped; `idp.validate_session`
  answers only the core and network-services.
* Cookies: `HttpOnly`, `SameSite=Lax`, `Path=/`, host-only; `Secure` follows
  the issuer scheme as legacy. An http issuer served over TLS loses its
  login cookie under A4.5 (no `Secure` over TLS); configure an https issuer
  when the controller serves TLS.
* Login CSRF: `POST /auth/login` is `auth: none` without an Origin check, as
  legacy (an attacker page can sign a browser into the attacker's
  account). Listing `auth.login.public` for the edge's Origin check would
  close it.
* `redirect_to` is limited to relative paths (`_safe_redirect`) and the
  `Location` is percent-quoted as Starlette does, so `/\host` stays a path.
* Vaultwarden: Docker only by double opt-in; the socket stays
  root-equivalent; secrets as 0600 files in a 0700 directory, mounted
  read-only, plaintext on the host while the container runs; backup paths
  are still host paths (VAULT-BACKUP-PATHS, open), including `rsa_key.pem`.
* Nothing logs a password, token, session ID or secret.

## Needs

From the core (K-core):

1. `identity.sign` domain `oidc-id-token-v1` and the key form
   `secrets.open {key: "jwt", operations: ["sign"]}` for identity-services
   (allow-list), with the header written by the core and the claim policy
   above; ideally the core also pins `iss` to the configured issuer.
2. `email` in `userView` (`users.get`), or `/auth/userinfo` loses the
   address legacy returned (C1's `users.get` answers no `email` today).
3. The contract's `requires` gains `identity.sign`, `secrets.seal`,
   `secrets.unseal`, `secrets.close` (overrides.json, regenerate).
4. The settings shape: `identity-services.idp` and
   `identity-services.vaultwarden` as objects (the contract names dotted
   keys such as `identity-services.vaultwarden.enabled`).
5. Storage leases delivered by the host (state, `idp-config`,
   `vault-data`); `--*-dir` stand in for them.
6. For federation: an egress `network` lease per social provider and the
   `social-client-secrets` secret lease.
7. Session revocation on user deletion: subscribe to the core's
   `user.deleted` (manifest change), or the edge's `require_session` host
   hand-off must also check `users.get` (the browser-session route path
   already does).
8. **C1 overlap.** `ozma-controller-auth::api::local_login_router` serves
   `POST /auth/login`, `POST /auth/logout`, `GET /auth/userinfo` and
   `GET /auth/jwks` on the core's own `SessionStore` when the IdP is enabled
   (`--core-auth`), while the contract gives these routes to
   identity-services and makes it the `auth.browser_session` authority.
   Only one session store can exist: either the core stops serving those
   routes when identity-services is loaded, or the contract drops them and
   the core implements `auth.browser_session` itself. The formats are the
   same, so either works.

From the edge (A4.x / local policy):

1. The A4.5 cookie rules in the host (`set_cookie_insecure`, deletions
   forwarded whatever their flags). The B1.1 host drops the plain-http
   login cookie and the plain-http deletion.
2. `auth.callback.provider.public` in `set_cookie` (and
   `set_cookie_insecure`), or a social sign-in sets no cookie.
3. Route `auth.authorize.public` (`GET /auth/authorize`) with an *optional
   browser session*: `auth: none`, but the edge validates `ozma_session`
   when present and forwards the principal with `session` and
   `auth_method: browser_session`, and forwards nothing otherwise.
4. `authorization` forwarded on `auth.token.public` (A4.5 `credential`) for
   `client_secret_basic`, and a bearer source on `/auth/userinfo` for OIDC
   access tokens (today relying parties cannot call userinfo through the
   edge).
5. The request's scheme and host (or `controller.info` `public_origin`) for
   the IdP-off discovery document.
6. Optional hardening: the Origin check on `auth.login.public`.

## What R-identity-services.cut needs

* The core and edge items above, at least core 1-3 and 8 and edge 1-2 (and
  edge 3-4 before anyone relies on the code flow).
* Configuration migration: `OZMA_IDP` → `identity-services.idp.enabled`;
  `controller/idp_config.json` into the `idp-config` lease;
  `Config.vaultwarden_*` / `OZMA_VAULTWARDEN*` → `identity-services.vaultwarden`
  (with `OZMA_VAULTWARDEN_ADMIN_TOKEN` sealed into `admin_token_sealed`);
  `controller/vaultwarden_admin_token.txt` copied into the state directory
  (sealed and removed on first start; otherwise a new token is generated
  and the operator's saved one stops working); `--docker` plus
  `runtime: "docker"` only where local policy admits the `docker` lease.
* Local policy: `unauthenticated` write routes `auth.login.public`,
  `auth.token.public`; `browser_session` `auth.logout.read`,
  `auth.userinfo.read`; `set_cookie` and `set_cookie_insecure`
  `auth.login.public`, `auth.logout.read` (plus the callback);
  `set_cookie_names` `ozma_session`.
* Shadow reads only for the read routes (discovery, JWKS, login page, vault
  status and backup paths; `last_healthy` is volatile). Sessions live in one
  process, so login, logout, callback and `idp.validate_session` cannot be
  shadowed: the switch moves the session authority at once and signs every
  browser out, as a restart does today; rollback does the same.
* A running `ozma-vaultwarden` container is reused as is (with its old
  `-e ADMIN_TOKEN`); the `*_FILE` form applies when it is recreated. Check
  the deployed `vaultwarden/server` image honours `ADMIN_TOKEN_FILE` and
  `SSO_CLIENT_SECRET_FILE` (not tested against real Docker here).
* Memory and startup figures, and a run against a real Docker daemon.
