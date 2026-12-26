# Authenticated progress, playback, HLS and Jellyfin dispatch

Run from `ozma-media-parity` on Linux with the controller Python environment
and FFmpeg with `libx264` on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib progress_write_test::dispatch
CARGO_BUILD_JOBS=2 cargo clippy --locked --offline --lib --tests -- -D warnings
```

The library tests copy `media.progress.write` from `capabilities/media/manifest.json`
into test-signed ML-DSA-65 manifests. The capability Host admits
and activates each probe and the tests check negotiated ABI 1.6. Axum requests
to `POST /api/v1/media/progress` use the controller split router, legacy error
profile and enabled CoreAuth with private user and JWT key stores. The handler
passes the forwarded body and authenticated Host context to the existing `post`
function. The fixture supplies the clock separately for each sequential request.

## In-process comparisons

`scripts/progress_write_fixture.py` runs the Python controller and exports a
pristine SQLite image plus 35 ordered cases. Rust writes the image once to a
private file (0600 inside a 0700 directory). After each response the test compares
the status and JSON body with Python, then reopens SQLite and compares all progress
rows, including timestamps, other editions and the other viewer's data.

Anonymous and read-only requests must stop before dispatch. The second user has
the member role so a valid write JWT reaches the handler and exercises its viewer
binding. Three additional requests reuse a valid insert body: a damaged JWT
signature returns 401, read-only access returns 403, and the other writer gets
403 after dispatch. Each leaves the initial rows unchanged.

An additional dispatch test injects a deferred constraint violation on insert.
The Host returns 500, the reopened rows are unchanged, and a fresh request
after removing the fault succeeds. Each dispatch consumes the request clock
once, so an automatic replay would fail the test.

## Python → signed Unix worker → Python (`3da1eab6b`, DAG W)

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib signed_cross_owner_handoff
```

This Linux rehearsal uses the disposable stores below and the owner lock and
crash cases from [cross-owner](cross-owner.md). Each case starts with a new
private root. `scripts/unix_owner_fixture.py` runs the Python controller routes
through FastAPI TestClient in two separate processes. Between them the Host
admits the test-signed `probe` manifest and activates the actual ABI 1.6 Unix
worker with four exclusive read-write grants. Rust requests go over loopback
TCP through CoreAuth and the A4 edge. The parent retains the original client
credentials in memory and passes them to the successor on stdin.

Each owner takes a nonblocking exclusive lock on the workspace directory
before opening the stores. During each Python turn, during Rust service and
at the crash barrier, separate Python and Rust contenders must both exit 75
before opening SQLite. The parent waits for the first Python process to exit
before starting Rust. It checks the barrier socket's peer PID, sends SIGKILL,
verifies the wait status, fences the generation, checks all four holder lists
are empty and rejects stale lease restoration before starting Python again.

| Store | Evidence across both transfers |
| --- | --- |
| Media index | Python writes 899/1000 ms. Rust sends one authenticated progress POST for the ready HLS session at 900 ms, the watched threshold. Python checks the full progress response, unrelated rows and the logical dump of other tables. |
| Playback registry | Python opens the owner slot and reports playing at sequence 1. Rust reads it and pauses at sequence 2 with the original JWT and lease. Python observes 725 ms, resumes and closes at sequences 3 and 4, then reopens with the next generation and a new session and token. |
| Jellyfin compatibility | The original Python login works at `/Users/Me` throughout. The runtime issues a stream ticket and binds its play session to the seeded package. Python checks the compatibility database's logical dump on return. |
| HLS packages | All three turns follow the original scoped master and its rewritten links. The master, variant and single MPEG-TS segment must have identical response digests throughout. Python also checks the files on disk. |

The successor checks device and inode identities, SQLite integrity and foreign
keys. Competing opens and duplicate sequences return 409. Rust rejects a wrong
generation and token. After replacement Python rejects the old session, old
generation and old token without changing the registry dump. Both leases end
inactive and unexpired, with the original invalidated. Python checks the final
positions, sequences and stored token digests.

Both progress requests lose the response with HTTP 504. The **before** barrier
runs after the update and its audit trigger inside the transaction. Python
must see the original 899 ms and no audit row. The **after** barrier runs after
commit, before handler return. Python must see the controller's expected
watched row at 1000 ms and exactly one audit row. The dispatch log must contain
one attempt in each case. Neither the Host nor the client retries the write.

**Boundaries.** The directory lock is advisory and fixture-specific. Python
does not participate in Host lease epochs. The regular and confined contenders
exercise the startup lock. The separate test below adds independent Hosts.
None of these tests establishes hostile writer exclusion. The regular
test requires no Landlock support and omits the descriptor audit and key
isolation described below. The registry uses a
fixed same-boot clock within its TTL. Progress references the HLS session;
playback commands independently check the owner lease. There is no atomic
transaction across stores. Rust mutates the registry and index; compatibility
and HLS coverage here is continuity of reads. Python uses separate native and
compatibility test apps, synthetic accounts and a private signing key. This
does not exercise packaged service deployment, listener transfer, browser
cookie continuity, reboot, power loss, supervisor restart or live cutover.

### Packaged Python → signed Unix worker → packaged Python (DAG W)

From `ozma-media-parity` on Linux:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib packaged_python_signed_unix_handoff
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib packaged_python_signed_unix_interrupted
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib packaged_python_inflight_progress_recovery
```

The first test exercises an orderly transfer. `scripts/packaged_owner_fixture.py`
uses the repository's `qualify_media_handoff.py` setup and private environment
helpers. The driver starts `scripts/ozma_media_service.py run` twice as direct
children. Each runs one Uvicorn application with lifespan enabled, shared SQLite
playback and Jellyfin compatibility. The packaged service and the signed ABI
1.6 `probe`'s Axum edge bind sequentially to the same ephemeral `127.0.0.1`
port chosen at setup. All service requests use HTTP.

**Same address, separate listeners.** One Python client process keeps the same
`httpx.Client`, base URL and credentials throughout each case. A request hook
checks the origin and records the ordered POST paths, including both logins,
playback commands and exactly two progress requests (seed and update). Redirects
and transport retries are disabled. Each request uses `Connection: close`.
The driver checks the announced Uvicorn address and Axum's bound address,
requires a competing bind to fail with `AddrInUse` during service, and requires
`ConnectionRefused` between owners. It reaps Python or cancels and awaits the
Axum listener task before checking for refusal. Every successor must bind the
original address; there is no fallback port.

An Axum counter before authentication must see one progress POST in the first
two tests and zero in the third, including any attempts arriving after worker
exit. The dispatch log counts worker attempts and SQLite triggers count commits.

**WAL lifetime.** Closing the playback authorization connection previously
removed the last SQLite WAL sidecars, causing a subsequent progress GET to
return 503. After a graceful first Python exit the driver prepares persistent WAL
sidecars and closes its connection. At Serve, after verifying the grants, the
packaged worker opens the pinned index through the existing read-only adapter,
checks WAL mode and keeps that connection idle in autocommit mode. It releases
the connection at Unregister or on process death before Python takes over.
Each progress request still validates the files and uses its own transaction.
The original client checks the full saved row before and after observing
playback and again after the pause at sequence 2 in every case. The guard
is specific to the packaged fixture. The separate missing-sidecar, substituted
index and Landlock tests retain their original behavior.

* Setup generates a disposable named owner and password. Before startup the
  fixture assigns the synthetic catalog's `fixture-user-1` ID to that account
  and points the private environment at the existing four-store fixture.
  CoreAuth reads the packaged user and key stores. The client obtains a bearer
  JWT and a Jellyfin token over HTTP once. It checks `/Users/Me` and fetches
  the same authenticated native HLS master, variant and segment from every
  owner. The Rust driver receives the original credentials and lease over a
  private pipe for additional HTTP checks, including the pause command.
* Python opens a lease and plays at 650 ms. Rust checks the complete observation,
  rejects a competing open and stale events, and pauses at 725 ms. Python
  sees sequence 2, rejects a duplicate close, resumes at 800 ms and closes at
  900 ms. The final offline check requires the original session, generation,
  token digest and sequence 4, inactive and unexpired.
* Python saves 899/1000 ms. The original client reads that row through Rust
  and sends one HLS progress update at 900 ms. Its acknowledged response
  matches the controller oracle.
  Python reads the exact watched row at 1000 ms. After shutdown, triggers on
  insert, update and delete must record only the initial insert and one update.
  The Rust dispatch log must contain one POST. The audit also checks file
  identities, SQLite integrity and foreign keys.
* The packaged service and worker lock the same private root. During each
  turn a second packaged `run` must report the owner lock conflict and both
  fixture contenders must exit 75. The driver checks the databases, existing
  sidecars, assets and dispatch log across these refusals. It requires Uvicorn
  shutdown completion and process reap before transfer. Rust unloads, reaps
  its worker, releases all four leases and publishes retirement; the old edge
  must return 503 before Python restarts.

**Interrupted transfers.** The second test repeats the authenticated handoff
on a fresh root for each of the two existing Unix transaction barriers. The
driver verifies the worker PID on the barrier socket and checks that a rival
packaged service and both fixture contenders are excluded while the worker is
paused. It sends SIGKILL, verifies the wait status and requires HTTP 504 for
the single progress POST. The directory lock is available after reap, while
the four grants still have live generation 1 evidence. The driver fences the
generation, checks empty holder lists and rejects stale restoration. Before
Python takes over, it verifies the retired snapshot against all four directory
identities, markers and epochs and requires 503 from the old edge.

| Worker interruption | Both subsequent Python HTTP reads | Final SQLite audit |
| --- | --- | --- |
| After the update and trigger, before commit | Original 899 ms row | Initial insert only |
| After commit, before reply | Controller's watched 1000 ms row | Initial insert and one update |

The first recovering Python process checks the original JWT, Jellyfin login,
paused sequence 2 lease, full progress row and all three native HLS assets.
After those HTTP reads, the driver kills and reaps that process, verifies lock
release and checks retirement evidence again. A fresh packaged service uses
the same credentials and lease, rejects stale commands, resumes and closes the
session and repeats the progress and media checks. The dispatch log must show
exactly one attempt after worker death, after Python death and at final audit.
In this second test the Python interruption occurs between requests.

**In-flight Python transaction (instrumented first owner).** The third test
runs `scripts/packaged_progress_barrier.py` for the first turn only. It calls
the packaged service's `main` with `run` and the disposable root. The real
Uvicorn listener, authentication, handler, index SQL and SQLite commit run in
that process. The wrapper supplies a test `sqlite3.Connection` subclass for
the fixture index only. It counts progress upserts outside SQLite and intercepts
the connection context manager's exit after the watched update. This depends
on the controller's current SQL and transaction structure. The returning
service and both earlier tests launch the unmodified packaged CLI directly.

The same client submits the HLS update to Python after saving 899 ms and
starting playback. The connection verifies the staged audit rows inside the
transaction. It stops either before calling SQLite's context manager exit or
after that call succeeds and the transaction ends. The private Unix socket
reports the phase and attempted timestamp. The driver verifies the service
PID and lock exclusions, kills the service and checks SIGKILL, client disconnect,
lock release and listener closure. A timeout or an HTTP response fails the case.

The signed worker takes over on the original port without a supervisor SQLite
open between owners. Before commit, Rust and the returning Python service must
read the original row; after commit they must read the watched row with the
exact timestamp captured at the upsert. Rust pauses the original lease and
retires before Python resumes it. Login and HLS checks run throughout. The
client trace and Python attempt file require one seed and one update attempt;
Rust receives no progress POST. The final audit must match the corresponding
insert-only or insert-and-update result above. This exercises recovery under
an external driver, without automatic supervisor restart.

**Packaging and limits.** Use a controller environment on `PATH` where
`python3 -IB` can import the controller dependencies including `httpx`,
FastAPI and Uvicorn. The test uses the source-tree service CLI, its Uvicorn
readiness and shutdown messages, FFmpeg with `libx264` and the existing seeded
synthetic catalog and media. It installs nothing and skips library scanning,
background `start`/PID management and desktop packaging. The worker uses a
same-boot monotonic sample from the first turn and the service defaults of
60 seconds and 4096 sessions. The run must finish the handoff within the lease
window. The service lock is advisory; Python does not verify Rust lease epochs.
The trusted driver orders every takeover. Rebinding leaves a refusal window
and does not reserve the port against another process. The test does not pass
listener file descriptors, preserve open connections, drain concurrent requests
or qualify zero-downtime cutover. Browser cookies, Jellyfin stream-ticket
issuance, reboot and power loss remain outside these tests.

### Persistent loopback proxy across orderly ownership transfers (DAG W)

From `ozma-media-parity` with the same controller environment:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib packaged_python_persistent_listener
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib packaged_python_persistent_mutation_drain
```

This separate test leaves the direct rebind cases above in place. The test
supervisor binds one ephemeral IPv4 loopback listener before the first Python
service starts and keeps it through the final Python shutdown. A fixed second
loopback address hosts the unmodified packaged service, the signed worker's
Axum edge and the returning packaged service in sequence. The listener's
accept loop owns the admission flag. The driver opens it only after backend
readiness and ownership checks. A competing bind to the front address must
fail throughout the client turns, including the gaps. After final proxy
shutdown that address must refuse connections.

In the first test, at each transfer the driver opens an authenticated `/Users/Me` request and
holds its final header terminator until the proxy confirms a connection to
the current owner and closes admission. The original client then sends a
playback GET and a valid HLS progress POST at 411 ms. Both must receive a
local HTTP 503 with the eight-byte body `draining`, `Cache-Control: no-store`,
connection close and no retry instruction. Each request has a two-second
client timeout and the pair has a three-second driver deadline. The proxy
opens no backend socket on this path. It discards unread bytes after replying
and retains no request for a successor.

The driver verifies that the drain is still pending, completes the held GET
and requires 200 for the original viewer. All admitted forwarding tasks must
finish before shutdown or retirement begins. The client repeats the rejected
pair after backend closure, before the next bind. Across both transfers this
gives eight refusals, including four mutations. Each admitted connection gets
one upstream connection attempt. Per-owner counts must match the client trace
plus the two held GETs. The Rust edge and dispatch log must each see one
progress POST. The final SQLite audit permits only the 899 ms seed and the
watched update at 1000 ms. The original client uses one front URL, JWT,
Jellyfin login and lease to play, pause, resume and close. It checks the
progress row and native HLS bytes through all owners.

**Draining admitted writes.** The second test uses the same persistent proxy
and original client. The first packaged service uses the test-only SQLite
connection subclass described above. The signed worker uses its existing
transaction checkpoints with explicit release signals. The returning Python
service runs the unmodified packaged CLI. Neither writer is killed in this case.

After each admitted progress POST stages its upsert and audit trigger, the
driver verifies the barrier socket's peer PID and closes admission. A separate
read-only SQLite connection checks the committed row and complete ordered
audit history, then closes before the driver allows commit. The writer stops
again after commit and before returning the HTTP response. The driver repeats
the independent read. At **both** stops the proxy must refuse an explicit
attempt to reopen admission, the drain must remain pending, and a competing
packaged service and fixture contenders must fail the ownership lock checks.
Python retains the root before any Rust grant; Rust retains all four live
generation 1 markers and leases during its turn.

| Admitted request | Visible before commit | Visible before reply |
| --- | --- | --- |
| Python HLS progress at 875 ms | Initial insert at 899 ms | One update to 875 ms |
| Rust HLS progress at 900 ms | Python's 875 ms row | Second update to watched at 1000 ms |

At each stop a concurrent authenticated progress POST at 412 ms must return
the exact local 503 within two seconds. After each owner exits the original
client repeats the playback GET and 411 ms POST during the backend gap.
The proxy counts eight refusals, six of them mutations. Forwarding totals
must match the original client's admitted requests per owner. The driver
releases the reply barrier, waits for the client response and forwarding
completion, then verifies the old owner still holds the lock before starting
retirement. Rust reads Python's acknowledged row and the returning Python
service reads the full watched row after resuming and closing the same lease.
The Python attempt log requires one seed and one update, the Rust edge and
dispatch log require one update, and the final audit requires exactly one
insert and two updates. No rejected position may appear in that history.

**Limits.** This is a test-only TCP proxy for trusted, single-request HTTP/1.1
connections with `Connection: close`. Admission is decided at accept time.
The second test checks a single admitted write per drain and successful
delivery of its reply. It does not transfer a listener descriptor, migrate existing sockets,
handle pipelining or qualify overload, kernel backlog races, proxy failure,
TLS or a production cutover. The backend port still has a rebind window.
The direct crash tests above remain separate.

### HTTP/1.1 keep-alive through both ownership transfers (DAG W)

