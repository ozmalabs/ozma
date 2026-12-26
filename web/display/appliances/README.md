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
file. The server binds only to IPv4 loopback. Roles are synthetic, self-selected
fixtures; there is no device authentication. Do not expose this server to a LAN.

## Replay

```sh
python -m pip install playwright==1.58.0
python -m playwright install --with-deps firefox
python -m unittest discover -s tests -p test_appliance_timer.py -v
```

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
extension adds 60 seconds. `create_app(owner, lease_seconds=300,
allow_input=predicate)` checks the source predicate on each browser action.
The app owns the DB connection until shutdown. `refresh_definition()` is a
test hook to roll the version without changing the layout.

`/ws` selects the `browser-definition` DisplayMethod for `touch`, `remote`
or `display`. The adapter uses the shared renderer and Display frames;
touch sends ActionInvoke, remote sends InteractionEvent containing one invoke.
Action parameters carry `version` and `revision`. Registration, `renew` and
receipts are local fixture controls. No new SDK fields. This covers Firefox
only; physical remote keys, standby, device admission, speakers, voice, and
named Hisense or touch hardware remain separate acceptance work.
