# Authenticated progress POST dispatch

Run from `ozma-media-parity` on Unix with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib progress_write_test::dispatch
```

The library tests copy `media.progress.write` from `capabilities/media/manifest.json`
into single-route, test-signed ML-DSA-65 manifests. The capability Host admits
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

## Unix process handoff

`unix_progress_handoff` launches the library test executable twice using
`current_exe` and an exact filter for the ignored `worker` helper. Each child
connects to the Host's private Unix socket through `CapabilityRuntime`. The
`rust-process` manifest requests one exclusive read-write `media-index` lease.
`DurableStorageLeases` publishes the grant. At register, serve and before each
write, the child checks the ABI and the complete wire grant against the fixed
directory policy and live generation evidence. A read-only JWT returns 403.
Changing the epoch file after activation causes a 503 before `post` runs.
The worker checks again immediately before commit. Injecting epoch drift after
the upsert returns 503 and rolls back both the row and its audit trigger.
The dispatch log records one aborted attempt. The file check and SQLite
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

The disposable directory and sequential process ownership are test controls.
This exercises a lost worker response, not concurrent failover or an exactly-once
guarantee. No production route or shadow worker is started or modified.