From `ozma-media-parity` with the controller environment described above:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib packaged_python_http_keep_alive
```

This test repeats the admitted-write drain with a separate HTTP frontend.
`scripts/packaged_http_front.py` uses Uvicorn's h11 server, Starlette request
and response handling, and HTTPX for the fixed loopback upstream. The driver
controls admission over inherited pipes. The frontend stays alive from the
initial login through the returning Python service's shutdown. The direct
rebind and connection-level TCP tests remain separate.

The client retains one HTTPX network stream and checks object identity, the
local socket address and HTTP/1.1 on **every response**, including refusals.
The frontend independently checks a single peer address and port for that
client. A reconnect fails the test. The same connection carries both logins,
the original JWT and Jellyfin token, playback commands on the original lease,
progress reads and writes, and native HLS master, variant and segment reads.

The frontend decides admission per request before reading the body. An
admitted request remains active through the ASGI response send. The same
test-only Python and Rust transaction barriers described above hold the
875 ms and 900 ms POSTs before commit and before reply. The driver requires
one active request, failed reopening and continued ownership at both stops.
Four concurrent 412 ms POST probes use separate connections while the main
client waits for its replies. The driver requires the original client's
successful reply and zero active requests before retiring each owner.

In each gap the main connection receives local 503s for a playback GET and
a 411 ms progress POST, then succeeds against the next owner. The closed gate
consumes and discards the small request body within one second to preserve
HTTP framing. No request is saved for later forwarding. The two-second client
deadlines, eight refusals, per-owner request counts and exact forwarded
positions (899, 875, 900) are checked alongside the worker dispatch log and
the final SQLite audit. The returning Python service reads the watched row at
1000 ms and completes playback.

**Limits.** This trusted fixture uses Python 3.11+ (`asyncio.timeout`), the
HTTPX `network_stream` response extension and a 120-second keep-alive window.
It handles sequential HTTP/1.1 requests with bodies up to 8 KiB, buffers the
small synthetic responses and forwards selected headers only. It opens a
fresh backend connection per admitted request with retries and redirects
disabled. Backend sockets and listener descriptors are not transferred. The
test does not cover pipelining, HTTP/2, TLS, arbitrary proxy traffic, large
streams, overload, frontend death or interrupted reply delivery.

### Frontend death during a signed worker write (DAG W)

From `ozma-media-parity` with the same HTTP fixture environment:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib packaged_python_http_frontend_failure
```

The original HTTPX client logs in once, opens playback and saves the 899 ms
seed and 875 ms update through the instrumented packaged Python service. The
signed worker takes over, observes the same lease and pauses it at sequence 2.
While the client's 900 ms HLS update is outstanding, the driver verifies the
worker PID on the transaction barrier and the frontend's single active request.
It kills and reaps **only the frontend**, checks listener closure and requires
a transport disconnect. An HTTP response or a client timeout fails the test.

| Frontend SIGKILL point | Worker disposition | Recovered position | Final committed audit positions |
| --- | --- | --- | --- |
| Inside the transaction | Test guard refuses commit | 875 ms | 899, 875 |
| Inside the transaction | Driver releases commit after frontend death | Watched at 1000 ms | 899, 875, 1000 |
| After commit, before reply | Already committed | Watched at 1000 ms | 899, 875, 1000 |

The first two cases give the client the same failure with different durable
outcomes. The test explicitly chooses rollback or commit using the fixture
guard. A disconnect alone does not determine which occurred.

The replacement Uvicorn frontend binds the original port with admission
blocked. An ordinary open command fails. The same client reconnects and gets
local 503s for a read and a distinct valid write while the worker is still
paused. A separate SQLite reader checks the committed audit and position at
the barrier. After release the driver checks worker liveness, live ownership
evidence, the authenticated progress GET through the backend edge, SQLite
visibility and the single dispatch. Admission still refuses an ordinary open
until the driver confirms the backend over the private control pipe.

The reconnected client verifies the exact row, original paused lease, Jellyfin
login and HLS bytes through Rust, then resumes and closes playback through the
returning packaged Python service. It checks the full row again. The original
frontend's pre-kill trace must contain exactly the three intended progress
POSTs. The replacement must forward zero progress POSTs. The test reconciles
client and frontend request counts across the reconnect, the Rust edge and
dispatch counts and the final SQLite audit.

**Limits.** A trusted driver survives, checks the expected backend and starts
the replacement. The original TCP connection is lost and the address briefly
refuses connections. Only the synthetic Rust write is interrupted. This does
not exercise automatic frontend supervision, simultaneous loss of both owners,
partial HTTP responses, arbitrary clients or durable request deduplication.

### Combined HTTP frontend and signed worker loss (DAG W)

From `ozma-media-parity` with the same HTTP fixture environment:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib packaged_python_http_combined_failure
```

Three fresh roots repeat the client login, original playback lease, 875 ms
Python save and signed worker pause above. With the worker stopped at the
PID-checked transaction barrier, the driver kills and reaps the frontend,
verifies the client disconnect and listener closure, then kills and reaps
the worker **without releasing the barrier**. The surviving Host must still
have live generation 1 evidence. The client reconnects at the original URL
on a new TCP stream. The replacement frontend refuses an open command and
returns local 503s for a read and a valid progress POST. A fresh Host must
also refuse the unretired predecessor despite the released directory lock.

The driver takes the owner lock and fences generation 1. The retired edge
must refuse reads and close before any new backend binds. Successful takeover
requires empty holder lists, rejected stale restoration and a retired snapshot
matching all four directories, markers and epochs. The driver checks the
evidence again before launching the unmodified packaged service. Admission
remains closed until an independent HTTP GET with the original JWT reads the
exact expected row directly from that Python process.

| Worker SIGKILL point | Retirement evidence | Result |
| --- | --- | --- |
| After upsert and trigger, before commit | Verified | Python reads the original 875 ms row; audit positions 899, 875. |
| After commit, before reply | Verified | Python reads the watched 1000 ms row; audit positions 899, 875, 1000. |
| After commit, before reply | Snapshot withheld before fencing | All four reservations remain held. A second Host fails admission, the frontend stays sealed and no Python successor launches. The offline audit checks the committed update and paused sequence 2 lease. |

In the verified cases the original client checks the recovered row through
the replacement frontend, reuses the Jellyfin login and HLS assets, and
resumes and closes the same lease. All cases require a single Rust edge POST
and worker dispatch, zero progress POSTs forwarded by the replacement, and
no committed 411 ms refusal probes. The negative case discards the root
without reconstructing retirement evidence.

**Limits.** These are ordered process kills at a fixed barrier. The test
driver, capability Host, client and local filesystem survive. The frontend
address briefly refuses connections. This does not qualify simultaneous
machine loss, Host recovery, automatic failover, coordinated evidence rollback
or general client retry safety.

### Automatic backend supervision behind the HTTP frontend (DAG W)

From `ozma-media-parity` on Linux with the controller environment above and
`pidfd_open` and `pidfd_send_signal` available:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib packaged_python_http_automatic_supervisor
```

The test runs two fresh roots. A Rust supervisor holds the private control
directory lock and monitors its direct children with `wait`. The fault driver
uses pidfds to kill only the designated packaged Python processes. It does
not request restarts. On observed exit the supervisor first closes frontend
admission and waits for active requests to finish. An observation barrier
then lets the driver check a local 503 and, in the negative case, withhold
the lease record. The supervisor alone decides whether another launch is
allowed. It permits two replacements, with a 25-second launch deadline each.

* The initial unmodified Python service exits between requests after login,
  the 899 ms seed and playback sequence 1. After reap, the supervisor verifies
  root lock release, checks backend closure and prepares the WAL sidecars
  under the lock. It starts the signed Unix worker, verifies all four live
  grants and checks competing owners are excluded before reopening admission.
* The original HTTP/1.1 client reads the seed, pauses the same lease at 725 ms
  and submits one 900 ms HLS update. The worker's existing lost-reply fault
  exits with code 73 after commit. The client must receive 504. The supervisor
  verifies exit, fences the generation, closes the old edge and requires empty
  holder lists plus a retired snapshot matching all four directories, epochs
  and markers. It checks stale restoration is refused before returning to
  packaged Python.
* With intact evidence, the second replacement accepts the original credentials,
  Jellyfin login and HLS reads. It sees the pause, rejects conflicting commands,
  resumes and closes the original lease, and reads the exact watched row at
  1000 ms. Another Python death exhausts the budget. No fourth backend starts.
* With the live snapshot withheld before fencing, retirement cannot be proven.
  The supervisor refuses the second replacement despite the remaining budget.
  An independent signed Host also fails admission. The original lease remains
  paused at sequence 2. The fixture discards the root without repairing evidence.

Both terminal states seal the frontend against reopening. The same client
connection receives two more pairs of local 503s for reads and writes while
the backend port refuses connections. The driver verifies unchanged store
files across these probes. Frontend counts, the Rust edge, dispatch log and
final SQLite audit require only the initial seed and one committed update.

**Limits.** This is a trusted, in-memory test supervisor with a predetermined
Python → Rust → Python sequence and explicit observation barriers. Admission
closure follows exit observation over a control pipe; the test makes no
atomic guarantee between physical process death and that acknowledgement.
It covers backend exit, not supervisor or frontend death, hung processes,
arbitrary network errors, crash-loop backoff, durable budgets or automatic
repair. The backend address is rebound and Python relies on the external
supervisor for Rust retirement verification.

### Durable restart accounting across supervisor replacement (DAG W)

From `ozma-media-parity` on Linux with the same HTTP fixture environment:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib packaged_python_durable_restart_budget
```

The driver keeps the HTTP frontend and original client alive. Each backend
turn runs under a **new supervisor process** with a fresh address space. The
driver provisions the budget once on a new private root. Each supervisor
opens the existing state under a nonblocking exclusive lock on `private/`.
It derives the next turn from disk. The limit is one initial Python launch
and two replacements (signed Rust worker, then packaged Python).

`private/budget` records the format, directory device and inode, configured
limit and record number. The complete set of numbered `budget.N` files must
match that head. Odd records charge a launch; even records acknowledge
retirement. The supervisor takes the owner lock, exclusively creates the next
record, syncs the file and directory, writes and syncs a new temporary head,
renames it, syncs the directory and rereads the history before launch. It
releases the owner lock for backend startup and keeps the supervisor lock
through service, reap, retirement verification and publication of the even
record. A released lock alone never authorizes the next launch.

Each case uses a new root and reaches the final reservation after the Rust
worker exits after commit and the client receives 504. The frontend closes
admission and drains before retirement. Rivals must report lock contention
both during service and after child death before retirement.

* **Concurrent final claims:** two PID-checked processes reach the claim
  boundary. One reserves the last slot and holds it while the loser exits
  busy. Python reads the watched row and resumes and closes the original
  lease. Fresh supervisors must report exhaustion. Removing the head or
  substituting an older valid head or withholding a numbered record must
  instead report invalid state. Refusals preserve the remaining budget files.
  Restoring the original evidence leaves the budget exhausted.
* **Interrupted publication:** SIGKILL after syncing record 5 leaves head 4.
  Reopening rejects the inconsistent history.
* **Interrupted launch:** SIGKILL after publishing head 5 and before launch
  leaves a charged reservation with no retirement. Reopening refuses to
  refund, reuse or advance it. Both interrupted cases leave playback paused.

The driver checks repeated refusals, local 503s on the original HTTP stream,
unchanged database and media files during refusal, and the original JWT,
Jellyfin login and HLS reads during service. The frontend must forward only
the 899 ms seed and 900 ms update. One worker dispatch and the final SQLite
audit require one insert and one watched update. No request is replayed.

**Boundaries.** This is a local test protocol with trusted participants,
advisory directory locks, a surviving driver and explicit barriers. The
driver orders admission and replacement; the supervisors own accounting and
backend lifecycle. The test kills supervisors before launch, without a live
orphan. It covers process loss on the same filesystem, not power failure,
coordinated rollback of all records, hostile writers, distributed locking,
budget replenishment or automatic repair of ambiguous reservations.

### Supervisor loss with a live packaged Python backend (DAG W)

From `ozma-media-parity` on Linux with the HTTP fixture environment, procfs,
child subreaper support, `pidfd_open` (including Python `os.pidfd_open`) and
`pidfd_send_signal`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib packaged_python_orphan_recovery
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib packaged_python_orphan_inflight_recovery
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib packaged_python_orphan_drain_deadline
```

In the first test an isolated driver becomes a child subreaper. A separate supervisor
charges the initial launch in the durable budget above and starts the
unmodified packaged Python service. The driver checks the supervisor socket's
peer PID, pins the backend with a pidfd and checks its parent. The HTTP frontend
watches a separate pidfd for the supervisor. After the original client logs
in, saves 899 ms and plays at sequence 1, the driver kills and reaps only the
supervisor. The frontend closes admission on its own exit notification. The
driver waits for that acknowledgement and checks that an open command fails.

The driver verifies adoption of the same Python process. The supervisor lock
is free, but the root lock is still held. Both fixture contenders and a second
packaged service must fail the root lock. A fresh supervisor must reject the
outstanding reservation independently. The original client receives local
503s for a GET and a valid progress POST, with unchanged stores. A separate
authenticated read directly against Python confirms that the orphan still
serves the saved row and original active session. The frontend has forwarded
only the initial progress write.

**Manual recovery.** The surviving driver sends SIGTERM through the pinned
backend pidfd, waits for exit readiness and reaps that exact adopted child.
It requires the expected wait status, Uvicorn shutdown acknowledgement,
listener closure and release of the root lock. Even then a new supervisor
must reject record 1. Only after checking the history and absence of any
Rust grant or dispatch under both locks does the driver explicitly publish
retirement record 2. The launch remains charged. Admission stays closed until
the signed worker has reserved the next slot, activated and passed ownership
checks, and the driver confirms recovery over the frontend control pipe.

The original HTTP connection, JWT, Jellyfin login, lease and HLS bytes carry
through the signed worker and returning Python service. The worker pauses at
725 ms and exits after committing the watched update. The original client
gets 504 and later reads the exact 1000 ms row, resumes and closes playback.
The budget ends exhausted. The forwarding trace, worker counter and audit
require one seed and one update with no replay of the refused writes.

**Supervisor loss during an admitted POST.** The second test uses three
fresh roots and the test-only `packaged_progress_barrier.py` connection
subclass for the first packaged Python process. It reuses the actual HTTP
handler and SQLite transaction. After the client saves 899 ms and starts
playback, it submits an HLS progress update at 875 ms. The driver checks the
barrier socket's peer PID against the pinned backend before killing only the
supervisor. The frontend's pidfd notification must close admission with one
request still active. A separate authenticated 412 ms POST receives a local
503 within two seconds and leaves forwarding counts unchanged.

| Supervisor death | Independent SQLite observation | Outcome |
| --- | --- | --- |
| After upsert, before commit | Only the 899 ms insert is visible until the orphan is released to commit. | The original client receives the 875 ms reply. |
| After commit, before reply | The 875 ms update is already visible. | The same client receives the reply after release. |
| After commit, shutdown acknowledgement later withheld | The 875 ms update is visible and acknowledged. | Retirement remains unproven after reap. No successor starts. |

At the pre-reply barrier the frontend must still report one active request,
the ledger must remain at record 1 and reopening must fail. The driver waits
for the successful reply, zero active requests, local refusals and direct
authenticated readback of both progress and playback before sending SIGTERM.
After reap the test checks another refused write and a failed supervisor
claim. If the shutdown record is missing, the driver seals admission and
leaves record 1 outstanding. Repeated claims fail, no Rust grant or dispatch
appears and the offline audit requires the original session at sequence 1.

With complete evidence the driver follows the manual retirement procedure
above. Rust reads the exact 875 ms acknowledgement, including its timestamp.
The original client retains its HTTP connection, JWT, Jellyfin login, native
HLS bytes and lease through pause, the lost Rust progress reply, Python
readback, resume and close. Python's attempt log must contain 899 and 875
once each. The frontend may additionally forward exactly one 900 ms Rust
update on successful recovery. SQLite must contain only the corresponding
899, 875 and, on recovery, 1000 ms audit entries.

**Bounded drain when Python stalls.** The third test holds the same 875 ms
POST at either transaction barrier without releasing it. Only these cases
arm a one-second deadline on the frontend's pending upstream request when
the supervisor pidfd signals exit. A separate POST gets a local 503 during
the drain. On expiry the frontend cancels its upstream wait and returns
`504 outcome unknown` with `Cache-Control: no-store` and no `Retry-After`.
The driver allows three seconds from supervisor kill to observe this reply.
The original connection stays usable for local refusals. Neither side retries.

Python still holds the root lock. The frontend rejects confirmation and
reopening even with zero active requests. A rival supervisor must refuse
record 1 both before and after the driver intervenes. The trusted launch
witness keeps the barrier connected, sends SIGKILL through the adopted
owner's pidfd, checks the exact child's wait status and verifies listener
closure. Under the budget and owner locks it checks the outstanding launch,
absence of a Rust grant or dispatch, and Python's attempt log (`899`, `875`).
It reads the viewer, work and edition's row and ordered audit independently.

