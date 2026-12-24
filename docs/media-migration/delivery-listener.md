# Disposable media delivery listener

Evidence for `MEDIA-BYTES` and `MEDIA-CONTENT-COOKIE` (`CONTENT-COOKIE`).
Run from the integration checkout:

```sh
../ozma/.venv/bin/python -m pytest -q tests/unit/controller/test_media_delivery_listener.py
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

Production `build_app` uses one signing key for controller JWTs and media
tickets. The fixture substitutes a generated in-memory media key **only at
the ticket signing call**, retaining the production issuer's authentication,
authorization, claim construction, signer and cookie handling. A second app
receives only the media public key via a test stand-in for `jwt_keypair` and
opens the same test catalog independently. Its test middleware exposes only
GET/HEAD content paths and rejects Authorization headers, including controller
bearers. Production middleware verifies the cookie and the existing delivery
handler checks the viewer, current offer, exact grant, revision and file.
This is same-process evidence. The route filter, separate key wiring and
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
| Matching If-None-Match or stale If-Match | 200, full file; these preconditions do not produce 304 or 412 |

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
key distribution and rotation overlap remain untested.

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
