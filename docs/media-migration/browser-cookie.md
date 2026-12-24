# Chromium media cookie boundary

**A separate port on the controller host can receive the media ticket.** Keep
untrusted services off that hostname, even if they use different ports. Use a
dedicated HTTPS hostname for the controller, and constrain media destinations
and redirects. Treat the cookie as a credential at every matching handler.

## Reproduce in CI

From the checkout root, run:

```sh
/usr/bin/python3 -B scripts/qualify_media_cookie_boundary.py
```

Use the controller unit-test environment with the test tree present, Uvicorn,
Python Playwright and its matching headless Chromium binary and OS dependencies
already installed. The script downloads nothing. The passing Linux run used
Python 3.12.3, pytest 9.0.3, FastAPI 0.135.3, Starlette 1.0.0, httpx 0.28.1,
Uvicorn 0.42.0 and Playwright 1.58.0. Require exit status 0. Observed output:

```text
PASS Chromium 145.0.7632.6: range=206; direct+302: cookie=other-port,descendant; absent=other-host,other-offer,suffix; Authorization=issuance-only
```

The script reuses `_build_env` from `tests/unit/controller/test_content_ticket_binding.py`
for two synthetic offers, a temporary SQLite catalog and a fresh controller.
It passes a separate disposable `media_ticket_keypair=` and initializes only
the local catalog runtime. Two ephemeral HTTP listeners bind to `127.0.0.1`.
Chromium maps `localhost` to that address, disables proxies and background
networking, and blocks other name resolution. The page allowlist covers only
the three test origins. All redirect destinations are fixed by the harness.
Use a CI worker with external egress disabled for network isolation.

## What the receivers observed

A fresh page sends the login JWT only on the production ticket POST, with
redirects disabled. Chromium stores the controller's `HttpOnly`, `SameSite=Strict`
cookie at the returned percent-encoded path. A cookie-only `Range: bytes=0-3`
GET to the production endpoint returns 206 and the correct four bytes.

The page then uses `fetch` with `credentials: 'include'` and `mode: 'no-cors'`.
The observer checks the incoming cookie against the issued value in memory.
The harness also tests a synthetic 302 from the matching controller path with
a query string. Every first hop receives the cookie. Neither hop nor any direct
GET carries an `Authorization` header. No credential values are printed.

| Destination on second port | Direct GET | After 302 |
| --- | --- | --- |
| `127.0.0.1`, matching content path | Sent | Sent |
| `localhost`, matching content path | Absent | Absent |
| `127.0.0.1`, second offer | Absent | Absent |
| `127.0.0.1`, content path plus `-ticket` | Absent | Absent |
| `127.0.0.1`, content path plus `/child` | Sent | Sent |

Cookie matching ignores ports and includes slash-delimited descendants. CORS
response visibility does not prevent these requests. The hostname change also
changes the site, so that case cannot isolate the effect of `SameSite` alone.
This check covers Chromium HTTP loopback delivery; it makes no claim about
TLS, other browsers, media decoding, or production endpoints issuing redirects.