| Stall | Evidence required for manual retirement |
| --- | --- |
| Before commit | Rollback to 899 ms with the seed timestamp and only the original insert. |
| After commit, before reply | 875 ms with the timestamp witnessed on the PID-checked barrier socket, one insert and one update. |
| After commit, attempt log withheld | Admission stays sealed and record 1 stays outstanding. No successor runs. Restoring the log for the final audit does not retry retirement. |

Both accepted rows must be unwatched with a 1000 ms duration. Only a verified
outcome permits the driver to publish record 2 and explicitly clear the
deadline interlock. Normal successor ownership checks still precede reopening.
The original client reads the reconciled row through Rust before the distinct
900 ms write, then verifies the watched 1000 ms row through returning Python.
Forwarding counts, Python attempts, Rust dispatches and the SQLite audit
check for replay, including a repeated attempt that would leave the same row.

**Limits.** This procedure requires the original trusted witness, process
handles, frontend and local storage to survive. The tests check refusals
after pidfd notification, not atomic
closure at the instant of death. The orphan remains directly reachable on
private loopback until shutdown; the admission gate protects frontend traffic
only. No recovery is inferred from a PID file, an available lock or a timeout.
The deadline bounds the frontend wait only. Forced termination and reconciliation
are manual test steps for a killable process at a known barrier. Loss of the
witness, an unkillable process, machine restart and automatic retirement of
an unknown process remain outside these tests.

### Independently admitted Hosts (`c8737cdbc`, DAG W)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib independent_signed_hosts_handoff
```

This enabled Linux test repeats both progress crash cases above. Each
challenge creates a fresh Host with its own verifier, Unix listener, launch
handle, lease provider and empty lease table. It admits the test-signed
`probe` manifest and launches a separate worker process against the same
four private stores and snapshot. The challenger defers the directory lock
until Register, before any storage health check. This lets the worker connect
and the Host attempt `StorageStart::Retired` even while the owner holds the
lock. The test requires the durable provider's specific ownership conflict.
A startup lock refusal, handshake failure or timeout fails the test.

| When the challenger connects | Required result |
| --- | --- |
| Generation 1 serving, then paused inside the transaction or after commit | Generation 1 retains all four exclusive leases at epoch 1. |
| After verified SIGKILL and wait, before fencing | The directory lock is demonstrably free. The unretired snapshot still blocks a new writer. |
| After fencing with the retired snapshot temporarily withheld | Activation fails without recreating the missing record. |
| Generation 2 serving | A later Host cannot displace generation 2. Repeating the old fence and unloading the old Host preserve the new ownership. |
| Generation 2 retired, one epoch file restored to 1 | Each of the four stores independently blocks generation 3. The driver restores the original epoch after each case. |

Each refused Host loses its launch handle, has no serving generation and
holds no leases. Its child exits cleanly. The driver compares file identities,
change times and SHA-256 digests of the evidence, databases, existing WAL and
SHM files, HLS assets and dispatch log across each attempt.

After reaping, fencing and restoring intact retirement evidence, a fresh
Host activates generation 2 at epoch 2 on every store. Fencing can leave an
old manifest visible until unload; the old TCP edge must return 503. The
successor uses the original JWT and lease to observe the pause at 725 ms,
reject a duplicate close with 409 and resume at sequence 3. It verifies the
original Jellyfin login, ticket and HLS response digests and reads the exact
expected progress over TCP. Python reopens the same stores after generation 2
retires, observes playback at 800 ms and completes the stale-command and
replacement checks. There is still exactly one progress dispatch and zero or
one committed audit rows according to the crash point.

**Limits.** The independent Hosts run in one trusted test supervisor. Challenges
are staged against a known owner or known evidence state. The supervisor
orders reaping before fencing. This does not establish that a retirement
record proves process death, that two simultaneous successors can safely race
for a vacant store, or that a coordinated rollback of all evidence is detected.
Failed attempts use fresh Hosts and launch handles; generation numbers here
describe the synthetic predecessor and successor. Landlock remains a separate
qualification below.

### Simultaneous successor Hosts (`3b027b70c`, DAG W)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib simultaneous_supervised_successors
```

**Serialization requirement.** `DurableStorageLeases` requires its caller to
hold an external workload-state lock (`ozma-capability/src/leases/recovery.rs`).
The provider mutex and `LeaseTable` protect one process. Two processes can
both read the same retired predecessor before either publishes its grant.
Each can then calculate epoch 2 and start writing the same four pairs of
epoch and marker files. `write_atomic` in `ozma-capability/src/leases.rs`
uses a shared `<name>.tmp` path per file. Individual renames provide no
transaction across the four directories and `storage-leases.json`. The
worker's Register-time directory lock comes too late to serialize these
writes. A conflict during publication can leave evidence requiring manual
reconciliation. This rehearsal implements the external lock in the fixture
only. It makes no claim that a production manager supplies that lock.

The enabled test repeats both SIGKILL cases, waits for generation 1 to die,
fences it and checks its retired snapshot. Two new **Host processes** each
admit the signed `probe` manifest, launch their own worker process and reach
the lease provider after ABI 1.6 negotiation. The parent checks distinct
peer PIDs and releases both at the grant boundary over private Unix sockets.
Both see the same private index, registry, compatibility and HLS stores.

Each supervisor tries a nonblocking exclusive lock on `private/` before
calling the durable provider. The winner keeps it through service, unload
and worker reap. The loser must report the specific lock conflict, have an
empty lease table and no active generation, revoke its launch handle and
reap its worker. Its cleanup cannot retire another Host's grant. The parent
requests an additional stale fence from the loser while the winner serves,
reaps the loser and checks that all evidence files retain their identities,
change times and digests. The test rejects zero or two winners.

Generation 2 or 3 must hold all four resources at epoch 2. The checks cover
the snapshot, store device and inode identities, holder and resource names,
marker and epoch contents, and absence of leftover publication temporary files.
The winner resumes the original lease at sequence 3, rejects the stale close,
serves the original Jellyfin credentials and HLS URLs, and reads the expected
progress over TCP. After its orderly retirement and reap, the parent acquires
the supervisor lock and starts generation 4 at epoch 3. It checks resumed
playback and the same assets, retires generation 4 and verifies the final
snapshot. Python reopens the original files, completes the lease replacement
checks and confirms that the single progress dispatch produced exactly zero
or one audit rows according to the original crash point.

**Optional diagnostic, outside the provider's locking precondition:**

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib unsupervised_grant_diagnostic -- --ignored --nocapture
```

This races the unwrapped durable grants on up to twelve separate disposable
roots after orderly retirement. It records both results and checks the
evidence before discarding each root. Neither worker receives Register or
opens the stores for service. An inconsistent outcome fails this diagnostic;
successful trials cannot prove cross-process serialization. The regular
qualification uses the supervisor lock and never continues from diagnostic
state. Distributed filesystems, hostile writers and rollback of all evidence
together remain outside these tests.

### Supervisor death during publication

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib supervisor_death_during_grant
```

An isolated Linux test process acts as a child subreaper. It starts a separate
Host and worker on a private root with a retired generation 1. The worker stops
after negotiation, before Register. For the two interrupted writes, a file-size
limit in the Host pauses publication during a temporary file write. The driver
checks the supervisor lock and evidence, kills and waits for the Host, acquires
the released lock, then verifies adoption and reaps the stopped worker via a
pidfd. An independent generation 3 must still be denied access. The test checks
that the denial preserves the database files, HLS assets and dispatch log.

* **Partial registry marker:** the index has advanced, but the registry epoch
  and marker disagree. The remaining two stores retain generation 1.
* **Partial snapshot:** all four store markers have advanced, but the published
  snapshot still records the retired predecessor. Both partial cases preserve
  the incomplete temporary file, reject restoration and require manual review.
  The fixture discards those roots without attempting repair.
* **Complete publication before Register:** the driver witnessed the return of
  all four grants. After confirming both processes exited and validating the
  complete generation 2 evidence, it explicitly retires that generation. The
  successor acquires epoch 3, resumes the original playback and retires before
  Python reopens the stores.

The last case depends on a surviving trusted observer. It does not establish
safe automatic retirement after losing that observer, or prove recovery from
power loss. This test requires Linux procfs, pidfds and child subreaper support.

### Opt-in Landlock handoff (`ea28a782c`, DAG W)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib confined_signed_cross_owner_handoff -- --ignored
```

**CI requirements.** Run this separately on a Linux runner with Landlock
enabled and reporting ABI 3 or newer (upstream Linux 6.2+), procfs including
`/proc/self/{exe,fd}` and the boot ID, and the standard system library paths
under `/lib`, `/lib64`, `/usr/lib` or `/usr/lib64`. The runner must permit
`close_range(CLOSE_RANGE_CLOEXEC)`, `PR_SET_NO_NEW_PRIVS`, all three Landlock
syscalls, self-exec, Unix sockets, loopback TCP and SIGKILL of child processes.
Check the container seccomp profile as well as the host kernel. Use a local
filesystem supporting directory locks, SQLite WAL and shared memory. The
usual offline Cargo cache, controller Python dependencies, FFmpeg and FFprobe
are required. Expect **one passed test** covering both crash points. A missing
ABI, blocked syscall or missing denial fails the opt-in run. The default run
ignores this test. No CI job or deployment configuration is changed here.

The Host launches the same signed `probe` worker. In the fork child, before
exec and before any worker threads start, the launcher marks descriptors 3
and above close-on-exec, checks the deliberately inheritable foreign database
descriptor, sets `no_new_privs` and applies Landlock. This preserves the exec
error pipe until exec. The worker checks `/proc/self/fd` before constructing
Tokio or opening stores: only three `/dev/null` streams and the transient
directory descriptor are accepted. A separate negative launch omits the
sweep and must exit 76 on the extra writable descriptor. Landlock alone
cannot revoke a handle already open at the time of restriction.

The policy handles all filesystem rights through ABI 3. After the first
Python process exits, the trusted driver prepares persistent WAL and SHM
files and closes its SQLite connections. The worker can write and truncate
only the existing index and registry databases and their WAL and SHM files.
It can write the separate dispatch counter. It cannot create or remove files
in any store. The Host keeps its snapshot in `private/evidence` so the worker
can read newly published evidence without granting read access to the whole
control tree. All four store trees are readable. Other read exceptions cover
the executable, system libraries and loader cache, boot ID, synthetic viewer
records, clocks, crash selection and package digests.

During Serve the worker requires `EACCES` for reading the controller JWT key
and unrelated SQLite database, and for writable opens of both, the lease
snapshot, all eight marker and epoch files, compatibility database and
sidecars, HLS assets and selected fixture inputs. It checks denied creation
in the root, key, foreign, evidence and four store directories, plus path
truncation and unlink of the foreign database. The parent checks protected
file identities, change times and digests across the worker turn and checks
the live evidence again at the barrier before the Host retires it. The
PID-checked socket must carry the worker's descriptor and denial acknowledgement
before **each** SIGKILL. Both cases repeat the original credential, lease,
stale-command, progress audit, no-replay and Python reopen checks above.

**Limits.** The scope is this worker process and its descendants. Python and
the Host remain trusted. The policy allows directory listing within the
workspace and procfs, execution of the worker and system library paths, and
access to all tables in each writable database. It does not mediate general
metadata changes, networking, IPC or later descriptor transfers. The JWT key
is a private file; the deterministic manifest test seed is compiled into the
test binary. This fixture does not qualify production key management, the
`media` signing worker, arbitrary SQLite sidecar recreation, writable HLS
publication or a general sandbox for other workloads.

## Unix process handoff

Each worker generation gets an Axum listener on an ephemeral loopback port.
The test sends each POST once on a fresh HTTP/1.1 connection, including a
forged legacy authorization carrier. The worker requires that the edge strip
that carrier and the bearer header before forwarding the authenticated context.

`unix_progress_handoff` launches the library test executable twice using
`/proc/self/exe` and an exact filter for the ignored `worker` helper. This
keeps the running binary available if Cargo replaces its path. Each child
connects to the Host's private Unix socket through `CapabilityRuntime`. The
`rust-process` manifest requests four exclusive read-write storage leases:

| Resource | Lease name | Private directory |
| --- | --- | --- |
| `media-index` | `media/index` | `index` |
| `playback-registry` | `media/playback` | `registry` |
| `jellyfin-compat-state` | `media/jellyfin-compat` | `compat` |
| `hls-packages` | `media/hls` | `hls` |

`DurableStorageLeases` publishes all four grants. At register, health, serve
and request dispatch, the child compares the complete ordered ABI 1.6 grant
list with fixed directory policy and verified live generation evidence. A
read-only JWT returns 403 on writes.
At serve time each Linux child reopens the marked registry against the kernel
boot ID from `/proc/sys/kernel/random/boot_id`. It pins that boot ID across
requests. Changing the metadata boot ID after activation causes a 503 on open.
Changing the epoch file after activation causes a 503 before `post` runs.
The progress writer checks again immediately before commit. For each store,
injecting epoch drift after the upsert returns 503 and rolls back both the row
and its audit trigger. The dispatch log records four aborted attempts. The file check and SQLite
commit are separate operations; the single-owner requirement still applies.

Generation 1 acknowledges a direct insert. For the next HLS update, the child
exits with code 73 after `post` commits and before returning the reply to the
runtime. The router returns **504 (uncertain)**. The parent reaps the process,
fences generation 1 and reopens SQLite: the committed rows match Python.
An append-only dispatch log and SQLite insert/update triggers count attempts
and commits separately, including duplicate upserts.

The test rejects readmission of generation 1 after retirement and again while
a fresh Host owns epoch 2. It verifies that no replay occurred before issuing
two new POSTs (replacement grant and admin reset), compares their responses
and rows with Python, then checks the final rows after graceful unload.

## Progress reads and Continue Watching across handoff

`unix_progress_handoff` also sends authenticated GETs over the same TCP
router. The signed probe copies `media.progress.read` from the media manifest
and adds the shadow read route for `/api/v1/media/continue-watching`. Both
use the same fixed viewer as the progress writer. Anonymous callers, revoked
JWTs, write-only tokens and other viewers are denied. A query parameter cannot
select another viewer's saved position. Each stale storage epoch blocks both
reads.

At Serve the worker pins the device and inode of `index/native.sqlite`. A
Linux test-only adapter selects that fixed file for `SyntheticIndex`. The
parent holds a connection open in WAL mode across both generations. The
reader checks file identity and sidecars before the shared health probe can
open SQLite. The adapter retains its ownership, link, read-only, query-only,
schema and data-version checks. `progress_reads_require_existing_wal_and_pinned_index`
checks that reads refuse missing sidecars without creating them, reject a
substituted database even with live sidecars, and succeed again when the
original file is restored. Both routes return 503 after unload.

`GET /api/v1/media/progress?work_id=…&edition_id=…` returns the saved native
row without a Cache-Control header. Omitting `provider_item_id` leaves
`provider_progress` null.
Continue Watching returns `Cache-Control: no-store` and checks live grants
and catalog revisions in its read transaction. Revoking the grant removes
the item from the list while leaving the viewer’s saved row readable.
Restoring the grant restores its place in the list.

After the uncertain HLS update, generation 2 reads both projections before
the next mutation. The saved row matches the Python result, including the
watched flag, normalized position and timestamp. The watched item is absent
from Continue Watching. The test checks the POST log and commit triggers
again at that point to rule out automatic mutation replay. It repeats the
reads after the replacement-grant write and admin reset.

### Jellyfin provider progress alongside native progress

Run `cargo test --locked --offline --lib jellyfin_provider_progress`. The
`provider` mode of `scripts/progress_write_fixture.py` captures the Python
controller's responses using synthetic Jellyfin movie rows. The parent
replays the same native POST and committed provider changes against the
leased index and compares each TCP GET status and JSON body with Python.

The worker reads both positions in one read-only transaction. Native progress
uses the bound scope, work and requested edition. Provider progress uses the
same scope, the requested Jellyfin item and its projected work identity. A
different edition of that work can supply provider progress. The adapter
passes the played flag, position and runtime ticks, revision and observation
time to the shadow projection. Raw `UserData` stays inside the worker.

The corpus starts with provider-only progress and then saves a different
native position. It checks another viewer's overlapping and exclusive items,
a forged scope, a mismatched work, stale and refreshed rows, tick conversion,
duration clamping, played state and invalid field types. A malformed selected
provider record returns 503 while native-only and unrelated reads still work.
The replacement worker reads the last committed observation before the next
update. SQLite triggers and the dispatch log verify one native write, no
automatic replay and only the provider changes injected by the parent.
This test uses no Jellyfin service or provider writeback.

## Native receiver POSTs (`2bd84ea08`)

From `ozma-media-parity`, with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib native_posts_match_python_over_tcp
```

Both signed Unix workers clone the write-scoped `control`, `play` and
`offers/{offer_id}/play` POSTs under `/api/v1/media/`. The test sends one
loopback TCP request per case and compares status, JSON, ordered calls and
final fake device state with the Python controller on a private SQLite
backup. Python runs `MediaRouter` with library search, TV power, readiness
and Kodi RPC replaced. The worker reads only synthetic inputs. The devices
start each case from the same state; no TV, provider or content server is
contacted.

