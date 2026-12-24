# Managed Kodi command execution (isolated Unix harness)

`ozma-media-parity/src/receiver.rs` exercises the command boundary in
`controller/media_router.py` and `controller/media_receiver_owner.py`. It
has no controller registration, routes, environment lookup or live credentials.
The integration test starts a fake Kodi on an ephemeral IPv4 loopback port.
The executor only connects to `127.0.0.1`, without DNS, proxies or redirects.
The content port appears only in the file URL; the fake never fetches media.

## Trust and request scope

Construct one `Receiver` per server-owned lease. Supply a fresh, authorized
`Binding` to each `execute` call. Equality covers principal and user, device,
canonical target, destination, encoder, offer and revision, grant, session and
generation. A mismatch fails before any I/O. The caller must check the active
grant and lease and change the revision when any offer field changes. The
harness does not query the index, allocate or release leases, mint or validate
tickets, record progress, power on a TV or prepare Kodi's GUI.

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
`OutcomeUnknown` preserves uncertainty. No effect is automatically retried;
the same executor also refuses a second open after an uncertain open. A
confirmed stop retires the executor. The per-RPC timeout covers connect,
write and response. The fixture client accepts bounded (64 KiB), connection-
close HTTP responses with `Content-Length`; it does not implement chunking or
TLS. This harness uses one observation loop and requires a single video for
active readback, a stricter condition than selecting one matching offer from
several players. It does not qualify a physical receiver or content delivery.

From `ozma-media-parity`:

```sh
cargo test --locked --offline --test receiver
cargo clippy --locked --offline --test receiver -- -D warnings
```
