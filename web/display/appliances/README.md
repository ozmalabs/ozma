# Shared room timer · P1/F5 and browser P3/F2 fixture

From the repository root, in a Python 3.13 virtual environment:

```sh
python -m pip install aiohttp blake3 'protobuf>=7.36.1'
python -m controller.appliance_timer --db /tmp/ozma-room-timer.sqlite3
```

Open **separate visible windows** at [touch](http://127.0.0.1:8765/?mode=touch)
and [remote](http://127.0.0.1:8765/?mode=remote). A [display](http://127.0.0.1:8765/?mode=display)
can watch without input. Start on touch, select Add with arrows and Enter on the
remote, hide its tab, cancel on touch, then return. Back and Home remain with
the browser. Input expires after five minutes; choose Enable input to renew.
Stop with Ctrl+C and restart with the same file to resume. Use one owner per
file. This default mode binds only to IPv4 loopback. Its roles are self-selected
fixtures. Never forward or reverse-proxy the loopback listener.

## Opt-in LAN trial (A2)

Use a dedicated hostname, a private test network and a firewall limited to the
intended devices. Arrange DNS and a TLS certificate chain trusted by both
browsers for that hostname. Keep the private key, owner database and grant
database outside the checkout, in an operator-only directory. Check the host
clock. Replace the example address, hostname and paths with the test setup.

```sh
umask 077
export TIMER_DIR="$HOME/.local/state/ozma-timer"
mkdir -p "$TIMER_DIR"
python -m controller.appliance_timer --db "$TIMER_DIR/owner.sqlite3" \
  --lan-bind 192.0.2.10 --port 8765 --origin https://timer.example.test:8765 \
  --cert "$TIMER_DIR/fullchain.pem" --key "$TIMER_DIR/key.pem" \
  --grants "$TIMER_DIR/access.sqlite3"
```

The five LAN options are required together. TLS terminates in aiohttp; there
is no plaintext fallback. Use the exact HTTPS origin, without a path, trailing
slash or default port, in `--origin`. Open its root on each device with **no
query parameters**. Stop if either browser reports a certificate warning.
Choose **Request pairing**. In a second terminal on the owner, approve one
device at a time, entering the code you see on that specific screen at the
prompt. No code or bearer token goes into a command, URL or configuration.

```sh
export TIMER_DIR="$HOME/.local/state/ozma-timer"
python -m controller.appliance_timer_access --grants "$TIMER_DIR/access.sqlite3" grant touch --seconds 900
python -m controller.appliance_timer_access --grants "$TIMER_DIR/access.sqlite3" grant remote --seconds 900
# For an optional third, read-only browser:
python -m controller.appliance_timer_access --grants "$TIMER_DIR/access.sqlite3" grant display --seconds 900
# Withdraw one role immediately, including its open socket:
python -m controller.appliance_timer_access --grants "$TIMER_DIR/access.sqlite3" revoke remote
```

Each request lasts 120 seconds. A pending code can be used once. One browser
profile holds one role; only one active assignment per role is allowed. Revoke
before replacement. Grants last 1–3600 seconds (default 300). **Enable input**
only renews the shorter input lease within an active operator grant. It never
extends the operator grant or enables input on `display`. The server checks
the grant before sending updates and processing commands; revocation normally
closes an idle connection on its next 250 ms tick. Revoke every assigned role
at trial end. Restarting the server preserves unexpired grants. Closing a
browser can discard its session cookie, requiring revocation and re-pairing.

The design follows the short-lived pairing pattern in `mobile_enrollment.py`.
It uses a Secure, HttpOnly, SameSite=Strict host cookie and stores its digest in
SQLite. The local CLI is the only grant authority. The pairing screen is public;
the timer and WSS stream require approval. Use a dedicated hostname because
cookies span ports. The grant identifies a browser session, not hardware. There
is no mTLS device enrollment, controller account integration, or protection
against a compromised browser. Keep this scoped to isolated trials. Pending
requests are capped at 32; a busy network can exhaust pairing capacity.

For physical acceptance, keep the Pi isolated, record both models, firmware,
browser versions and certificate trust, and repeat the touch/remote sequence,
sleep/wake, revocation and restart on the devices. Verify stock Back/Home,
visible focus, held keys and text scaling. Treat missing TLS, secure cookies,
ES modules, BigInt or WSS support as blockers; do not downgrade to HTTP.

## Browser diagnostics (A2/A7)

From the paired timer choose **Browser diagnostics** with touch or arrows and
Enter/OK. All approved roles can open `/diagnostics`, including `display`.
The self-selected HTTP fixture does not serve this page. Use **Return to room
timer** to reconnect; the owner keeps time while the page is open. Revocation
blocks subsequent loads. An already open report contains only local results.

Record the screen and viewport in CSS pixels, pointer classification and secure
context separately from physical resolution and remote behavior. WSS reports
API presence only; check the timer's live state separately. The page uses
`canPlayType` and file `MediaCapabilities.decodingInfo` queries with a two-second
limit per profile. Missing APIs, rejected queries and timeouts leave support
unknown. No clip is loaded and no report is saved or sent. CSS dynamic range,
10-bit decode and Dolby Vision codec reports cannot verify HDR output. A7 still
requires authorised playback, receiver observation and independent panel
indication for SDR, HDR10 and Dolby Vision Profile 5.

## Replay

```sh
python -m pip install playwright==1.58.0
python -m playwright install --with-deps firefox
python -m unittest discover -s tests -p test_appliance_timer.py -v
```

The tests require the `openssl` CLI for a temporary loopback certificate.
The HTTPS client trusts that certificate explicitly; only the isolated Firefox
test contexts bypass certificate validation for this generated certificate.
Tests cover denied access, wrong origins and roles, one-use pairing, expiry,
read-only grants, concurrent WSS clients and withdrawal during a running timer.
The CI job runs two isolated Firefox contexts against the same owner with a
fake clock. The expected SQLite trace (`SELECT revision,source,action,status
FROM journal ORDER BY revision`) is touch start, remote extend, touch cancel,
remote start, owner expire. The browser test intercepts one receipt to replay
the same binary request, drops a data frame and a version-only DefinitionPatch,
simulates page suspension, takes a context offline, and replaces the server
and database connection. The browser always requests a full definition on
recovery. No browser commands are persisted or retried. An offline owner
records any overdue expiry on its next state read. The journal records effects;
rejected requests and duplicates are reported via transient JSON receipts.

## Integration

`controller.appliance_timer.TimerOwner(path, clock=time.time)` is synchronous
and single-writer. `state()` returns `(revision, status, deadline_epoch_seconds)`.
For an independently admitted intent call `apply(source, request, action,
version, revision)` using a stable source/request pair, `start`, `extend` or
`cancel`, `owner.definition.version`, and the revision observed during intent
resolution. A stale revision must be resolved again. Results: `applied`,
`duplicate`, `conflict`, `invalid`, `busy`, `inactive`, `stale`. Each start or
extension adds 60 seconds. `create_app(owner, access=None, origin=None, lease_seconds=300,
allow_input=predicate)` checks the source predicate on each browser action.
The app owns the DB connection until shutdown. `refresh_definition()` is a
test hook to roll the version without changing the layout.

`/ws` selects the `browser-definition` DisplayMethod for `touch`, `remote`
or `display`. The adapter uses the shared renderer and Display frames;
touch sends ActionInvoke, remote sends InteractionEvent containing one invoke.
Action parameters carry `version` and `revision`. Registration, `renew` and
receipts are local fixture controls. No new SDK fields. This covers Firefox
only; physical remote keys, standby, hardware identity, speakers, voice, and
named Hisense or touch hardware remain separate acceptance work.