* `control` checks pause (including already paused), resume, seek and stop,
  readback evidence, zero or multiple active videos, wrong active offer,
  unsupported target and out-of-range seek. `play` checks exact movie
  selection, resume, ambiguous years, missing titles and incomplete search.
  A configured managed receiver blocks all three legacy commands with 409.
* Granted playback and controls check the bound catalog viewer, ready offer,
  revision, grant and receiver origin. Both runtimes use the seeded `fx-a`
  observation time for authorization. Expired, revoked, absent and stale
  cases exercise denial. A committed revocation also blocks subsequent reads
  of the same offer for play and control.
* The fake receiver verifies the encoded loopback content endpoint and a
  signed read-only cookie with media audience, 300-second lifetime, user,
  scope, offer, revision and grant. Only the offer and revision enter the
  command trace. `media` uses its fixture issuer; `probe` uses a separate
  disposable signing key and still omits public content-ticket issuance.
  The fake receiver checks against a separately provisioned public key;
  substituting the wrong key prevents any device call.
  Responses are checked for caller JWTs, cookies, forged credentials, private
  paths, device credentials, grant IDs and upstream errors.
* Edge checks deny anonymous, read-only and revoked tokens. A foreign writer
  cannot command the router. Each stale storage epoch blocks dispatch before
  device calls. A private Unix socket also pauses the worker after preparation
  and before the command: epoch drift or a newly revoked grant prevents the
  command. Preparation calls can already have occurred at this point.
* A lost Kodi reply can be reconciled by readback for movie opens and
  controls. Failed readback, unchanged state after a lost pause or stop,
  and lost granted opens return 504. Separately,
  the worker exits after each kind of successful effect before replying. The
  host returns 504; the original trace and device state match one Python call
  both before and after replacement. A new explicit request exercises the
  replacement. This checks automatic replay only; clients must still inspect
  receiver state before retrying.

**Limits:** The fixture models one player, one granted endpoint and a small
movie library. Series and episode selection, fuzzy matching, real device
timing, concurrent commands, credential delivery over a network, receiver
content downloads and actual playback remain unverified. The final lease
and grant checks cannot make a remote effect atomic with revocation.

## Native provider and storage reads (`11a5063e6`)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib native_gets_match_python_over_tcp
```

The signed `media` and `probe` workers clone five native GETs under
`/api/v1/media/`. The test compares loopback TCP status, JSON or binary
content and selected response headers with the controller TestClient on a
private SQLite backup. The fake router supplies health and `MediaItem` inputs.
Python runs `Seerr.find` with only its HTTP call replaced. That replacement
checks the configured synthetic origin, API key, user and GET method. The
workers use the same provider inputs and compare ordered calls, including
the encoded Seerr search path and router query, kind and limit. No provider
socket is opened and no acquisition or playback request is submitted.

* `acquisitions` uses the named JWT's `user:` scope. Two users share a work
  ID. The test checks ordering, work and limit filters, malformed records,
  and omission of idempotency keys and private evidence.
* `catalog/artwork/{entity_type}/{entity_id}/{image_type}/{image_index}`
  checks current viewer-bound item and collection rows. The test compares
  PNG bytes, MIME type, quoted ETag and `private, max-age=3600`. Missing,
  stale or foreign records, invalid indices, unconfigured or public roots,
  symlinks, a stored path escaping the artwork root, wrong sizes and
  same-size digest mismatches are covered.
* `discovery/seerr` checks movie-only matching, deduplication, optional year,
  title normalization, stale catalog and offer revisions and expired,
  missing and revoked grants. A fresh item remains visible after grant
  revocation with `playback_authorized: false`. Provider errors, invalid
  configuration and corrupt catalog projections return 503.
* `health` requires admin scope. The response exposes only enabled flags
  and provider `ok` values. `search` requires the configured viewer and
  checks query validation, the ten-item limit, partial results and missing
  or disabled configuration. Router exceptions produce generic 502 errors.

All five reads run before and after replacement. Edge checks cover anonymous,
revoked and insufficient-scope JWTs. The test invalidates each storage epoch,
checks that denied requests never reach a provider, and checks SQLite data
version for unexpected writes. It scans headers and bodies for JWTs, forged
credential carriers, provider keys, raw errors, paths and private evidence.

**Limits:** coverage uses synthetic Seerr acquisition records, Jellyfin movie
rows with TMDB IDs, a fixed discovery response clock and small PNGs. Both
runtimes check grant and evidence times at the seeded `fx-a` observation so
the evidence window cannot expire during replacement. The
fixture rejects linked artwork and unsupported catalog shapes. Arbitrary
Unicode case folding, voice fallback, provider ranking, live credentials,
and network retries remain unverified. The separate streaming test below
covers large artwork through both workers.

## Placement and optimization policies and placement jobs (`db8c7a567`)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib placement_matches_python_over_tcp
```

Both signed four-store fixtures clone six native routes under `/api/v1/media/`:
GET `placement-policies`, `optimization-policies` and `placement-jobs`;
PUT `placement-policies/{policy_id}` and `optimization-policies/{policy_id}`;
and POST `placement-jobs/{job_id}/cancel`. The TCP client compares status
and response JSON with the real Python handlers on a SQLite backup. Both
sides use a fixed UTC clock. After each case the test compares every column
of both policy, job and reservation tables plus placement capacity and
inventory, including rows belonging to a second viewer.

The fixture binds the catalog to `fixture-user-1`. Tests cover read, write
and admin scopes, missing and revoked tokens, wrong scopes, foreign users,
overlapping policy IDs, foreign job IDs and ignored caller scope overrides.
Responses exclude the private storage roots, capacity, grant IDs, hashes and
readback evidence. The source, staging and destination directories live under
the disposable index lease. Symlink replacements are rejected.

* Policy comparisons cover defaults, sorted and deduplicated pins and tracks,
  malformed JSON, unsupported fields, invalid limits, missing configuration,
  stale revisions and disabling and re-enabling a policy. Two concurrent
  creates or updates using the same precondition yield one 200 and one 409.
  After retirement Python reopens the worker database and rejects placement
  and optimization plans based on revision 2 after revision 3 was committed.
* Capacity includes placement and optimization reservations across viewers
  and unmanaged inventory. Python refreshes capacity before checking the
  expected revision. A 409 can therefore leave a newly configured capacity
  row. Tests remove the row first and check that effect for both PUTs.
* Job pages check ordering, bounds, receipt times and `playable` for verified
  jobs. Cancellation releases only the matching reservation for an unstarted
  or cleanly failed job. Repeated cancellation succeeds. A competing writer
  holds a copy claim until cancellation arrives; the committed claim makes
  cancellation return 409. Existing destination bytes and `.part` or `.staged`
  artifacts also block cancellation and survive unchanged.

The worker checks all four lease epochs at entry and again before commit.
Stale epochs and deferred commit failures return 503 with unchanged rows.
For each PUT and the cancel POST the worker exits after commit before reply.
The client receives 504, checks durable state, replaces the worker and lists
again. A separate attempt trace checks for automatic replay even when a
second request would have no further effect.

**Limits:** the test seeds synthetic jobs and receipts. No copy, eviction,
encoding, provider requests or background execution runs. Cancellation checks
nested destinations and unsafe parents. The fixture combines capacity and policy
writes in one transaction. Python commits them separately, so a crash between
those commits and live filesystem races remain unverified.

## Workflow jobs (`57027af9f`)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib workflow_jobs_match_python_over_tcp
```

Both signed four-store processes clone seven native registrations below
`/api/v1/media/workflows/jobs`. GET lists jobs or reads `/{job_id}`. POST
submits a definition or addresses `cancel`, `reconsider`, `resume` or
`dispatch` under a job. The test sends each request over loopback TCP.
Python's TestClient calls the real handlers on a private SQLite backup.
Both sides use the same fixed UTC clock and synthetic worker generation IDs.
Python's task factory holds queued workflows without starting the execution
coroutine. The worker appends the job ID to a private queue trace after
commit. No adapter, tuner, provider, scheduler or delivery service runs.

The comparison checks status and body, every column of `media_workflow_jobs`,
`media_tuner_reservations` and `media_workflow_worker_leases`, and the ordered
queue trace. Cases cover two named JWT owners, read/write permissions, admin
listing, anonymous, revoked and wrong-scope tokens, spoofed query scope,
foreign job IDs, list limits, state filters, definition validation, Unicode
trigger keys and conflicting definitions with the same idempotency key.

Concurrent TCP requests are compared with two serialized Python calls in
either response order. Duplicate submission persists one job; two dispatches
queue it once. Two running-job cancellations advance the revision twice.
Of two reconsiderations using one revision, only one can update the conflict.
Overlaps on the same tuner count across owners. Cancelling the scheduled job
lets the other owner reconsider and dispatch. The test exercises missing,
conflicting, future, current and elapsed reservations. At the end boundary,
dispatch commits `missed` even though the response is 409.

For submit, cancel, reconsider, dispatch and a rejected resume that releases
its temporary lease, each of the four storage epochs
is invalidated at entry and immediately before commit. A deferred foreign-key
violation also forces rollback. The fixture requires 503, unchanged rows and
no queue append. A separate worker exit after commit and before reply yields
504. The test compares persistent rows before and after replacement, reads
the job, and counts mutation attempts separately from queue admissions to
detect retries. Live worker leases block replacement dispatch; an explicit
request after simulated expiry acquires the lease with a new revision.

### Python behavior and limits

* Resume first requires a lease, available only for indexed `planned` and
  `running` jobs. The resume function requires `failed` or `partial`. On
  consistent rows those latter states return 409; planned and running jobs
  without a competing lease return 404 and retain no new lease. The test also
  covers missing runtime (503), missing job, foreign owner and local or remote
  worker conflicts. A successful resume and its lost reply remain unverified.
  Python can briefly acquire a lease before checking ownership. The fixture
  avoids claiming foreign jobs and compares final lease rows. Transient
  cross-owner contention and foreign expired leases are unverified.
* Python cancellation updates the payload, timestamp and revision while
  leaving the indexed state unchanged. A cancelled payload can still appear
  under `state=planned`. The fixture preserves this behavior. Submitting `{}`
  also reproduces Python's plain-text 500: the handler references `CatalogError`
  before its local import. Production code is unchanged.
* Only the synthetic five-step provider and one-off tuner definitions,
  empty checkpoints and whole-second UTC windows are covered. Arbitrary graphs,
  real execution, completion, lease renewal and scheduler recovery are unverified.
  The fixture combines job creation and reservation in one transaction;
  Python commits these separately. Fault injection checks worker rollback,
  not Python crash parity between those commits. The gap between lease commit
  and queue append is also untested. No automatic replay was observed at the
  tested post-commit reply boundary.

## Watchlist and movie watches (`94d6ee0ba`)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib watchlist_and_movie_watches_match_python_over_tcp
```

Both signed four-store workers clone the native `watchlist` GET and shared
POST/DELETE registrations. The fixtures also register Python's `movie-watches`
GET and `movie-watches/{watch_id}/cancel` POST under `/api/v1/media/`.
Those two routes are absent from the production manifest.

The TCP client compares statuses and full JSON with the controller TestClient
on a SQLite backup. `PendingMovies` and `MediaIndex` share the private leased
index in this fixture. The voice configuration supplies a stable scope only;
no provider, acquisition service, display or delivery loop runs. Both sides
use fixed creation time and a deterministic sequence of test entry IDs. The
test compares all columns of watchlist entries, movie occurrences and
acquisition records for all scopes after each case.

* A named JWT selects its own `user:` watchlist. Two users save the same work
  independently. Tests cover query spoofing, malformed JSON, field validation,
  page bounds and tie ordering, duplicate work with a changed title, distinct
  works sharing a title, cross-user deletion and re-adding a deleted work.
* Movie management binds one JWT user to one synthetic voice configuration.
  A second configuration shares an occurrence ID. Listing filters terminal
  states and attaches only that user's acquisition summary. Cancellation
  clears the result for watching, ready, decision and approved occurrences.
  Playing and result states reject cancellation. Acquisition records remain
  unchanged. Malformed acquisition JSON makes listing unavailable.
* Concurrent TCP pairs are compared with the two serialized Python responses
  in either order: duplicate add (201/200), delete (200/404) and cancel
  (200/409). A separate SQLite writer holds a playback claim until the
  cancellation reaches the worker. After the claim commits, cancellation
  returns 409 and the playing row survives.

For a foreign admin-only JWT, the Rust edge returns 403 `insufficient_scope`
before dispatch. Python returns 403 with the movie-watch user binding message.
The test checks both responses separately. With explicit read or write scope
added, both return the same binding denial.

The test exercises missing, revoked and wrong-scope tokens, admin access,
all four stale epochs and deferred commit failures. Each mutation uses an
immediate transaction with checks before opening, after locking and before
commit. For add, remove and cancel the worker also exits after commit before
replying. The client receives 504, checks the rows, starts a replacement and
lists again. An independent dispatch count detects automatic retries even
when repeated effects would leave identical rows. This covers current
synthetic tables and the configured runtime; legacy migration and live
delivery are outside the fixture.

## Catalog item edits (`4f8662fd1`)

From `ozma-media-parity` with the controller Python environment and FFmpeg on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib catalog_puts_match_python_over_tcp
```

Both signed Unix workers clone the write-scoped PUTs under
`/api/v1/media/catalog/items/{provider}/{provider_item_id}/`. The TCP test
registers one generated movie for two viewers on the private index, seeds
HLS session rows and progress, and runs the actual Python handlers against
a backup. Both runtimes use the same fixed review time. The comparison covers
status, full JSON and every column in the item, scope revision, delivery offer,
grant, HLS session, progress, placement job and optimization job tables.

* `metadata` replaces or clears viewer overrides on Jellyfin or local movies.
  The comparison covers all six fields, Unicode, rating conversion, invalid
  values, unknown fields, stale source revisions and missing or stale items.
* `identity` reviews a native movie against TMDB or IMDb. A successful review
  preserves the edition, rewrites scoped offer and HLS payloads and moves
  progress to the new work, retaining a newer destination row. Either kind
  of job referencing the offer blocks the review. The test checks malformed
  IDs, unsupported namespaces, provider restrictions and revision conflicts.

The worker binds the viewer and reviewer to the authenticated JWT. Tests
cover write and admin access, missing and revoked tokens, read-only tokens,
foreign writers and forged scope fields. Each write uses `BEGIN IMMEDIATE`
and checks the pinned index and all four leases before opening, after taking
the write lock and just before commit. Each stale epoch is exercised both
at entry and after staging the changes (503). A deferred foreign-key failure
at commit returns the Python 409 and rolls back all changes for each PUT.

For each route the worker also exits after commit before replying. The host
returns 504. The test checks the committed rows, replaces the worker and
reads the item by GET. The scope revision must advance exactly once; neither
the host nor replacement retries the effect. An explicit repeat of the
identity PUT after readback advances the scope revision again, as in Python.

Coverage is limited to the synthetic movie shapes accepted by the fixture.
The local response includes the scanned root index and relative filename.
Playback authorization stays unchanged. Collection member responses retain
the Python field ordering documented below.

## Imported catalog reads (`32586802f`)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib imported_catalog_matches_python_over_tcp
```

Both signed processes clone four read-scoped GETs under `/api/v1/media/catalog/`.
The test seeds disposable migration rows for two viewers with overlapping
collection and item IDs. It compares TCP status and full JSON with the Python
controller's TestClient on a backup, applying the same state transitions to
both databases. It checks anonymous and revoked JWTs (401), write-only and
foreign JWTs (403), read and admin access, ignored caller scope overrides,
each stale storage epoch (503) and SQLite data version across reads.

* `collections` orders summaries by title and ID, includes scoped counts,
  and exposes stale summaries only on request. Exceeding the requested
  inventory bound returns 422.
* `collections/{collection_id}/members` resumes an ordered page across worker
  replacement. Current collections retain stale items and ID-only stubs for
  missing rows. A stale collection returns 404 even with `include_stale=true`.
* `library-access` reflects changes from explicit folder IDs to all folders.
  A stale policy returns 404. An inconsistent stored policy fails closed in
  the fixture. Revoking a playback grant leaves catalog membership and
  identity metadata visible, as in Python.
* `identity-candidates/{media_type}/{namespace}/{external_id}` returns fresh
  scoped matches, including local reviews tied to the current source revision.
  The test covers movies, series, episodes, namespace priority, invalid
  combinations and truncating 51 matches to 50 in provider/item order.

**Python compatibility detail:** `get_migration_collection_page` passes the
membership ID before the provider to `_row_to_item`. For a populated member
such as `demo-b`, Python returns `provider: demo-b`, `provider_item_id: jellyfin`
and `edition_id: demo-b:jellyfin`. The worker mirrors this only in the member
payload after the scoped lookup. `member_provider_item_ids` keeps the actual
IDs. The fixture supports the existing Jellyfin TMDB movie projection for
members and limits collection metadata to public string fields `Id`, `Name`,
`Type` and `Overview`. Unexpected fields fail closed with 503.

