# Jellyfin direct-stream authorization and range delivery

Run in `ozma-media-parity` with the controller virtual environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --test jellyfin
CARGO_BUILD_JOBS=2 cargo clippy --locked --offline --test jellyfin -- -D warnings
```

`scripts/jellyfin_fixture.py` imports the [ControllerEdge fixture](../../ozma-controller/tests/fixtures/media_credential_edge.py)
and reuses its setup and 19 cases for both `/Videos/{item_id}/stream`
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

For authorized requests Rust opens `catalog.sqlite` read-only and uses the shared
`handoff_binding_active` reader in the same transaction as the offer lookup.
The compatibility mapping and offer must both identify `jellyfin:movie`.
The fixture normalizes `Tmdb` to `tmdb` and fills in video facts from its single offer
for the shared reader. Rust checks revision, freshness, readiness, grant scope,
permissions and validity. Tickets pin both IDs. Login requests can select a
replacement grant. The test synchronizes Python and Rust with a pipe after each
batch so both observe the same committed state in the same directory.

Rust reads only `source/sample.mp4` under the private launcher directory. The
request and the index cannot supply a filename. The reader checks the regular
file's device, inode, link count, size and both path and content SHA-256 against
the launch identity and current evidence. It buffers the verified 16 bytes.

The test compares all **60** statuses, response header maps and body bytes,
including JSON errors, against direct FastAPI requests. Each alias has:

| State | Cases per alias |
| --- | ---: |
| Original credential matrix, full, partial and unsatisfiable ranges | 19 |
| Grant revoked: pinned ticket 403 even with login, login alone 404 | 2 |
| Replacement: old ticket 403, login and new ticket succeed, suffix, open-ended, clamped, matching and mismatched If-Range, multiple ranges | 8 |
| Same-size content change with unchanged evidence: 404 | 1 |

Rust-only checks reject a symlink to identical bytes, reverse duplicate headers, expire the login at the
exact comparison second, restore it, revoke it while retaining its tickets, and
break the ticket schema. The test compares compatibility database bytes across the initial reads.

This Unix harness trusts the supplied synthetic user list, viewer, scope and
decoded request fields. It covers the fixture's token syntax and single offer.
It assumes a trusted private directory and sequential mutations. It does not
refresh user records, handle hostile filesystem races, test mid-stream revocation
or backpressure, or change production dispatch. See [credential edge](credential-edge.md)
for the separate ABI and transport checks.
