# Disposable media delivery listener

Evidence for `MEDIA-BYTES` and `MEDIA-CONTENT-COOKIE` (`CONTENT-COOKIE`).
Run from the integration checkout:

```sh
../ozma/.venv/bin/python -m pytest -q tests/unit/controller/test_media_delivery_listener.py tests/unit/controller/test_content_ticket_binding.py tests/unit/controller/test_media_receiver_api.py
```

## What runs

An in-process controller TestClient authenticates a synthetic named viewer with
a controller read JWT and calls the existing `POST .../content-ticket`. The
response contains the relative content path and 300-second lifetime, plus a
path-scoped `ozma_media_content` cookie. The test supplies the delivery origin
and copies the response cookie jar to HTTPX. Only delivery goes over TCP, to
Uvicorn on `127.0.0.1` with an OS-assigned port. Two synthetic local files and
a temporary SQLite index supply the offers, evidence and grants. There is no
provider, worker bus, redirect, service discovery or external player in this test.

`build_app` retains shared signing when all media key arguments are omitted.
Pass `media_ticket_keypair=IdentityKeyPair(...)` to sign browser, legacy Kodi
and managed receiver cookies with a separate Ed25519 key. Controller login,
bearer and WebSocket authentication continue to use the controller key.
For verification only, supply `media_ticket_public_key` instead of the pair;
ticket issuance then returns 503 for an otherwise authorized request.
Both modes accept `media_ticket_previous_public_key` for cookie verification
only. Public keys are raw 32-byte Ed25519 points. Invalid keys, duplicate
keys, reuse of the controller JWT key and a previous key alone fail at startup.

To rotate, rebuild with the new pair and the old media public key, and update
each verifier to trust the same two public keys. Remove the previous key by
rebuilding after outstanding tickets expire, or immediately for revocation.
Overlap has no automatic deadline. Switching from shared signing invalidates
existing controller-signed cookies; clients must obtain fresh tickets.

The fixture generates independent in-memory controller and media keys.
A second app receives only `media_ticket_public_key` and
opens the same test catalog independently. Its test middleware exposes only
GET/HEAD content paths and rejects Authorization headers, including controller
bearers. Production middleware verifies the cookie and the existing delivery
handler checks the viewer, current offer, exact grant, revision and file.
This is same-process evidence. The route filter, key provisioning and
verifier replacement are test fixtures; production still accepts authorized
controller bearers on its own content endpoint.

## HTTP observations

| Request | Observed result |
| --- | --- |
| GET | 200, exact file, quoted SHA-256 ETag, `Accept-Ranges: bytes`, `private, no-store` |
| HEAD with Range | 200, full length, same ETag, no body or Content-Range |
| Closed, open-ended or suffix range with matching If-Range | 206, exact slice, length and Content-Range |
| Out-of-bounds start, reversed or multiple ranges | 416, `Content-Range: bytes */<size>` |
| Stale If-Range with Range | 200, full file |
| GET or HEAD with stale or weak-only If-Match | 412, current ETag, `private, no-store`, no body or Content-Range |
| GET or HEAD with matching If-None-Match (strong, weak or `*`) | 304, current ETag, `private, no-store`, no body or Content-Range |

The handler checks credentials, grant and file integrity before evaluating
If-Match (strong comparison), then If-None-Match (weak comparison), then Range
and If-Range. Each precondition accepts `*` for the verified file or a list of
tags, including repeated field lines and commas inside quoted tags. A failed
If-Match takes precedence over a matching If-None-Match. Both early responses
release the verified file lock, even with an unsatisfiable range. Missing
credentials, revoked grants and changed bytes still yield their normal denials
without an ETag.

Missing credentials, a controller-signed cookie and an explicitly replayed
cookie for a different available offer get 401. A media ticket cannot issue
another ticket as a controller bearer. Signed mismatches give 403 for a
different viewer and 404 for scope, grant or source revision.

After a successful range, advancing only the JWT verifier clock past expiry
gives 401 on a new range even with the cookie present. Restoring the clock
allows HEAD again. Swapping the verifier app on the same listener invalidates
the old cookie (401); a newly issued ticket works. Revocation then gives 404
on range and HEAD. A replacement grant leaves the old ticket unusable (404)
until a fresh ticket binds the new grant. This exercises subsequent requests;
in-flight interruption, real-time long playback, automatic renewal, production
key distribution and coordinated live rotation remain untested. The controller
binding tests exercise two-key overlap and removal in process.

## Client boundaries still open

- The HTTP cookie is host-only, path-scoped, HttpOnly and SameSite=Strict.
  Cookies do not isolate ports. HTTPX sends it on the same IP and matching
  path across ports, and omits it for the sibling ticket path, another offer
  or `localhost` instead of `127.0.0.1`. The latter is a prepared request only.
  Other services on the same host could receive it at that path. A different
  delivery hostname cannot rely on this host-only cookie.
- Ports change browser origin. HTTPX jar transfer does not establish browser
  credential mode, CORS, SameSite enforcement, HTTPS/Secure behavior, redirect
  handling or media-element seeking. The issuer still returns a relative URL;
  a browser would normally resolve it on the controller origin.
- Kodi's existing playback path explicitly supplies a Cookie option. No Kodi
  request was made. Verify actual cookie forwarding and containment across
  redirects, range retries, expiry and renewal on the intended origins before
  relying on that path. This test establishes no client cutover readiness.