## Discovery catalog and offer selection (`4d4157867`)

From `ozma-media-parity` with the controller's Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib discovery_catalog_matches_python_over_tcp
```

The signed `media` and `probe` processes clone three read-scoped manifest
GETs: `/api/v1/media/catalog/search`, `/api/v1/media/catalog/items/{provider}/{provider_item_id}`
and `/api/v1/media/offers/select`. Each test starts the private Jellyfin peer,
syncs four movies and discovers ready offers for the first two. A Python
TestClient runs the controller handlers against a SQLite backup of that
catalog. For selection, the test supplies the discovery clock to the index's
`select_delivery_offer` method so both runtimes evaluate the same grant window.
The Rust worker reads the pinned index in a read-only transaction and checks
the four leases before and after it. No request chooses the viewer scope.

The comparison checks statuses and complete JSON, including metadata,
identity, signed search cursors, offer evidence and the quoted content URL.
The test resumes a two-item page on the replacement worker. It checks literal
wildcards, prefix and substring matching, provider filtering, repeated query
keys, malformed and mismatched cursors (400), a changed snapshot (409),
invalid filters (422), missing items (404) and stale inclusion. A second
viewer's row is outside the bound catalog. Missing and revoked JWTs get 401;
write-only and foreign identities get 403. Stale leases, malformed stored
offers and unsupported provider reference fields fail closed with 503.

Selection checks work, edition, minimum and preferred resolution and repeated
track requirements. The TCP client opens a playback session using the selected
offer ID and reads the exact movie bytes from `content_url`. It resumes the
session and fetches the same bytes after replacement. Revoking the grant
blocks selection, content, session reads and new opens while the catalog item
remains visible until marked stale. Python returns the synthetic loopback
location and evidence hashes in the offer. The test excludes grant IDs,
credentials, filesystem paths and foreign data from responses.

This qualification covers the small synthetic Jellyfin movie catalog with
ASCII title keys, unreviewed TMDB identities and the existing discovery
profile. It does not qualify Unicode NFKC case folding, the controller's
large-catalog substring work budget, arbitrary provider metadata or activation.

## Catalog browse across worker replacement

Run `cargo test --locked --offline --lib catalog_browse_matches_python`.
The signed probe copies `media.catalog.browse.read` from the media manifest.
`GET /api/v1/media/catalog/browse` uses `SyntheticIndex::project_browse` on
the shared, pinned `index/native.sqlite`. The progress read tests also check
browse with missing WAL sidecars, a substituted index, each stale storage
epoch, anonymous requests, revoked JWTs, write-only tokens and admin access.

The `browse` corpus compares TCP statuses and full JSON bodies, including
signed cursors, against Python. Every query supplies another viewer's
`principal_scope`. The authenticated viewer still sees only their own rows,
even when the two catalogs share an item ID. The other viewer's JWT gets
403. A cursor issued for that viewer's scope, a malformed cursor or changed
page filters get 400. Invalid limits and stale-item flags get 422.

Generation 1 returns the first three items. Generation 2 uses that response's
cursor to resume and reads through the final page. The combined rows match
the full Python listing in order. Python then completes an empty full scan;
the parent applies the corresponding freshness and revision changes in one
transaction on the disposable index. The old cursor returns 409, the default
listing is empty and `include_stale=true` returns all nine rows. The parent's
SQLite data version, progress rows and POST log check for unintended writes.

### Jellyfin references in browse results

Run `cargo test --locked --offline --lib catalog_browse` for the handoff and
malformed-reference cases. Python's catalog route returns `raw_reference`
and merges its fields into `metadata` alongside `Name`. The shadow reader
reconstructs the following subset for synthetic Jellyfin movies:

- `Id` must match the selected provider item ID.
- Optional `RunTimeTicks` must be a positive signed 64-bit integer.
- Optional `UserData` must contain a boolean `Played` and may contain a
  nonnegative signed 64-bit integer `PlaybackPositionTicks`.

Browse preserves the original tick values and omitted fields. The separate
progress route converts ticks to milliseconds and filters stale observations.
The tests compare both routes with Python before and after worker replacement,
including a second viewer with the same provider item and work IDs. They check
response bodies and decoded cursor payloads for the other viewer's private
markers. Cursor payloads also exclude the bound viewer's progress fields.

Python can echo additional stored fields. The shadow reader deliberately
returns a generic 503 for the entire page if a selected reference contains
unknown fields, duplicate keys, a mismatched ID or invalid types or ranges.
The provider-progress corpus still exercises private nested fields: browse
refuses those rows while the progress route projects its supported fields.

## Compatibility and HLS storage checks

The private fixture uses `JellyfinCompatibilityRuntime` to create the SQLite
schema and resolve Alice's synthetic item mapping. FFmpeg generates a one-second
VOD variant and transport stream. Python checks the complete package inventory
with `inspect_published_hls_vod` and updates the disposable ready session's
package path and byte counts. The worker checks the mapping through a read-only
SQLite connection, the private package files, and their combined size against
the index. Missing resources block startup, retire the failed generation and
leave no serving route. A subsequent generation starts after repair.

Drift in either additional epoch denies authenticated progress and playback
opens with 503. Removing the database or segment also blocks progress without
recreating files. A separate provider test removes one snapshot entry at a
time: failed retirement retains all four reservations, and neither a partial
snapshot nor a missing marker restores any reservation. With no writer running,
restoring the original evidence permits complete readmission and retirement.

The worker reads the package and mapping in these checks. It does not transcode
on request or publish or delete packages. Playback operations verify the grants before entering the registry;
only progress has an additional check immediately before commit. The test
does not establish atomic transactions across stores.

## Periodic PlaybackInfo cleanup and 30-day history (`015743099`)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib playback_periodic_retention
```

Each signed transcode fixture starts one Tokio interval during `Serve`, after
startup recovery. The first tick waits a full period. The worker skips missed
ticks and skips a pass if preparation or a session mutation holds the shared
slot. It joins the task on drain or unregister. The fixture interval is 60 s;
the test uses 150 ms with a private Unix observer. The observer receives only
the synthetic timestamp, outcome and row counts, plus a shutdown marker. It
never sends a tick or acknowledgement. Synthetic time sets the expiry cutoffs;
the interval runs on real elapsed time.

Each pass checks the four storage epochs and reconciles the single sealed
package before pruning compatibility rows. A transaction can remove eight
expired stream tickets, stop eight idle sessions and delete eight stopped
history rows for the fixture viewer. The three limits are independent. The
worker rechecks leases before commit. A busy compatibility writer or stale
epoch defers work to a later tick. The 50 ms SQLite busy timeout applies to
the cleanup writer connections; the row caps do not guarantee a wall-clock
deadline for filesystem operations.

The `probe` and `media` tests lose a committed PlaybackInfo reply, replace
the worker and send no further HTTP requests through package, ticket and idle
expiry. They check each stale epoch, SQLite contention, recovery on later
ticks, the 12-hour idle boundary, shutdown notification and EOF. The attempt
trace stays at one POST until the client explicitly starts a new transcode.
A tick while FFmpeg output is staged skips the busy slot. The new playing
session, ticket and package survive history cleanup and another replacement;
the client lists the session and decodes the original scoped stream. Ten old
rows drain in batches of eight and two. Another viewer's history and a newer
stopped row remain intact.

**Python comparison.** Both keep stopped sessions at exactly 30 days since
`stopped_at` and delete them one second later. The Python subprocess checks
the boundary through authenticated `/Sessions` after a new login. Python
performs this viewer-wide pruning on session creation and listing. It checks
idle state lazily and prunes expired tickets during login or issuance. Its
configured HLS cleanup runs at startup and during native preparation, leaving
compatibility bindings behind. The worker also runs unattended, detaches the
expired binding and limits each timer pass. Its idle stop timestamp is the
first successful sweep or qualifying request after the idle limit, so the
retention start can differ from Python's on a quiet server. This exercises
the dispatch fixture only; the test advances dates without waiting 30 days.

## PlaybackInfo expiry and lost replies (`7f79887cf`)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib playback_expiry
```

The signed `probe` (root) and `media` (`/emby`) workers and the actual Python
controller independently transcode the synthetic MP4. The test controls a
private clock in each disposable workspace. Python patches the time sources
in `jellyfin_compat` and `media_index` in a subprocess. The worker reads a
bounded timestamp outside HTTP; fixture SQLite triggers timestamp the writer's
rows in the issuance transaction. A one-day login keeps login expiry separate
from idle playback. The test refreshes synthetic offer observations before
new preparations and session listings that need fresh evidence.

| Time since first reservation | Observable result |
| --- | --- |
| 7 s | Encoding has finished. Ticket and play session start seven seconds after the package clock. |
| 59 / 60 / 61 s | The original grant allows delivery, expires at equality (404), then allows delivery after its end is cleared. Expiring the grant leaves the package intact. |
| 14,399 / 14,400 s | The package survives replacement one second before expiry. At equality delivery returns 404 even with a valid ticket. |
| 14,406 / 14,407 s | The old URL returns 404 then 401. Ticket validity ends exactly four hours after issuance. Expired ticket rows are pruned on new issuance. |
| 28,806 / 28,807 s | The second preparation, committed at 14,407 s with a lost reply, still occupies the slot (503) then expires. An explicit new PlaybackInfo succeeds. |
| 57,607 / 57,608 s | `/Sessions` leaves the lost `created` session intact at exactly 12 hours idle and marks it stopped one second later. |
| 72,007 / 72,008 s | The first `playing` session, refreshed by Progress at 28,807 s, stays visible at the inclusive idle boundary then stops. |

The worker exits after the second binding commit and TCP returns 504. The
Python client discards that response. Neither client retrieves the missing
play ID, package ID or ticket from private state. The harness checks aggregate
occupancy, session states and the operation trace independently. No replacement
issues a ticket or repeats a POST. The client follows the first and fresh
master and variant links, decodes the segments and explicitly stops the fresh
session. Progress on the original play ID still works after its package and
ticket expire. Its playback state and the unrelated health package survive
replacement and cleanup.

**Cleanup differences.** Python capacity ignores expired rows. Its configured
cleanup removes package rows and files but leaves `compat_session_hls` behind.
The worker reconciles during `Serve` and before accepting a supported new
preparation. It detaches only the owned expired binding and uses the sealed
retirement path below, preserving the compatibility session and independent
ticket lifetime. The test exercises both cleanup paths. Each stale store epoch
and a changed package deadline prevent replacement from reclaiming the slot.
The worker checks the deadline against the owner record and reservation time.
The separate periodic test above covers unattended expiry and 30-day history.
Python process death remains outside qualification. The ABI 1.6 credential differences
documented below remain unchanged.

## PlaybackInfo recovery after SIGKILL (`471f624d8`)

Run `cargo test --locked --offline --lib playback_info_sigkill_recovery` from
`ozma-media-parity` with the controller Python environment on `PATH`. This
uses the same synthetic MP4 and real encoder as the TCP test below. The
signed `probe` worker receives root requests and `media` receives `/emby`
requests. The parent waits on private Unix sockets, checks the child PID,
sends SIGKILL and verifies the exit signal, HTTP 504 and lease release.
Only the package ID and PID cross the barrier. The attempt trace contains
operation, alias and credential mask. The disposable SQLite records use
login and ticket hashes; no plaintext credentials or URLs are logged.

The replacement reconciles the stores during `Serve`, before activation
succeeds. The binding transaction decides whether playback survives:

| Interruption | State before the replacement accepts requests |
| --- | --- |
| Native publication committed, or compatibility intent pending | Remove only the newly owned package, pins and ready row. |
| Ticket and play session committed, including a kill inside the binding transaction | Delete the exact unpublished pair and retire its package. |
| Binding committed, or stop transaction still open | Preserve the original session, ticket, binding and inspected package until their respective expiry rules apply. |
| Stop committed, including after the compatibility cleanup record is cleared | Keep stopped history and the ordinary ticket expiry semantics; finish native retirement. |
| Native retirement committed, or first file unlinked | Resume the existing sealed reservation cleanup, validating every remaining entry before deletion. |

The native readiness transaction copies the publication seal into a singleton
owner row. In the separate compatibility store, fixture-only triggers capture
the ticket hash and play ID inside the existing writer transaction. Binding
and stop each advance the compatibility record in the same transaction as
their effects. Cleanup removes the compatibility record first; the native
owner remains until retirement transfers responsibility to the reservation
in one commit. Recovery never reruns PlaybackInfo, the encoder, issuance or
the stop request. The test checks dispatch counts and retained identities,
including an interrupted issuance after a previous stop for the same login,
item and grant. It checks the unrelated health package by inode and digest
and leaves a separate untracked directory intact.

Stale epochs for each of the four stores, conflicting package IDs and a
byte-identical replacement inode cause activation to fail. The test restores
the original evidence before retrying. This qualifies process death in the
single-slot dispatch fixture. It does not simulate power loss, concurrent
external database writers or Python controller crashes. A committed binding
whose reply was lost remains durable; recovery cannot return the lost secret
to the client. The test uses private state to identify it for explicit stop.

## Jellyfin PlaybackInfo rendition switching (`97a87a96a`)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib jellyfin_switching_over_tcp
```

The signed `probe` and `media` workers each receive authenticated PlaybackInfo
POSTs at the root and under `/emby`. The ten-second synthetic 640×360 MP4
uses the native CPU ladder. Verified source dimensions and duration select
this profile. Both responses describe the source tracks and 100,000,000
runtime ticks. The version 6 master lists these H.264 High / AAC-LC variants:

| Playlist | Dimensions | Advertised bit/s | CODECS |
| --- | --- | ---: | --- |
| `360p/index.m3u8` | 640×360 | 985600 | `avc1.64001e,mp4a.40.2` |
| `240p/index.m3u8` | 426×240 | 510400 | `avc1.640015,mp4a.40.2` |

The worker splits FFmpeg's packet-aligned ranges into 4, 4 and 2 second
segments for each variant. It probes all six segments before publication,
including the AVC sequence parameter set bytes and stereo 48 kHz audio.
FFprobe may close its input after reading the fast-start MP4 metadata. The
fixture accepts that early pipe closure only for MP4 discovery with successful
exit and validated output. Source digest verification still covers every byte.

The Python controller independently packages the same source through its
PlaybackInfo handler with libx264. The test checks each rewritten URL against
the item, play ID, HLS ID, ticket and exact child path. After restoring only
the relative child names, all three playlists must match the Python files
byte for byte. Each runtime serves its own encoded bytes. A variant can link
only to its own numbered segments. The allowlist comes from the pinned
profile; the two-second and seeded packages keep their original three paths.
The package cap remains 1 MiB, playlists fit one block and segments retain
the one-slot channel and per-block checks.

Both first segments arrive before retirement. The client uses the same scoped
URLs through the opposite alias on the replacement for the remaining cuts.
The native decoder checks both 360p → 240p → 360p and the reverse: 300 video
frames, keyframe starts, identical presentation timelines, steps of 3000 video
and 1920 audio ticks at 90 kHz, and continuous 440 Hz audio around both cuts.
Grant withdrawal denies all nine paths. Explicit stop still works; restoring
the grant cannot revive a stopped package. A changed final 360p segment
blocks activation until repaired. Actual SIGKILL between rendition writes
and after the first cleanup unlink tests recovery of both directories and
all pins without automatic POST replay. The unrelated health package remains.

**Limits:** this adds one fixed SDR CPU ladder, default English audio and no
burn-in. The client selects the switches explicitly. Live adaptive bitrate
selection, arbitrary ladders, alternate Jellyfin audio/subtitle negotiation,
NVENC and identical encoded bytes across runtimes remain unverified. The
existing ABI 1.6 query credential differences below still apply.

## Jellyfin PlaybackInfo CPU master (`fa89956ee`)

Run `cargo test --locked --offline --lib hls::prepare::transcode::tests`
from `ozma-media-parity` with the controller Python environment on `PATH`.
For both signed workers, the compatibility master now matches the Python
CPU package, including the final blank line:

```m3u8
#EXTM3U
#EXT-X-VERSION:6
#EXT-X-STREAM-INF:BANDWIDTH=510400,RESOLUTION=320x240,CODECS="avc1.64000d,mp4a.40.2"
240p/index.m3u8

```

The advertised bandwidth is FFmpeg's 110% of the combined 400,000 bit/s
video and 64,000 bit/s audio targets. It is independent of the measured size
of the synthetic black video. The worker uses libx264 `veryfast`, YUV 4:2:0,
a 432,000 bit/s video cap, an 800,000 bit buffer, four-second forced keyframes
and stereo 48 kHz AAC-LC. Before publication a bounded FFprobe subprocess
checks the actual MPEG-TS dimensions, High profile, level 1.3, all three AVC
sequence parameter set bytes (including compatibility flags) and AAC profile
and format. A mismatch rejects preparation. The master is fixed for this
profile and is written into the private staged package before encoding.

