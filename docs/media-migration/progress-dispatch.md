# Authenticated progress POST dispatch

Run from `ozma-media-parity` on Unix with the controller Python environment on `PATH`:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib progress_write_test::dispatch
```

The library test copies `media.progress.write` from `capabilities/media/manifest.json`
into a single-route, test-signed ML-DSA-65 manifest. The capability Host admits
and activates it in process and the test checks negotiated ABI 1.6. Axum requests
to `POST /api/v1/media/progress` use the controller split router, legacy error
profile and enabled CoreAuth with private user and JWT key stores. The handler
passes the forwarded body and authenticated Host context to the existing `post`
function. The fixture supplies the clock separately for each sequential request.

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

This test starts no listener or shadow worker and adds no production registration.
It covers sequential in-process requests on disposable data; it does not exercise
concurrent writers or process transport.
