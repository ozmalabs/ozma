# Jellyfin direct-stream credential reads

Run in `ozma-media-parity` with the controller virtual environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --test jellyfin
CARGO_BUILD_JOBS=2 cargo clippy --locked --offline --test jellyfin -- -D warnings
```

`scripts/jellyfin_fixture.py` imports the [ControllerEdge fixture](../../ozma-controller/tests/fixtures/media_credential_edge.py)
and reuses its setup, 19 cases and direct GET helper for both `/Videos/{item_id}/stream`
and `/emby/Videos/{item_id}/stream`. FastAPI runs in process with the real
`JellyfinCompatibilityRuntime`, two synthetic users, random logins and tickets,
a private catalog and a 16-byte local file. The child receives a clean environment
and uses a mode-0700 temporary directory. Credentials travel through a captured
pipe and stay out of test diagnostics. No provider or running controller is needed.

For each request Rust opens `compat.sqlite` read-only and uses one transaction.
It hashes the decoded ticket, checks the item and both ticket and parent login
lifetimes and revocations, and returns the ticket's offer and grant IDs. A failed
ticket lookup allows header fallback. Only the first occurrence of each header
is inspected. If `X-Emby-Token` is nonblank, it takes precedence over MediaBrowser
Authorization even when invalid. A valid foreign identity
stops fallback and fails the catalog viewer check. The item mapping must belong
to that viewer and scope. SQLite errors propagate. Rust also requires the parent
and ticket user IDs to agree, an issuance invariant in the Python fixture.

The test pins all 38 Python statuses and compares authorization and credential
selection. Python 200, 206 and 416 all passed authorization; 416 is a later
range error. Rust-only checks reverse duplicate headers, expire the login at the
exact comparison second, restore it, revoke it while retaining its tickets, and
break the ticket schema. The test compares database bytes across the initial reads.

This Unix harness trusts the supplied synthetic user list, viewer, scope and
decoded request fields. It covers the fixture's token syntax. It does not refresh
user records, validate catalog offers or grants, serve bytes, recheck credentials
during delivery, or change production dispatch. See [credential edge](credential-edge.md)
for the separate ABI and transport checks.