Python independently packages the source via authenticated PlaybackInfo and
probes its own segment. The test checks both controller responses against
the Python files, then compares the worker master and variant byte for byte
with those files after restoring only the verified scoped URL to its relative
child name. The client follows the exact variant and segment links, validates
the delivered streams and decodes both tracks before and after replacement
on the root and `/emby` aliases. Recovery refuses a changed bitrate, AVC tag,
resolution or variant path. The SIGKILL test also checks the recovered bound
package against the Python playlists and probes its segment. Existing digest
pins, 1 MiB package limit, one-block playlists and one-slot segment delivery
remain in force.

This covers the two-second 320×240 source, one 240p rendition, default English
audio, no subtitle burn-in and a single TS segment. It does not generalize to
arbitrary dimensions, encoder versions producing different headers, NVENC
or byte-identical encodes. The separate ten-second test above covers two
compatibility renditions. Native
single-rendition and switching tests retain their own master expectations.

## Jellyfin PlaybackInfo to FFmpeg and HLS (`312759121`)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib jellyfin_playback_info_transcodes_over_tcp
```

Both signed A4 workers start with a mapped `fx-zero` item, a verified
two-second MP4 and no playback session, ticket or package for that offer.
The private test configuration selects this path separately from the older
direct-play fixture. The test logs in over TCP, posts PlaybackInfo at the
root and under `/emby`, disables direct play and advertises HLS/H.264/AAC.
The worker verifies the source, probes it with FFprobe, runs the existing
bounded FFmpeg encoder and publishes a new inspected package. The compatibility
writer issues a four-hour stream ticket and playback session, then the worker
binds the play ID to the new native HLS ID. A second preparation while the
slot is occupied returns 503 without another ticket.

The client checks the absolute `Path` and `StreamUrl` against the configured
loopback origin and relative `DirectStreamUrl`. It follows the returned master,
variant link and segment link with the scoped ticket. Playlist links are
canonical `/Videos/` paths. The test exercises both prefixes by adding `/emby`
to those paths on one pass. It compares the received segment to the published
file and decodes video and audio from the TCP bytes with FFmpeg. Replacement
uses a new ephemeral port; the client reuses the original paths and credentials
on that listener. Reopened rows, package sizes and block digests are checked.

The test withdraws and restores the synthetic ticket, rejects stop by another
login for the same viewer, and withdraws the original grant. The master and
segment then return 404. The issuing login can still stop playback. Stop
returns 204 with provider-read-only progress, marks the session stopped,
detaches the HLS ID and removes the ready row, pins, reservation and package.
As in Python, the ticket row can remain until expiry; the stopped session
prevents its use even after grant restoration. Separate worker exits after
issuance and after stop give 504 before the caller receives a reply. The test
uses private state to identify the unacknowledged session for explicit stop.
Attempt counts, row counts and reopened state check for automatic replay.

**Python comparison and limits.** The actual controller packages the same
source independently using a local path adapter and a separate private index.
The Python copy omits the unrelated worker health-check session to make its
one viewer slot available. The test compares response fields after checking
generated IDs and URLs separately, mismatched user/source errors, incompatible
profiles, both playlists with links normalized, grant denial and stop cleanup.
Both outputs decode. The CPU master comparison above covers the advertised
bitrate and codec tags. Encoded bytes are compared to each runtime's
own file. The native preparation route retains its two-hour and grant-end
caps. Compatibility preparation now uses four hours from reservation and
checks the grant independently. This test covers the fixed 240p single-segment
profile, default audio and empty device fields. General negotiation,
production scheduling and automatic client retries remain unverified. The SIGKILL test
above covers the separate commits in the signed fixtures. The ABI 1.6 duplicate
query and header-only credential differences below still apply. No policy or
ABI change is part of this test.

## Artwork streaming and revocation (`97bafa8cb`)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib artwork_revocation_over_tcp
```

Both signed A4 workers serve native item and collection artwork and Jellyfin
item images at the root and under `/emby`. Real TCP clients compare the
complete SHA-256, EOF, exact length, PNG MIME type, quoted digest ETag and
`private, max-age=3600` against the Python handlers. Jellyfin also sends
`X-Content-Type-Options: nosniff`. Synthetic files include a partial final
block and an 8 MiB padded PNG. The test covers transport, not PNG decoding.

Python reads the complete image before returning a response. The worker
first hashes the file in 16 KiB blocks, retaining at most 512 block digests.
This preserves a 503 before headers for a corrupt file, at the cost of a
second read for delivery. A single block fits in a full response. Longer
responses use a one-slot channel; the producer reserves capacity before
reading each subsequent block from the original descriptor. A slow TCP client
checks that the producer cannot queue the entire 8 MiB image. Disconnect
cancels the producer. Drain stops and joins paused native and Jellyfin
transfers; replacement serves new requests and retains logout state.

Before and after each delivery read the worker checks all four storage
epochs, the current scoped artwork row, private root, descriptor and path
identity. It also verifies the block hash. A private first-block barrier
tests stale rows, a different stored path, changed bytes on the same inode,
a byte-identical replacement inode and each stale epoch. After headers have
gone out, failure truncates the advertised body. Already queued bytes cannot
be recalled. Python does not reauthorize individual response blocks.

**Credentials.** Native access requires the host's named read/admin JWT
decision and the fixture's catalog user binding. Changing that binding stops
the stream. ABI 1.6 gives the worker no bearer token or live JWT revocation
lookup. Revoking the JWT at the host blocks the next request (401), while
the admitted response completes. Jellyfin uses the declared login header
(`X-Emby-Token` or MediaBrowser Authorization). The producer retains the
login hash and rechecks expiry, revocation, viewer existence, library scope
and exact item mapping. Logout interrupts only the affected login; another
login for that viewer completes with its original digest. Playback grants
do not control artwork. The checks use separate store snapshots and cannot
make a cross-store update atomic with a network write.

## Jellyfin images and HLS (`525374d2c`)

Run from `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib jellyfin_assets_match_python_over_tcp
```

Both signed Unix workers serve the two Images templates and the Videos HLS
template at the root and under `/emby`. The A4 edge receives loopback TCP
requests. Python runs the real controller middleware and handlers with a
private copy of the index. The Python runtime issues synthetic logins,
tickets and playback bindings. The worker gets an initial SQLite backup so
the rewritten playlist URLs can be compared byte for byte. The client checks
status, error JSON, successful headers, exact length, SHA-256 and EOF, reading
in 8 KiB chunks. SQLite data versions check for unexpected writes.

* Images use the compatibility login and scoped Jellyfin mapping. A second
  login for the same viewer works; a foreign login or mapping fails. The
  fixture checks default, explicit and query indices, PNG bytes including a
  padded 8 MiB boundary case, MIME type, private cache policy, quoted digest
  ETag and `nosniff`. Missing or stale rows, missing files, escape paths,
  symlinks, short files and same-size corruption are covered. The worker
  verifies the digest before release and checks each delivered block as
  described above. Image visibility survives playback
  grant revocation; it still requires an active login.
* HLS uses only the manifest's query `api_key`. The ticket must match the
  item, active login, user, non-stopped playback session, offer and grant.
  The play session must be bound to the requested HLS session. The worker
  checks the live native session, offer fingerprint, revision and grant.
  Master and variant playlist links use the canonical `/Videos/` prefix
  even through `/emby`, carrying the scoped ticket and `PlaySessionId`.
  The test compares those bodies by digest without printing the URLs.
* The inspected FFmpeg package contains one 240p variant and one multi-block
  MPEG-TS segment. The worker uses the native transfer's private descriptor
  walk, pinned metadata and per-block digests. It reserves channel capacity
  before reading more and rechecks authorization around each 16 KiB read.
  A private rendezvous after block one tests ticket revocation, playback
  stop, grant revocation and a changed segment. Each truncates the stream.
  Same-size first-block corruption is rejected before a successful response.
  Stale storage epochs block both asset families. Replacement exercises live
  and revoked state. The integrity pins and mid-transfer tests are additional
  worker checks; Python does not enforce those digest pins.

**ABI 1.6 blockers:** The host forwards the first nonempty literal `api_key`
and removes all matching query entries. Python reads the last value. With
an invalid then valid ticket Python returns 200 and the worker 401; with a
valid then invalid ticket Python returns 401 and the worker 200. The worker
cannot detect the duplicate after extraction. A valid login header alone
gets 401 from both, but Python reports `A scoped playback ticket is required`
and the worker reports `Authentication required`. The manifest declares no
login header credential for HLS. The fixture does not use undeclared headers
as authentication. These cases have separate assertions; matching them needs
an edge or credential contract decision. No production policy was changed.

**Limits:** This asset test covers existing synthetic sessions and one
allowlisted VOD package. The separate PlaybackInfo test above covers fresh
transcoding. Arbitrary playlists, extra renditions, live devices, TLS and
image decoding remain outside the asset comparison.
Fixture playlists fit one 16 KiB block and assets are capped at 1 MiB for
HLS. Malformed paths outside Python's middleware patterns,
all validation error shapes and concurrent cross-store updates remain outside
the comparison.

## Jellyfin client and session routes (`d58880a91`)

Run from `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib jellyfin_extras_match_python_over_tcp
```

Both signed workers use the A4 split profile and the existing private library
fixture. The [24 manifest operations](route-coverage.md) require a compatibility
token. The test uses loopback TCP with `X-Emby-Token` at the root and
MediaBrowser `Authorization` under `/emby`. Python runs the actual controller
middleware and handlers on independent SQLite copies. Cases cover anonymous
access, two logins for one viewer, another viewer, logout, stale storage epochs
and worker replacement. The native index data version must not change during
requests.

* Display preferences require `usersettings`, the authenticated `userId` and
  a client string of 1–64 characters. NextUp checks the viewer. SyncPlay/List
  and NextUp return empty lists. Studios checks the catalog and optional
  parent view. Ancestors returns a movie or series folder, or an empty list
  for an episode. Collections, Similar, ThemeMedia and Intros check the
  mapping and fresh item before returning the controller's empty results.
* `GET /Sessions` stops sessions idle for more than 12 hours and removes
  stopped sessions older than 30 days for the authenticated viewer. The
  response selects that login's newest 32 playing rows before checking item
  mappings, provider identity, offer and grant. The test compares session IDs,
  order, device fields, item documents, position and pause state, plus stored
  states and the presence of stop timestamps after each case. A deliberately
  overfull synthetic table checks the limit before filtering. Revoking a grant
  hides the session while the catalog item remains accessible.
* BitrateTest compares Python's length and SHA-256 digest of zero bytes,
  `application/octet-stream` and `no-store`. Tests include the 500,000-byte
  default, the 1 and 5,000,000 byte bounds, repeated Size and invalid inputs.
  The worker reserves space in a one-slot channel and rechecks the login and
  storage leases before each block of at most 64 KiB. A private Unix socket
  pauses delivery after block one. Logout or compatibility epoch drift then
  truncates the response. These extra mid-stream checks are worker-specific.
* Capabilities accepts opaque bodies through 65,536 bytes with 204 and rejects
  65,537 bytes with 413. Neither implementation stores capabilities. The
  worker records only an attempt byte. Exiting before a successful reply gives
  the caller 504; the attempt count remains one for that POST across restart.

**Limits:** Empty results qualify the existing controller behavior only.
No live device, SyncPlay coordination, recommendation service, artwork or HLS
transfer is involved. The test uses seeded session rows and the library
fixture's UUID inputs and fixed grant clock. It compares cleanup outcomes,
not exact wall-clock timestamps, races with writers or recovery between
individual cleanup statements. A lost response check covers automatic replay
by the host; a new explicit POST is a new request.

## Jellyfin library reads (`5e01e129c`)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib jellyfin_library_matches_python_over_tcp
```

The signed `media` and `probe` fixtures admit the [24 library GETs](route-coverage.md)
with the existing A4 profile. Both use synthetic account logins and loopback
TCP. The reference runs the Python controller, compatibility middleware and
`MediaIndex` on private copies of the same initial stores. Each case compares
status, JSON and the viewer's persisted compatibility ID mappings. The worker
reads a pinned index transaction and checks storage epochs and login validity
before committing mappings. The test checks the native index data version for
unexpected writes. Neither runtime contacts Jellyfin.

* Both prefixes cover movie and series views, listings, detail and folder
  lookups, Latest, both filter documents, Resume and both UserData paths.
  Listing tests cover counts, adjacent pages across replacement, empty pages,
  invalid bounds, duplicate query keys, prefix search, item types and parent
  selection. Latest returns the selected page; Resume filters that page for
  positive unwatched positions. The filter documents contain empty arrays.
* The fixture uses the compatibility login owner and a second authenticated
  viewer without catalog access. It checks anonymous requests, foreign user
  paths, a foreign mapping for the same item, a different catalog scope,
  missing configuration, stale epochs and logout across replacement. A
  deterministic item ID alone cannot retrieve a row before it is mapped.
* Item documents include selected public metadata, current artwork tags and
  grant-dependent `CanPlay` and `MediaSourceCount`. Both runtimes check movie
  grants at the seeded `fx-a` observation. Revocation removes playability;
  marking the catalog row stale removes the item and its UserData. The test
  checks responses for credentials, raw paths, source references and grant IDs.
* Provider progress uses fresh Jellyfin observations, including tick rounding,
  duration clamping, watched and zero positions, and a changed observation.
  Native playback progress is separate. UserData responses carry
  `X-Ozma-Progress-Mode: provider-read-only` and `Cache-Control: private, no-store`.

**Limits:** Python supplies UUIDv5 view and item IDs as private fixture inputs;
the worker independently persists and resolves mappings. UUID generation is
therefore outside this comparison. The movie fixture uses TMDB identities;
a separate small series/episode scope exercises listing and metadata fallback
without delivery offers. Coverage excludes mixed providers, full Unicode
normalization, arbitrary metadata and overrides, catalogs above 1,000 rows,
multi-cursor changes, concurrent revocation during commit and atomicity across
the two SQLite stores. The test validates artwork tags without fetching images.

## Jellyfin discovery and connections (`c34dd29af`)

From `ozma-media-parity` with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib jellyfin_connections_match_python_over_tcp
```

Both signed workers exercise all [21 connection operations](route-coverage.md)
over loopback TCP using the A4 profile. The Python reference runs `build_app`
with enabled auth, `UserManager`, `JellyfinCompatibilityRuntime` and a copy
of the freshly seeded SQLite database. The two runtimes share the initial
server ID and PyNaCl-generated synthetic Argon2id account records. They use
separate writable files. The worker authenticates with `ozma_controller_auth`
`UserStore` off the async runtime and issues logins through `FixtureWriter`
on the marked compatibility store. No live credentials or Jellyfin service
are involved.

* Public discovery checks the server document, branding, disabled Quick
  Connect and empty public user lists, including the lowercase alias. The
  static `/Users/Me` and `/Users/Public` routes coexist with the ID template.
  Only the four explicit login spellings receive additional permission for
  unauthenticated writes. The eight protected GETs declare `jellyfin_token`
  with `X-Emby-Token` before MediaBrowser `Authorization`. An invalid first
  token does not fall back to a second token. Dashboard bearer credentials
  and query `api_key` do not authorize these reads.
* The test compares JSON and status for both login body spellings, device
  metadata truncation, bad credentials, owner and member policies, same-user
  and foreign UUID lookups, server info, endpoint, logout and token expiry.
  Each successful login has its own random token. Before removing that field
  for comparison, the test checks the token's shape, uniqueness, SHA-256
  lookup, user and 12-hour expiry. The worker adds `Cache-Control: no-store`.
  The 64-token limit produces 429 and `Retry-After: 60`.
* The parent compares token owners, revocation flags and which users have
  recorded `last_seen`. It reopens both runtimes, checks that logout affects
  only the selected login, and exercises both logout aliases. A stale epoch
  in any store blocks login. In a separate case the worker exits after token
  commit but before replying: the host returns 504, and the attempt count and
  durable rows show a single issuance across replacement. The unrecovered
  token occupies a slot until cleanup. Explicit client retries are separate
  requests and can create additional tokens.

**Limits:** Python validation errors can include rejected input. For malformed
login objects the test compares 422 and persistence effects, and requires a
generic worker error without input. Response checks exclude private profile
fields, hashes, passwords and unrelated tokens. Undeclared query parameters
and custom headers can reach the worker as ordinary input; ignoring them
does not establish transport-level redaction. Only the exercised header
formats, UUIDs and synthetic roles are qualified. The default server name,
serial requests, private files and local HTTP do not cover deployment TLS,
concurrent account changes, or atomicity between `last_seen` and token commit.

## Jellyfin direct streams

Run `cargo test --locked --offline --lib direct_stream_aliases` to exercise
`GET /Videos/{item_id}/stream` and `GET /emby/Videos/{item_id}/stream`.
The signed Unix probe copies both credential routes from the media manifest.
The Host permits credential forwarding for those two GET routes, six asset GETs, 46 library
and client GETs, eight protected connection GETs, both capabilities POSTs
and ten PlaybackInfo, Logout and Playing POST routes. The Jellyfin tests
use the controller split router's A4 error profile: the legacy profile applies
a controller JWT check before dispatch. Jellyfin authentication belongs to the
worker. The other tests continue to use the legacy profile.

