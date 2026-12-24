# Managed Kodi command execution (isolated Unix harness)

`ozma-media-parity/src/receiver.rs` exercises the command boundary in
`controller/media_router.py` and `controller/media_receiver_owner.py`. It
has no controller registration, routes, environment lookup or live credentials.
The integration test starts a fake Kodi on an ephemeral IPv4 loopback port.
The executor only connects to `127.0.0.1`, without DNS, proxies or redirects.
The content port appears only in the file URL; the fake never fetches media.

## Trust and request scope

`Receiver::acquire` takes a server-owned `Binding` and a `Registry` containing
the SQLite connection, `playback_writer::Writer` and synthetic clock. The Linux
integration tests run `scripts/playback_write_fixture.py` and use its temporary
`rust.sqlite` backup (application ID `0x4f5a5057`). The Python process retains
the temporary directory until the test closes stdin. The writer allocates the
scoped `receiver:<device_id>` owner. The receiver keeps the lease token private
and returns a `Handle` containing the binding, session ID and generation.

Supply a freshly authorized handle to `execute`. Before the first RPC, the
receiver compares the handle and checks the marked database for the active,
unexpired, non-invalidated session, boot epoch, generation, principal scope,
user, owner, encoder, destination, offer ID and serialized offer binding,
grant ID, last sequence and token digest. It checks again after the initial
player reads before sending a control and after confirmation before recording.
No transaction spans network I/O. SQLite and Kodi cannot commit atomically;
a lease change during an effect can leave the result unknown.

The writer supports ASCII offer IDs and stores only the offer ID in its
serialized binding. The caller still checks the live media index grant,
canonical target and full offer revision. The registry has no grant catalog.
This harness does not mint or validate tickets, power on a TV or prepare Kodi's GUI.

Each RPC is an authenticated HTTP POST to `/jsonrpc`, JSON-RPC 2.0, integer
ID 1. Basic authentication belongs to Kodi. `Player.Open` alone carries the
viewer ticket in `item.file`:

```text
http://127.0.0.1:<port>/api/v1/media/offers/<quoted-offer>/content|Cookie=ozma_media_content%3D<quoted-ticket>
```

The executor constructs this endpoint from configuration and encodes UTF-8
bytes using Python's `quote(..., safe='')` convention. The ticket never goes
in HTTP headers, query strings, control calls or observations. The receiver
keeps no ticket after execution. Errors omit upstream bodies and messages.

## Commands and uncertainty

Controls first read active video players, the current item's file and player
properties. Multiple videos conflict. A changed scheme, authority or path
prevents dispatch; readback ignores Kodi options, query and fragment.

| Command | Effect | Independent confirmation |
| --- | --- | --- |
| Open | `Player.Open` | Matching video with numeric speed and position |
| Pause / resume | `Player.PlayPause` with explicit `play: false` / `true`; skip if already satisfied | Speed zero / positive |
| Seek | `Player.Seek` with `value.time` in hours, minutes, seconds; reject beyond known duration | Within two seconds of the requested position |
| Stop | `Player.Stop` with the observed player ID | That video ID disappears; if already inactive, independently verify an empty video set without sending stop |

Only reads are polled. A correlated RPC rejection or HTTP 401 returns
`Rejected`. Lost replies, timeouts and invalid envelopes after dispatch use
the same readback as an acknowledgment. If the observation deadline expires,
`OutcomeUnknown` preserves uncertainty. An unresolved command blocks later
commands for that lease, including after receiver instance loss.

Only confirmed observations advance the writer sequence. Open records
`playing` or `paused` from speed; pause and resume record their observed state.
`seeked` updates the observed millisecond position and preserves the previous
state. `ended` retains the last recorded position and deactivates the lease.
The tests inspect committed rows from a second connection, including after
lease replacement, lost replies and an injected SQLite write failure.

## Command identity and recovery

Before issuing the first command, the synthetic controller retains the opaque
`Receiver::recovery()` credential separately from the public handle. It contains
the lease token and original loopback endpoints. After dropping the receiver,
call `Receiver::reopen` with that credential, a fresh connection to the same
registry and the synthetic Kodi credentials. Loss of the recovery credential
prevents reattachment. These tests exercise receiver instance loss within one
boot, with a surviving controller and fixture directory.

`execute(&handle, id, command)` uses consecutive IDs starting at 1 for each
generation. Keep the same ID on retries. A preflight failure consumes no ID.
A definitive rejection consumes an ID without advancing the playback sequence.
Only the latest command and result are retained. Older IDs and gaps fail as
stale. Reusing the latest ID for a different action or seek target conflicts.
Open identity excludes the transient ticket. Repeating the latest request
returns its confirmed observation, rejection or `OutcomeUnknown` without any
RPC. A confirmed stop permits only the cached result while the ended row
remains valid. Replacement fences the previous generation, including readback.

The disposable `receiver-<session_id>.sqlite` beside the marked fixture has
its own application ID (`0x4f5a524a`), mode 0600, exclusive SQLite lock and
`synchronous=FULL`. The registry schema stays unchanged. The journal stores
one HMAC-authenticated record bound to the lease and generation. It contains
no viewer ticket, Kodi credentials or lease token. Reopen requires an existing
file, valid marker, integrity check, authenticated record and matching registry
state. A missing or damaged journal blocks recovery. The harness assumes a
trusted temporary directory; it cannot detect restoring an older valid journal
snapshot when the registry has also remained unchanged.

1. Commit `Pending` before any Kodi effect. A crash before sending can therefore
   leave an unresolved request even if Kodi received nothing.
2. `reconcile(&handle, id)` explicitly polls readback for a pending command.
   It never resends an effect. Without confirmation, the command stays pending.
3. Save `Observed` before recording the playback event. After interruption,
   reconciliation uses the saved observation. If the writer already advanced
   exactly one sequence with matching state and position, skip the write.
4. Commit `Confirmed` before returning success. A correlated rejection instead
   stores `Rejected`. The next command can then use the next ID.

## Transport and verification

The per-RPC timeout covers connect, write and response. The fixture client accepts bounded (64 KiB), connection-
close HTTP responses with `Content-Length`; it does not implement chunking or
TLS. This harness uses one observation loop and requires a single video for
active readback, a stricter condition than selecting one matching offer from
several players. It does not qualify a physical receiver or content delivery.

From `ozma-media-parity`:

```sh
cargo test --locked --offline --test receiver --test playback_write
cargo clippy --locked --offline --test receiver --test playback_write -- -D warnings
```
