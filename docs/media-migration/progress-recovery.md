# Playback progress transaction recovery

Run from `ozma-media-parity` on Unix with the controller fixture's Python dependencies:

```sh
PATH=/applications/data/projects/ozmadev/ozma/.venv/bin:$PATH CARGO_BUILD_JOBS=2 cargo test --locked --offline --lib progress_write_test
```

These library tests call the isolated `post` writer. The Python controller fixture
supplies a pristine SQLite image and expected responses and rows. A direct POST
inserts 899/1000 ms; the HLS POST at 900 ms updates the same row to watched and
1000/1000 ms. Reopen checks compare every progress column, including the timestamp,
across all rows (including another viewer and edition), and run `integrity_check`.

- **Revocation:** Two connections compete for `BEGIN IMMEDIATE`. The first holds
  its transaction until the second reports lock contention through SQLite's busy
  handler. A revocation committed first yields HLS 403 and preserves the insert.
  A POST committed first returns the controller's 200 response and retains the
  update after revocation. Subsequent HLS and direct attempts at the revocation
  time return 403 and 404 respectively.
- **Failed commit:** An AFTER UPDATE trigger inserts a marker with a deferred
  foreign key violation. The harness checks the SQLite extended error at commit,
  returns a test-only 500, and verifies rollback of both changes. Removing the
  trigger allows a successful retry.
- **Process death:** The parent launches the ignored `crash_child` test explicitly.
  Each child creates its own mode-0700 directory and mode-0600 database; the
  parent reconstructs its name from the child PID and a numeric nonce. No database
  path is accepted. Before commit the child verifies its pending rows and flushes
  dirty pages. After commit it checks autocommit before constructing the response.
  The parent waits for the selected checkpoint, sends SIGKILL, verifies signal 9,
  then reopens. The pre-commit rollback journal disappears during recovery and the
  old rows survive. The post-commit run retains the complete update.

The same before/after checkpoints run in WAL mode with automatic checkpoints
disabled and a live connection at process death. The test requires WAL frames
before recovery, checks integrity and exact rows, closes the recovering
connection and verifies again. These four process crashes do not simulate
power loss, production routing or client receipt of the response.