The parent uses `FixtureWriter` on the marked private compatibility SQLite
database to issue synthetic Alice and Bob logins and tickets. The worker
receives credentials through the ABI 1.6 context in manifest order: query
`api_key`, `X-Emby-Token`, then `Authorization: MediaBrowser`. It checks that
the first credential matches the ordered list and that the raw `api_key`, login
headers, cookie and spoofed carrier are absent. The client checks responses
for leaked credentials. Each request uses one TCP connection and no retries.
A private dispatch log contains only an alias byte and a credential-source
mask per attempt, including denials; retired routes must add no entry.

`DirectStream::begin` reads the leased compatibility mapping and verifies the
catalog item, evidence, grant and source digest. Its fixed `catalog.sqlite`
fixture path is a private symlink to the leased `index/native.sqlite`. The
worker checks the resolved target and all four grants before and after each
read. Both aliases return 206 with exactly `56789a` for `bytes=5-10` on the
16-byte sample. The test covers invalid-ticket fallback, foreign tickets and
logins, a revoked pinned grant, ticket and login revocation, a stale compatibility
epoch, same-size source replacement and access after generation retirement.

### Multi-block Jellyfin ranges

Run `cargo test --locked --offline --lib large_direct_stream` for the large
fixture. FFmpeg creates an 18-second synthetic H.264 MP4 between 6 and 16 MiB
before the controller records the path and content digests. Other fixtures
keep the 16-byte sample. Both sizes use `ResponseBody::Stream` through the
signed Unix worker. The worker reserves space in a one-block channel before
each `Transfer::next_block` call. Each read checks the original source and
credential/catalog binding. The worker verifies all four storage grants on
both sides of the read. The Host window is two frames.

The canonical route runs on generation 1 and `/emby` on generation 2. For
each alias the TCP client requests an unaligned range starting at byte 37
and excluding the last 17 bytes. It verifies the 206 headers, ETag and every
byte. With a 32 KiB receive buffer the client pauses reads for 250 ms. A
fixture-only block count must show that the producer has started and has
yet to enqueue the complete range. The client then consumes 8 KiB at a time.

Separate requests hold the worker at a private Unix socket after the first
64 KiB block. Once the client has received that block, the test revokes the
catalog grant or the ticket. The response ends short of its declared length
without another byte. Fresh requests return 403 and 401 respectively. The
last request remains paused during retirement: the worker signals and joins
the producer, the client observes truncation, and the retired route returns
503. The dispatch log checks for retries on both aliases. The rendezvous
controls the boundary; already queued bytes cannot be recalled. No external
Jellyfin server or production registration is involved.

## Worker-issued Jellyfin tickets and logout

Run `cargo test --locked --offline --lib direct::mutations` for the TCP
tests. The signed fixtures' local Host policies allow the canonical and `/emby`
aliases of `POST /Items/{item_id}/PlaybackInfo` and `POST /Sessions/Logout`
to use worker authentication on writes. The parent issues disposable login
tokens. The Unix child authenticates the first ordered ABI credential against
the leased SQLite token hash, expiry, revocation and bound user. It rejects
anonymous requests, a different login, and a conflicting `UserId`.

PlaybackInfo checks the selected grant and `DirectStream::begin` verifies the
item and source while an immediate index transaction excludes grant changes.
`FixtureWriter` issues a ticket and creates a playback session. The only
response carrying the ticket is the private, no-store `DirectStreamUrl`.
The client follows each returned URL unchanged for a six-byte range. Logout
returns 204, revokes the login, deletes its tickets and stops its sessions.
Both URLs return 401 immediately and after a new generation opens the stores.
The tests check that stale storage evidence prevents issuance and logout,
and that a revoked catalog grant blocks issuance.

A separate test exits the child after committed PlaybackInfo and Logout
operations, before replying. Both calls return 504. Reopened row counts and
a log of operation, alias and credential-source mask verify one dispatch per
request across three generations. Logout cleans up the unacknowledged ticket.

This direct-only subset accepts `UserId` and `MediaSourceId` and the fixture's
two header forms. It does not implement login, device profile negotiation,
media probing or transcoding. Storage checks precede each writer call. Ticket
and session creation share one immediate SQLite transaction. The lost-response
test injects failure after that commit. The [crash matrix](jellyfin-reads.md)
also kills the writer before commit and verifies neither row survives.

## Jellyfin Playing events across worker replacement

`playing_events_follow_the_playback_info_owner_across_handoff` exercises
`POST /Sessions/Playing`, `/Sessions/Playing/Progress` and
`/Sessions/Playing/Stopped` with and without the `/emby` prefix. The test
uses the actual `PlaySessionId` from each atomic PlaybackInfo response. It
starts two sessions, retires the worker and reports progress through the
opposite aliases on the replacement. Reopened compatibility rows verify
the position, pause flag, state and stop timestamp. Successful calls return
204 with `X-Ozma-Progress-Mode: provider-read-only`. The media progress rows
remain unchanged, and the dispatch log checks one attempt per request.

The worker checks the active login, session ID, token hash, viewer, item and
storage grants. Another viewer or another valid login for the same viewer
gets 404. Expired and logged-out credentials get 401. A stale compatibility
epoch returns 503. Playing and Progress also require the mapped provider item
and the session's original offer and grant under an immediate index transaction.
Replacing the grant for the same offer returns 403 on both routes. The owning
login can still stop the session after replacement. A repeated stop or an
attempt to resume the stopped row after grant restoration returns 409.

The worker passes events to `FixtureWriter::playback_event` using the existing
`SessionEvent` variants. This direct-play fixture has no attached HLS package
to reclaim and performs no provider writeback.

## Explicit Jellyfin stop with an attached HLS package

Run `cargo test --locked --offline --lib attached_stop_recovers`. The test
sends authenticated `POST /Sessions/Playing/Stopped` and
`POST /emby/Sessions/Playing/Stopped` over TCP through the signed Unix Host.
It exercises each alias with both a successful reply and a lost reply. The
parent seeds three attached FFmpeg sessions in the shared stores. No clock
socket is present. The `edge` viewer owns these sessions; Alice's direct
PlaybackInfo session continues to use the direct event writer.

The worker derives the viewer from the active login and checks the token
hash, session and item together. Invalid credentials get 401. Another viewer,
a second login for the same viewer, or the wrong item gets 404. Each stale
storage epoch independently yields 503. Replacing the grant blocks Progress
with 403 while the owning login can still stop. `HlsFixture::stop` records
the stop, detaches the package and queues cleanup in the compatibility
transaction. It retires the index row and removes the verified package before
returning 204. A repeated stop returns 409.

For the second package the child exits after the index commit and before
unlink. The client gets 504. The test checks the pending row and intact
segment, then starts a replacement. During Serve, after lease verification,
`HlsFixture::recover` finishes pending explicit stops independently of expiry.
The dispatch log confirms no replay. The sibling's playlist and segment
remain readable on disk, and its login can report progress after grant
restoration. The unrelated authenticated HLS route and original direct range
URL also remain readable over TCP across recovery.

## Compatibility FFmpeg expiry in the Unix worker

Run `cargo test --locked --offline --lib leased_ffmpeg_schedule`. The parent
uses `schedule.py` to publish three synthetic FFmpeg VOD packages directly
under the leased `hls/` directory alongside the existing delivery package.
Their index rows, inventories and schedule share `index/native.sqlite` with
the direct-play catalog. `FixtureWriter` creates disposable logins and sessions
in `compat/compat.sqlite`. The parent binds the packages and revokes the login
for the two due sessions. The later session belongs to a separate login.

The test-only `HlsFixture::open_worker` uses fixed names relative to the
worker's private working directory. It opens the index directly, bypassing the
direct reader's catalog symlink, and requires matching run and viewer markers
in both databases. Standalone `HlsFixture::open` keeps its original layout.

Only this test provides a launcher clock socket. On Serve the worker opens
the fixture with its synthetic run ID and viewer. The clock accepts UTC
seconds only. No HTTP route, package ID or configurable root controls cleanup.
Before each `expiry_tick` the worker verifies the current generation's index,
registry, compatibility and HLS leases. Drain or Unregister cancels the clock
wait and joins the task alongside stream producers. A synchronous tick already
in progress finishes before the join; the lease check occurs at tick entry.

Generation 1 checks the instant before expiry and refuses a due tick with
each epoch independently stale. Removing the first live compatibility binding
also prevents expiry and rolls back the schedule update. After the parent
restores the binding, the worker exits after committing index deletion
and before unlink. Generation 2 refuses recovery with the old HLS epoch, then
finishes that pending deletion at the same injected time. A clean retirement
and restart preserve `next_tick`: generation 3 skips the repeated timestamp
and removes the second due package one second later. The test checks the
durable schedule and package rows, shutdown acknowledgments, and unchanged
segment bytes for the later expiry. Across all three generations the client
reads the unrelated authenticated HLS playlists and segment and requests
bytes 5–10 with the original PlaybackInfo ticket. The retired route returns
503. Both direct aliases serve 206 on the final generation. Reopened rows
confirm that the direct session and all three compatibility attachments remain.

## Authenticated HLS delivery

`leased_hls_delivery_across_retirement` copies the media manifest's read-scoped
`GET /api/v1/media/hls/{session_id}/{asset_path:path}` route into the signed
Unix probe. The TCP client compares the master playlist, 240p variant playlist
and MPEG-TS segment byte for byte with the leased package. It also checks MIME
type, content length, `Cache-Control: private, no-store` and `nosniff`.

The edge rejects anonymous and write-only requests. The worker requires the
bound viewer's JWT identity and checks the ready session, expiry, package path,
original offer payload, catalog revision and exact playback grant. It walks
the three allowed asset paths from the verified `hls-packages` grant using
directory descriptors and `O_NOFOLLOW`. Each 16 KiB block (including a shorter
final block) must match its SHA-256 digest from private fixture setup. The
worker checks file identity, authorization and all four storage grants before
and after each read. The worker checks that the JWT header, cookie and forged
carrier were stripped. The client checks for credentials in headers and bytes.

The retired generation returns 503. The replacement serves the same package
with the original viewer JWT. Restoring the previous HLS epoch causes 503;
revoking the grant causes 404 on all three assets. The test also denies a
different viewer, an expired session, unexpected paths and a same-length
segment substitution. Repairing the fixture restores delivery.

FFmpeg generates a TS segment spanning at least five blocks. Playlists fit in
one block. The segment uses `ResponseBody::Stream` across the actual Unix
transport with a one-block producer channel and a two-frame Host window.
The producer reserves capacity before reading the next block. The first block
is checked before returning 200. The client buffers the complete success case
for byte comparison; the worker never loads the entire segment.

`revoke_and_disconnect_after_first_block` uses a private Unix socket to hold
the producer until the TCP client has received exactly the first block. After
grant revocation the stream ends short of its declared length with no second
block, and a new GET returns 404. The test separately disconnects the TCP
consumer, checks that the producer finishes within the deadline and verifies a
fresh transfer. The short segment may fit in transport buffers before TCP
detects the disconnect. A separate channel test drops the response
receiver while the producer is backpressured and checks that no further read
occurs. During retirement the worker explicitly signals and joins its producers
before returning from drain. The test requires a shutdown acknowledgement over
the private socket and a truncated TCP response, followed by a 503 on the old
generation.

The fixture caps segments at 1 MiB. Range requests, arbitrary packages and
source provenance remain outside this test. Production registration is unchanged.

## Synchronous HLS preparation with controller JWTs (`7b95e43a2`)

Run from `ozma-media-parity` with the controller's Python environment on PATH:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib synchronous_hls_post_over_unix
```

Without `private/experimental-hls-cookie`, the signed Unix probe accepts
the manifest's write-scoped `POST /api/v1/media/offers/{offer_id}/hls`
for `offer:fixture:fx-zero`. It uses a controller JWT and needs no ticket
authority. The private Python fixture generates a two-second MP4 with video
and audio, records the content and path hashes in the disposable offer and
leaves package creation to the worker. The worker accepts empty options or
explicit audio and subtitle indices. It rejects malformed options,
caller-supplied paths and unsupported selections. The request body limit is
1 KiB. Async jobs, arbitrary tracks and additional ladders are outside this
synchronous test.

The worker admits one encoder at a time (409 on contention). It feeds a
verified snapshot of at most 1 MiB to `/usr/bin/ffmpeg` through stdin. A
15-second deadline bounds encoding. The private staging directory holds
one 240p variant, with a per-file size limit and a 1 MiB total publication
limit. No database transaction spans encoding. Before publication the
worker rechecks the source, offer, grant and lease evidence, then inserts
the ready session and fixture-only block digests in one SQLite transaction.
The complete directory is renamed before commit. GET needs committed pins
and live authorization, so it cannot serve the package halfway through.
The test forces rollback after rename and verifies removal of the directory,
session and pins. The publication reservation below covers worker loss at
the rename and commit boundaries.

The first successful POST returns 201. Python loads the actual session via
`MediaIndex`, inspects the package and compares `hls_session_payload` with
the entire response. Exact reuse returns 200 with the same payload and
directory across replacement. The TCP client checks both playlists and the
segment against the published files and decodes the returned audio and video
with FFmpeg. Reads require a read-scoped controller JWT. No response issues
an HLS ticket. The test also covers source mutation, grant withdrawal and
lease drift. A private socket holds the encoder before input during drain;
the worker kills and reaps it, cleans staging and joins the task. This tests
worker cancellation, not immediate cancellation on a client disconnect.

## Asynchronous HLS preparation (`c2223dfcd`)

From `ozma-media-parity`, using the same Python and FFmpeg environment:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib prepare::tests::asynchronous
```

`Prefer: respond-async` on the authenticated HLS POST selects a job owned
by the signed four-store worker. The fixture recognizes comma-separated,
case-insensitive preferences with parameters. Without that preference the
synchronous path remains available. Both use the same bounded FFmpeg work,
lease checks, source verification, publication reservation and ready reuse.
The job table retains no request, cookie or bearer. It is local to one
generation, with one bound viewer, one synthetic offer and fixed storage
roots. The exact grant, offer fingerprint and requested audio and subtitle
indices distinguish submissions. Pending and live ready matches reuse the
same job ID. The test limits admission to one active preparation shared with
synchronous POST and four retained jobs, with 30-minute expiry checked on
access. The 15-second encoder limit is shorter than the job lifetime.

| Request or result | TCP response |
| --- | --- |
| Accepted or deduplicated POST | 202, `job_id`, `status_url`, matching `Location`, `Cache-Control: no-store` |
| Active or retained capacity exhausted | 429, `Retry-After: 5` |
| Read-scoped GET `/api/v1/media/hls-jobs/{job_id}` while pending | 202, `job_id`, `status: pending`, `Retry-After: 2` |
| Ready GET | 200 with the Python-checked session payload |
| Missing job or inactive grant | 404; a different viewer receives 403 |
| Failed preparation | Failure status, `job_id`, `status: failed` and sanitized `detail` |
| Closed ready session | 410 on the old status URL |

The production manifest has no HLS job routes. The signed probe adds the
Python status GET and a **fixture-only** write-scoped DELETE at the job URL.
Python has no public job-cancel endpoint. The extension serializes cancellation
with publication, waits for encoder reaping and cleanup, then returns 204;
polling reports 503 with `HLS preparation was cancelled`. A published job
returns 409 on cancellation. To close its session, the test uses the existing
manifest DELETE `/api/v1/media/hls/{session_id}`. Only the synthetic prepared
package can enter the durable cleanup path. All job status payloads for
pending, ready and failed work use `Cache-Control: no-store`.

The tests disconnect a TCP client before its 202 reply and verify that an
explicit resubmission finds the original job. They also lose the worker after
cancellation and before a ready status reply. Both interrupted requests return
504 under the A4 profile. Dispatch counters check for automatic effect replay.
Shutdown joins the encoder and clears job state. Old status URLs return 404
after replacement, while a committed session is immediately playable with
the original viewer JWT. A new job explicitly requesting stream 1 can reuse
that same session.

## Offer track discovery (`03c5c9c5f`)

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib offer_tracks_over_unix
```

Both signed worker manifests clone the read-scoped
`GET /api/v1/media/offers/{offer_id}/tracks` route. The TCP test compares
the complete response with the Python controller's TestClient on the same
private MP4 and fixture index. The Python adapter resolves only this test
source. The worker accepts `offer:fixture:fx-zero` with literal or encoded
colons and a controller JWT for the bound viewer. The test checks missing
credentials (401), a different viewer and a write-only token (403).

Discovery shares preparation's authorized source snapshot, including path
and content hashes, private regular-file checks and the 1 MiB input limit.
One FFprobe at a time reads that snapshot over stdin with a five-second
deadline and a 32 KiB JSON limit. The worker reopens the source and checks
the leases, pinned index, exact grant, offer and file identity again before
returning the projection. No SQLite transaction spans the subprocess.
Missing or revoked offers return 404. Source errors and invalid probe data
return 404 with `Verified media tracks are unavailable`. Storage failures
and probe contention return 503. Tests include stale epochs, missing files,
symlinks, incorrect evidence, a digest-matched invalid MP4, byte-identical
replacement and revocation while the response is pending.

The supported inventory is the synthetic SDR H.264 MP4, two AAC-LC streams
and one Spanish `mov_text` subtitle. The test uses discovered stream 1 for
synchronous preparation, reuses it after replacement, and submits discovered
streams 2 and 3 asynchronously. Decoding authenticated segments checks the
selected tones and burned cue. General provider resolution and other codec
profiles remain outside this fixture.

## HLS track selection (`231608675`)

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib selected_hls_tracks_across_replacement
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib nullable_ready_lookup_matches_python_across_replacement
```

The disposable MP4 contains black SDR video (global stream 0), English
440 Hz audio (1), French 880 Hz audio (2) and Spanish `mov_text` (3).
The controller's `probe_local_file` checks the inventory and
`hls_subtitle_burn_in_support` must permit the cue on this source. The
worker maps the chosen audio by global index. For subtitle 3 it uses
subtitle ordinal 0 in FFmpeg's `subtitles` filter, with a private copy of
the verified bytes removed before package inspection. No caller supplies
a filter, filename or stream specifier.

Both POST modes accept only `audio_stream_index` and `subtitle_stream_index`,
each absent, null or an integer from 0 through 100000. Malformed options
return 422 immediately. A valid integer naming an unavailable or wrong-kind
stream produces the controller's track-specific 422 during preparation:
directly for synchronous POST, or on the failed job after async acceptance.
The async key keeps omitted/null audio distinct from explicit stream 1.
The worker passes the nullable requested indices to SQLite, matching Python's
`MediaIndex.find_reusable_hls_session`. Omitted and null audio both look up
SQL NULL. Encoding resolves default audio to stream 1 and stores 1, so a new
default request misses that row. Explicit stream 1 can reuse it. When several
rows match, the newest live session wins, with descending session ID as the
tie-breaker. The test compares Python's actual lookup on the fixture database
with TCP results before and after worker replacement. In the same generation,
omitted and null requests still share a live async job without another SQLite
reuse lookup. The fixture allows two prepared packages alongside the unrelated
health-check package.

The test compares session JSON with Python's inspected payload. It decodes
authenticated segment GETs to PCM and counts positive zero crossings over
one second. Grayscale frames must show bright glyphs during the timed cue
only when subtitles were selected. Distinct audio and subtitle selections
retain separate jobs and packages. Both versions of the French track remain
playable and reusable after replacement. A foreign viewer receives 403;
editing session indices without changing the published pins denies GET.
This covers the fixed synthetic inventory and text burn-in only.

## HLS rendition switching over the signed Unix worker (`e4711a484`)

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib dual_hls_over_unix
```

The private Python fixture makes a ten-second 640×360 SDR MP4 with the same
two tones and Spanish text cues spanning 3.4–4.6 and 7.4–8.6 seconds.
It independently runs `package_hls_vod` with
`maximum_variants=2` outside the leased package tree. Only the verified offer
dimensions select the worker profile. The original 320×240 fixture continues
to exercise the single-rendition path and its crash tests.

The worker burns any selected cue before splitting the video. One CPU FFmpeg
process scales both outputs, using the controller's libx264 settings, a
four-second keyframe schedule and stereo 48 kHz AAC from the selected stream.

| Variant | Dimensions | Video bit/s | Audio bit/s |
| --- | --- | ---: | ---: |
| 360p | 640×360 | 800000 | 96000 |
| 240p | 426×240 | 400000 | 64000 |

The worker drains two bounded pipes concurrently (stdout and fd 2 with
diagnostics disabled). Each FFmpeg HLS muxer appends its single-file VOD
playlist to the MPEG-TS bytes. The worker requires three contiguous,
packet-aligned byte ranges covering the complete stream, with durations
4, 4 and 2 seconds. It publishes those ranges as separately pinned files
under fixed names. The TCP test compares the master and both variant
playlists byte for byte with Python and checks the complete session payload.
This qualification is limited to the fixed ten-second profile.

Authenticated requests switch 240p → 360p → 240p and the reverse across
the two cuts. FFprobe checks each segment's first video keyframe, dimensions,
codecs and presentation timestamps. On the 90 kHz clock, video advances
3000 ticks per frame and AAC advances 1920 ticks per packet, including at
both switches. Opposite paths must have identical timelines across worker
replacement. One switch fetches the first segment before retirement and the
remaining two from the replacement before any new POST. Each response is
demuxed separately because transport counters belong to each rendition.
One H.264 decoder then processes the switched elementary stream through both
resolution changes. Independent video decodes check all 300 frames against Python's
rendered cue visibility and source timing within one frame. Decoded mono PCM
must contain 1024 samples per AAC packet, with the selected 440 or 880 Hz
tone and no silent 10 ms window around either switch.

The reservation includes both directories, nine files and separate expected
segment bytes. The 1 MiB publication limit applies to the entire package.
Real worker kills between segment writes, after rename and after commit
exercise cleanup, refused recovery on a changed 360p segment, durable reuse
and dispatch counts. Playback checks path-specific block pins. A substituted
directory or swapped segment fails on the affected path while the other
rendition remains readable. Whole-package reuse checks both renditions. The
test also covers missing pins, viewer isolation, unlisted paths, async job
reuse and closing one selection while the other stays playable.

## Initial HLS staging before FFmpeg (`923356cc9`)

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib initial_staging_sigkill_and_errors
```

The signed worker checks that neither the random staging path nor the final
path exists and that no session or pins claim them. Before `mkdir` it commits
an exclusive intent in the singleton SQLite reservation. The intent binds the
session ID, generation, viewer and offer. Each update must match the previous
record and pass the lease checks. The worker creates each private directory
exclusively and records its device and inode before adding children.

The initial playlists, empty segment and optional subtitle source copy start
as unnamed Linux `O_TMPFILE` files. The worker records each inode and expected
block hashes before `linkat` gives it a name via `/proc/self/fd`. A collision
cannot overwrite the existing entry. A crash or write failure before linking
lets the kernel discard the unnamed file. The worker checks the complete
inventory before advancing the reservation to encoding. This fixture requires
procfs and a filesystem supporting linkable `O_TMPFILE` files.

The TCP test kills the actual worker after intent, after `mkdir` on both sides
of the identity commit, before linking the first file, after linking it, and
with staging complete. Each lost POST returns 504 without replay. Replacement
clears an empty intent or removes only verified entries. **A directory created
before its identity commit requires manual repair:** even an empty directory
at the expected name blocks startup. The test also checks stale epochs, a
symlink, an inode substitution, changed bytes, ordinary initialization errors
and real directory and file collisions. Failed verification preserves the
reservation. The unrelated playable package and unreserved sibling survive.

## SIGKILL during active HLS encoding (`7fdd2b8bf`)

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib sigkill_during_active_hls_encoding
```

Before spawning FFmpeg, the worker finishes recording the private
stage, variant directory, fixed playlists, empty segment and optional verified
subtitle source copy. It records their device and inode numbers and hashes
the existing file contents. The two-second fixture uses a single MPEG-TS
segment. FFmpeg writes to stdout through a bounded pipe; only the worker
writes staged output. The child arms Linux `PR_SET_PDEATHSIG` with `SIGKILL`
and checks its parent again before exec to cover loss during startup.

The worker records the first 188-byte packet in SQLite before writing it,
then records the complete bounded output before appending the rest. This
temporary copy lets recovery check even a short write against an exact prefix
on the reserved inode. Publication requires the complete bytes. Inspection
replaces the encoding record with the final package identities and hashes.
Stale leases leave the reservation and files for an authorized replacement.

The test submits a captioned async job over TCP and pauses the worker after
the first packet. It stops the live FFmpeg process via a Linux pidfd, kills
the worker and checks the same pidfd for exit without resuming the encoder.
The partial segment stays unchanged. A stale epoch, unexpected entry,
byte-identical replacement inode or changed packet blocks cleanup. After
repair, startup removes the owned stage and reservation. The unrelated ready
package and unreserved stage survive. Both the old job and session return 404.
The dispatch count stays at one until a new explicit POST produces a new job
and playable session.

## HLS publication recovery after SIGKILL (`68f719b05`)

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib hls_publication_sigkill_across_unix_replacement
```

After inspection, the worker updates the singleton reservation in the private
fixture index with SQLite `synchronous=FULL`. It records the generation,
offer, viewer scope, random session ID, directory and file device/inode
identities and per-block SHA-256 digests. The worker renames the staged
directory without replacing an existing destination. The ready session,
block pins and deletion of the reservation commit together.

During Serve, before accepting requests, the replacement verifies all four
storage leases and the pinned index. Recovery derives just the staging and
final paths from the validated ID. It refuses ambiguous locations, an existing
session or pins, unexpected entries, links, changed identities or mismatched
bytes. It checks the entire remaining package before deleting anything,
then rechecks leases and identity at each removal. Only the recorded package files,
the reserved subtitle copy during encoding and their empty directories can
be removed. Missing entries allow cleanup to
resume after interruption. No directory scan selects other sessions for
deletion. The reservation remains until cleanup succeeds.

Private Unix rendezvous let the parent check the child PID and send SIGKILL
after rename before commit and after commit before reply. Both POSTs return
504 under the A4 error profile. A dispatch counter checks that neither is
replayed. In the first case, drift in any of the four epochs, an unexpected file, a copied
file with identical bytes and a mutation on the original inode each prevent
recovery. After repair, only the uncommitted package disappears. In the
second case, authenticated GET retrieves both playlists and decodable media
before any further POST. An explicit POST returns 200 with the same session,
directory inode and Python-verified payload. The original unrelated ready
session and an unreserved staging directory survive.

This test covers process death with exclusive private storage. It does not
simulate power loss or concurrent external filesystem writers. Recovery
deliberately leaves unreserved paths alone.

## Opt-in HLS session tickets in the four-store fixture (`3c2224de9`)

Run from `ozma-media-parity`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib hls_ticket_across_unix_replacement
```

The signed `media` fixture uses the manifest's write-scoped
`POST /api/v1/media/offers/{offer_id}/hls` to reuse a ready package. Two
canonical encoded offer paths select separate sessions with independent
grants and private copies of the inspected VOD assets. The worker requires
the bound viewer's controller JWT and rechecks the four leases and live
authorization around signing. The existing disposable media `JwtKeyRing`
signs a five-minute read ticket with a fixture-specific `ozma-media-hls`
audience. The response JSON contains the session ID and master URL.

The production Host permits media `Set-Cookie` only on the content-ticket
route. A test-only adapter consumes a private worker response header,
verifies its signature with `ozma_controller_auth::jwt::verify`, matches the
session and offer to the original POST, and emits one host-only
`ozma_media_hls` cookie with `Path=/api/v1/media/hls/{session_id}/`,
`Max-Age=300`, `Secure`, `HttpOnly` and `SameSite=Strict`. It strips the
private header on ingress and egress. The TCP client manually supplies
cookies on loopback. This exercises fixture issuance and consumption;
production cookie policy, browser storage, packaging and job creation are
outside this test. The launcher must create `private/experimental-hls-cookie`
to enable issuance and acceptance. Removing it before the third generation
disables both without changing the signing authority or grant. The test checks
that the renewed cookie fails, JWT reads succeed and the private header is
still stripped.

On GET a valid controller JWT takes precedence, including an unauthorized
viewer or insufficient scope. Otherwise the edge accepts a single verified
ticket only for the exact session and its three allowed asset paths. The
worker receives the viewer and an opaque session digest through authenticated
context. It recomputes that digest from the live scope, session, offer,
fingerprint, revision and grant around each read. Raw credentials never enter
the worker on these requests.

The test compares both playlists and the streamed segment byte for byte
before and after replacement. It checks sibling replay, malformed paths,
duplicate cookies, bearer misuse, expired tickets, wrong audience and stale
signed bindings. Expiring or revoking one grant denies issuance and all three
asset reads while the other session continues to play.

## Playback owner sessions across the same handoff

The Unix test adds two write-scoped POST routes to the probe only:
`/api/v1/media/playback/open` and `/api/v1/media/playback/event`. The parent
reads the first acquisition trace from `scripts/playback_write_fixture.py`,
copies its marked synthetic backup into the private registry directory, and
lets Python remove the originals. The child uses `playback_writer::Writer`
with the fixture's 10-second TTL and capacity four. The JWT maps Alice to
`local` and Bob to `viewer:bob`. They can use the same owner and offer IDs
without sharing a lease. Alice's `alternate` offer has two live grants;
selection follows grant ID order even when insertion order is reversed.

Open authorizes the requested offer. GET and event look up the session by
scope, user and session ID in the marked registry before loading the live
catalog. The worker compares all eight persisted offer fields and the selected
grant ID. An immediate index transaction excludes concurrent catalog changes
through the registry operation. The databases have separate commits.

Run `cargo test --locked --offline --lib playback::bindings` for the TCP
cases. An unavailable offer returns 404. A new live revision or a different
selected grant returns 409. Following `controller/api.py`, definitive denials
attempt to invalidate the exact lease. GET uses the stored generation; event
also requires the supplied generation and token digest to match. A conflicting
open reauthorizes the active owner's own offer, retaining a valid owner or
retrying acquisition after definitive denial (three attempts maximum).

Malformed authorization data or incomplete binding fields return 503 and
preserve the lease. A rollback-journal reader blocks registry commits to test
failed acquisition, event and invalidation. The original definitive denial
survives failed invalidation. Reopened rows verify the generation, active
owner and event sequence before the client explicitly retries.

The strict playback parsers accept only wire fields. The verified JWT supplies
the user ID. Anonymous, read-only and forged-principal opens fail. The test also
checks rejection of a corrupt registry epoch and a missing application marker
before acquisition. Alice acquires the second owner,
reports `playing` and gets a conflict on a duplicate open. Success responses
require `Cache-Control: no-store`. The test uses the Rust-issued token and checks
its stored digest, comparing the other session fields against Python by generation.

The storage generation changes when the progress worker exits. The playback
session remains valid within the same synthetic boot and TTL. Bob cannot use
Alice's session. A wrong token, stale session generation and duplicate sequence
leave the row unchanged. Alice closes the session, reacquires the owner with a
new token and generation, and the retired session's command fails. The old
token also fails against the new session; the new token starts playback. This selected
trace skips unrelated Python capacity operations, so the closed row remains
present and returns 409 rather than the full trace's post-eviction 404.

After each process exits and all four storage leases retire, Python backs up the
stopped registry to a fresh temporary database. `SqlitePlaybackOwnerRegistry`
reads the active Rust session, checks its generation and grant, and compares
all eight ordered binding fields to the corresponding media index payload.
The parent supplies the active synthetic lease through a private pipe. On the
backup, Python pauses the session, rejects a duplicate sequence with 409 and
closes the session. The worker database remains unchanged.

## Lost playback replies

Two independent tests use fresh copies of all four stores and the same Host,
loopback router, boot checks and live offer authorization as the progress test.
Run just these tests with:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib progress_write_test::dispatch::unix::playback::recovery
```

Each test selects a single POST path through a private fault file. After the
registry writer commits successfully, the child exits with code 73 before the
handler returns a response. The caller sees 504. The parent reaps the child,
fences the old generation, verifies all four leases were released and starts a
fresh Host at epoch 2. A separate append-only file records one byte per open
or event attempt, including rejected commands. The tests check this count
before and after restart and again after graceful shutdown. This detects even
a replay that would have returned a conflict without changing SQLite.

* **Lost acquisition:** the caller has no lease token. The reopened registry
  contains one new `opening` session at generation 2. A fresh open just before
  its ten-second deadline returns 409. At the deadline a new open succeeds at
  generation 3, leaving the unknown session expired, invalidated and inactive.
  The new token cannot operate the old session. Python verifies the replacement
  after it starts playing.
* **Lost event:** the caller already knows the session and token. Python reads
  the committed `playing` state on a backup after the crash. Before sending any
  further command, the test reopens the worker registry and reads the active
  viewer's session generation, state and sequence. An intentional duplicate
  returns 409 with unchanged rows. The next command closes the session at the
  observed sequence plus one. After reacquisition the old credential cannot
  advance the closed session. Python verifies the new active session too.

The client obtains the observed sequence from an authenticated loopback
`GET /api/v1/media/playback?session_id=…` through the replacement Unix worker.
Independent SQLite and Python checks verify the result. The test route accepts
only a single URL-safe ID, rejects another viewer and duplicate query fields,
and exposes neither the token nor its digest. An opening session reports
sequence zero. A revoked grant denies reads as well as writes. Restoring it
does not reactivate an invalidated session.

The disposable directory and sequential process ownership are test controls.
Concurrent failover and exactly-once delivery remain untested. No production
route or shadow worker is started or modified.
