# Ozma isolated local media service

This directory contains deployment assets for a repeatable, single-host local
media service. The service wrapper is
[`scripts/ozma_media_service.py`](../../scripts/ozma_media_service.py). It uses
the existing Python controller and the existing
`scripts/register_local_media_library.py` scanner; it does not modify the
controller, API, or any existing live Ozma deployment.

The wrapper deliberately refuses well-known live paths (`/etc/ozma`,
`/var/lib/ozma`, `/var/lib/ozma-node`, `/run/ozma`, `~/.config/ozma`, and the
repository `controller/` directory) as its service root or environment file.
It binds the API to loopback by default and uses an isolated default port
(`17480`). Startup uses a small explicit entrypoint over the production
`api.build_app`, named-user auth state, media catalog runtime (with production
Jellyfin sync when configured), optional Jellyfin compatibility runtime, and a
single-worker `uvicorn` server with WebSocket upgrades disabled (`ws="none"`).
It does not copy the controller tree and does not start the full daemon's
nodes, discovery, WireGuard, screen, MCP, Moonlight, or other auxiliary
listeners.

An allowlist middleware exposes only login/current user, `/health`, `/ui`
(including the existing built `controller/static/ui` assets), `/api/v1/media/*`,
and the optional Jellyfin compatibility routes. Unrelated management routes
return `404` even for an authenticated owner.

## Optional read-only Seerr discovery

Set `OZMA_MEDIA_SEERR_ORIGIN`, `OZMA_MEDIA_SEERR_USER_ID` (positive decimal
integer) and `OZMA_MEDIA_SEERR_API_KEY` together in the private environment
file. Use an HTTPS origin without a path; plain HTTP is limited to loopback.
Only the JWT viewer bound to the media catalog can use this configuration.
Partial configuration fails closed. Leaving all three empty preserves the
legacy voice configuration. These settings do not authorize requests to add
movies or change a download queue.

## Layout and safe permissions

| Path | Default | Mode | Notes |
|---|---|---|---|
| Service root | `/var/lib/ozma-media` | `0700` | Private root owned by the service account. |
| Environment file | `/etc/ozma-media/media.env` | `0600` | May contain local login credentials and an optional Jellyfin token. |
| Source library | `<root>/media` | `0700` | Reads real files below configured roots; add synthetic/test or real media here. |
| Media index | `<root>/state/media-index.sqlite` | `0600` | Catalog, offers/grants, progress, and HLS session metadata. |
| Users/keys | `<root>/state/` | `0600` files | Named owner user, controller master key, JWT signing key. |
| HLS storage | `<root>/hls` | `0700` | Private package root; packages and segments are created `0700`/`0600`. |
| Backups | `<root>/backups` | `0700` | Private consistent SQLite snapshots (`0600`). |
| Logs/PID/run state | `<root>/logs`, `<root>/run` | `0700` | Controller log and managed PID file are `0600`. |
| Home/TMP for runtime | `<root>/home`, `<root>/tmp` | `0700` | Keeps runtime caches and temporary files inside the service root. |
| Optional compat DB | `<root>/state/jellyfin-compat.sqlite` | `0600` | Only created when `OZMA_JELLYFIN_COMPAT=1`. |
| Optional playback DB | `<root>/state/media-playback.sqlite` | `0600` | Opt-in SQLite playback-owner lease store when `OZMA_MEDIA_PLAYBACK_DB` is set. |

`setup` tightens these directories to `0700`, writes private files atomically
with `0600`, rejects control characters/surrounding whitespace/quoting in env
values, and requires safe passwords (no whitespace, quotes, or backslashes).
Secret values are never accepted as CLI options: provide the owner password
with `--password-file PATH` or `--password-stdin`, and the optional Jellyfin
viewer API key with `--jellyfin-api-key-file PATH` or
`--jellyfin-api-key-stdin`. Secret files must be regular, non-symlink files
with mode `0600`. Validation checks these modes and credential/env characters
on every run.

## Quick local setup (disposable root)

Run from the repository root with the project Python environment activated.
Install controller dependencies into that virtual environment or the system
interpreter. A `pip install --user` installation alone will not work: the
service assigns a private `HOME`, so the child cannot see your user packages.
Check the active interpreter with
`python3 -s -c 'import httpx, fastapi, uvicorn'` before starting the service.
Build the [web client](../../docs/media-intent.md#build-and-test) first if you
want to use the browser. The service reads the built static assets directly.

```bash
PY=python3
ROOT=$(mktemp -d "${TMPDIR:-/tmp}/ozma-media-demo.XXXXXXXX")

$PY scripts/ozma_media_service.py setup --root "$ROOT" --port 17480
$PY scripts/ozma_media_service.py validate --root "$ROOT"
$PY scripts/ozma_media_service.py preflight --root "$ROOT"
```

Add synthetic media (or configured real source roots) below `<root>/media`,
then register it with the existing scanner tool:

```bash
ffmpeg -hide_banner -loglevel error \
  -f lavfi -i testsrc2=size=320x180:rate=12 \
  -f lavfi -i sine=frequency=440:sample_rate=48000 \
  -t 30 -c:v libx264 -preset ultrafast -pix_fmt yuv420p \
  -c:a aac -movflags +faststart \
  -y "$ROOT/media/Demo Clip.mp4"

$PY scripts/ozma_media_service.py scan --root "$ROOT"
$PY scripts/ozma_media_service.py start --root "$ROOT"
$PY scripts/ozma_media_service.py health --root "$ROOT"
```

Open `http://127.0.0.1:17480/ui/media` with the named owner credentials from
the private environment file. To stop the demo from the same shell:

```bash
$PY scripts/ozma_media_service.py stop --root "$ROOT"
```

`start` launches the explicit authenticated media entrypoint as a detached
single-worker process, waits for `/health`, logs in through
`/api/v1/auth/token` with the named owner user, checks
`/api/v1/media/health`, and verifies that the bound catalog endpoint
`/api/v1/media/catalog/browse` returns the configured principal scope. The
generated `media.env` contains the private login credentials so these checks
are repeatable without interactive prompts; credentials are never placed in
process arguments or printed output. When `controller/static/ui/index.html`
exists, the built UI is served at `http://127.0.0.1:17480/ui/`.

## Commands

| Command | Purpose |
|---|---|
| `setup --root PATH [--env-file PATH] [--port N] [--scope SCOPE]` | Create the private layout, named owner user, controller master key, and environment file. Defaults to explicit `libx264` CPU HLS and loopback port `17480`. Optional `--jellyfin-compat [--jellyfin-compat-db PATH] [--jellyfin-compat-server-name NAME]` enables the compatibility facade. Optional `--shared-playback` writes an opt-in private `OZMA_MEDIA_PLAYBACK_DB` under `<root>/state/`. Setup checks existence and rewrites config under the same-root owner lock, so both normal setup and `--force` refuse while a foreground owner is active. Refuses port `7380`. |
| `validate [--root PATH] [--env-file PATH]` | Offline config/permission/FFmpeg validation using the controller's existing media validators. |
| `preflight` | `validate` plus listener availability and (when configured) a Jellyfin `/Users/Me` viewer-identity check. Add `--skip-upstream` for offline upstream. |
| `scan` | Runs the existing `scripts/register_local_media_library.py` against `OZMA_MEDIA_INDEX_PATH`, `OZMA_MEDIA_SOURCE_ROOTS`, and the principal scope. Does not take the foreground single-owner lock, so scans remain usable against a running owner. |
| `start` / `run` | Start the allowlisted authenticated media entrypoint in the background (`start`, with PID/log files and health wait) or foreground (`run`, used by systemd; single worker). `run` holds the root's single-owner lock before validation and app construction until uvicorn shuts down. `start` serializes callers through the full launch/PID/health sequence with a separate advisory lock on the private `<root>/state` directory, and PID cleanup only removes the PID file matching the caller's own PID and marker. |
| `health` | Checks `/health`, named-user login, media router health, and the bound catalog scope/count. |
| `stop` / `restart` | Signal only the controller recorded in this root's PID file after verifying its process marker; `stop` holds the root operation lock through PID verification and cleanup, and `restart` holds it once across stop then start. |
| `backup [--include-config]` | Create a private consistent media-index snapshot and print stop/restore/restart guidance. |

All commands print JSON. Validation/preflight failures exit non-zero with
sanitized checks; secrets are never printed.

## Single-owner safety guard

Only one foreground `run` owner may serve a given isolated service root at a
time, even if another process tries a different port or environment file for
the same root. This also covers `start` (whose child is `run`) and the systemd
unit, which executes `run`. The guard is acquired before validation and app
construction and held until `uvicorn` finishes shutting down.

The lock is a Linux advisory nonblocking exclusive `flock` on the existing
private service root directory itself. The directory is opened with
`O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`, and the opened file descriptor is
checked (owner, `0700` privacy, directory identity matching the path) before and
after locking. No lock file is created, persisted, or removed, so process death
releases the lock through the kernel without stale-file or unlink races, and
child processes do not inherit the descriptor. A busy or unsafe root fails
closed with a clean JSON `ServiceError` before any app or listener starts.
`setup` (normal and `--force`) also takes this root lock while checking existing
configuration and rewriting state, so setup and a foreground owner cannot race.

Concurrent `start` and `stop` operations take a separate exclusive advisory
`flock` on the existing private `<root>/state` directory. `start` holds it for
the whole PID check, child launch, PID publication, and authenticated health
wait; `stop` holds it through PID verification, signalling, and PID-file
cleanup, so PID comparison and unlinking cannot race with a concurrent start
publishing a new owner. `restart` acquires this operation lock once and uses
internal unlocked stop/start steps, avoiding self-deadlock. Acquisition is
bounded by the command's `--timeout` and fails with a clean timeout error
instead of blocking indefinitely behind a stuck launcher. Failure/timeout
cleanup only unlinks a PID file whose PID and marker match the caller's own
child, and simultaneous starts serialize so only one parent launches the
owner while the other observes the published PID as already running.

This guard is intentionally scoped to cooperating packaged owners using the
same local root. It is not a distributed lock or a storage lease: different
isolated roots have independent locks, and processes that do not cooperate with
the lock are not excluded. Online `scan`, `backup`, read-only validation/health,
`stop`, and explicit coordinated shared-playback configurations are not blocked
by the foreground owner lock; shared playback coordination remains the opt-in
`OZMA_MEDIA_PLAYBACK_DB` lease store across separate processes.

## Optional upstream Jellyfin

Jellyfin is optional. Configure all three variables together (partial
configuration is rejected):

```bash
# In media.env, or via setup --jellyfin-url ... --jellyfin-api-key-file <private-file> --jellyfin-user-id ...
# (or --jellyfin-api-key-stdin); API keys are never accepted as CLI flag values.
OZMA_JELLYFIN_URL=https://jellyfin.example.invalid
OZMA_JELLYFIN_API_KEY=replace-with-viewer-api-key
OZMA_JELLYFIN_USER_ID=replace-with-jellyfin-viewer-id
```

HTTPS is required except for loopback HTTP. `validate` checks syntax through
the existing `JellyfinCatalogAdapter`; `preflight` (unless `--skip-upstream`)
calls `/Users/Me` with the existing `MediaBrowser` authorization header and
requires the returned `Id` to match the configured viewer. `health` reports
the media-router Jellyfin result without exposing URLs, tokens, or response
bodies. No Jellyfin configuration is needed for native `ozma-local` media.
The controller runtime starts the production viewer-scoped Jellyfin catalog
sync task when the upstream trio is configured.

The optional Jellyfin MediaBrowser compatibility facade is off by default. It
can be enabled with `setup --jellyfin-compat` or by setting:

```bash
OZMA_JELLYFIN_COMPAT=1
OZMA_JELLYFIN_COMPAT_DB=/var/lib/ozma-media/state/jellyfin-compat.sqlite
OZMA_JELLYFIN_COMPAT_SERVER_NAME=Ozma
```

Only the compatibility runtime's public/protected routes are added to the
allowlist when this facade is enabled; all other management routes stay `404`.

## Optional shared playback owner store

By default playback-owner leases are held only in controller process memory, so
stale sessions fail closed on restart and separate controllers do not coordinate.
To opt in to shared SQLite ownership coordination, either run
`setup --shared-playback` or set an absolute private path explicitly:

```bash
OZMA_MEDIA_PLAYBACK_DB=/var/lib/ozma-media/state/media-playback.sqlite
```

The path must be absolute, not a symlink, and either absent or a private
regular `0600` file inside a real private `0700` parent directory. If the file
already exists it must be empty or a recognized private playback-owner store;
an unrelated private SQLite database is rejected without being opened for
write, modified, or given new sidecars. Validation also refuses live Ozma
paths and any collision with the media index or Jellyfin compatibility
database, including their SQLite `-wal`, `-shm`, and `-journal` sidecars.
`setup --shared-playback` places the database at
`<root>/state/media-playback.sqlite` and never overwrites an existing symlink
or another database. Leave the variable unset to preserve the process-local
default. Keep the service at a single worker (`workers=1`); this store is for
coordination across separate controller processes, not for multi-worker scaling.

## HLS storage and explicit CPU fallback

`setup` always writes both:

```bash
OZMA_MEDIA_HLS_ROOT=<root>/hls
OZMA_MEDIA_HLS_VIDEO_ENCODER=libx264
```

The controller's own default encoder is `h264_nvenc`, so omitting the encoder
would silently choose GPU encoding. Validation therefore requires
`OZMA_MEDIA_HLS_VIDEO_ENCODER` to be present and explicit. The local service
defaults to `libx264` (CPU) and the private HLS root (`0700`). GPU encoding is
opt-in only with `--hls-encoder h264_nvenc --gpu-index N` (or the matching env
values), and fails explicitly with `NVENC_UNAVAILABLE` instead of switching
mid-run; the supported CPU fallback is setting the encoder back to `libx264`.
Preflight verifies the selected encoder and H.264 decoder exist in the local
FFmpeg build and that the HLS root has at least 512 MiB free.

## Authentication

The service runs with `OZMA_AUTH=1`. `setup` creates a named `owner` user in
`<root>/state/users.json` and stores the login username/password only in the
private `0600` environment file. `health` authenticates through
`POST /api/v1/auth/token` and verifies the JWT resolves to the configured
`OZMA_MEDIA_PRINCIPAL_USER_ID`; catalog access requires that bound named user.
Keep the API on loopback; put TLS and an authenticated reverse proxy in front
of it before exposing it beyond the host.

### Optional dedicated media ticket key

By default, the isolated service uses its login JWT key for native media
content tickets. To separate signing, add this line to the private `media.env`
with your actual absolute path, then run `validate`, `preflight`, and `restart`:

```ini
OZMA_MEDIA_TICKET_KEY_FILE=/absolute/service/root/state/media-ticket.key
```

Use a private `0700` parent and a unique `0600` regular file. Keep the key
outside media sources, HLS, backups and runtime directories. Symlinks, hard
links, database and SQLite sidecar paths, and other service file collisions
are rejected. Never reuse login, master, or mesh identity key material. This
service does not load a mesh identity. Safe configuration output reports only
`media_ticket_key_configured` for this setting.

Validation and preflight do not provision signing keys. On first startup a
missing file is created as an encrypted Ed25519 key under the service's
controller master key. The existing JWT loader also accepts an independently
provisioned raw 32-byte seed or 64-byte libsodium secret; raw files remain
unencrypted. Invalid keys block startup. Keep the file across restarts.
Without explicit overlap, changing or deleting the signer invalidates outstanding
media tickets on restart. Removing both ticket settings restores shared signing.
Login JWTs continue to use `OZMA_JWT_KEY_FILE` throughout.

#### Rotate a dedicated media signer with temporary overlap

1. Before retiring signer A, export **only** its raw 32-byte Ed25519 public key
   to a separate service-owned `0600` file in a `0700` directory. Apply the same
   path restrictions as for the signer; use canonical absolute paths. Never
   copy a private seed, secret key or encrypted envelope into this file. A seed
   is also 32 bytes; length alone cannot distinguish it from a public key.
2. Change `media.env` to select B and explicitly trust public A for verification:

   ```ini
   OZMA_MEDIA_TICKET_KEY_FILE=/absolute/service/root/state/media-ticket-b.key
   OZMA_MEDIA_TICKET_PREVIOUS_PUBLIC_KEY_FILE=/absolute/service/root/state/media-ticket-a.pub
   ```

   Run `validate`, `preflight`, then `restart`. Startup can provision B at a
   fresh path. It never provisions the previous file. Missing or invalid public
   keys, duplicates, login key reuse and a previous key without a dedicated
   signer block startup. Only B signs new cookies. The service needs no private
   A after rotation. There is no automatic fallback to older keys or the login
   key; switching from shared signing requires fresh media tickets.
3. **Remove `OZMA_MEDIA_TICKET_PREVIOUS_PUBLIC_KEY_FILE` and restart** after
   the last A tickets expire (300 seconds after final issuance), or immediately
   to revoke A. Leave B configured. Overlap has no automatic deadline; removing
   the file alone leaves the running verifier unchanged and breaks the next
   startup. Safe configuration reports `media_ticket_previous_public_key_configured`
   without exposing the file path or key.

## Systemd deployment

`ozma-media-controller.service` and `media.env.example` are examples for a
dedicated service account and dedicated paths (never the existing `/etc/ozma`
or `/var/lib/ozma` live instance):

```bash
sudo useradd --system --home /var/lib/ozma-media --shell /usr/sbin/nologin ozma-media
sudo install -d -m 0700 -o ozma-media -g ozma-media /var/lib/ozma-media /etc/ozma-media
sudo -u ozma-media /opt/ozma/.venv/bin/python /opt/ozma/scripts/ozma_media_service.py \
  setup --root /var/lib/ozma-media --env-file /etc/ozma-media/media.env --port 17480
# add media under /var/lib/ozma-media/media (or edit OZMA_MEDIA_SOURCE_ROOTS), then:
sudo -u ozma-media /opt/ozma/.venv/bin/python /opt/ozma/scripts/ozma_media_service.py \
  scan --env-file /etc/ozma-media/media.env
sudo systemctl daemon-reload
sudo systemctl enable --now ozma-media-controller.service
sudo -u ozma-media /opt/ozma/.venv/bin/python /opt/ozma/scripts/ozma_media_service.py \
  health --env-file /etc/ozma-media/media.env
```

Adjust `/opt/ozma` and the Python path in the unit to your checkout/venv. The
unit uses `ProtectSystem=strict`, `ProtectHome=yes`, `NoNewPrivileges=yes`,
`UMask=0077`, and `ReadWritePaths=/var/lib/ozma-media`. The entrypoint reads
the existing built static UI from the repository `controller/static/ui` and
does not copy the controller tree. The source library `<root>/media` is only
read by the media code; use read-only bind mounts or ownership/permissions if
it holds production source files. For NVENC, start from the explicit GPU
profile and add the device access your host requires (the example unit keeps
CPU-only `PrivateDevices=yes`).

## Backup, restore, and restart guidance

The media index is the durable local state. Source media bytes remain in the
source library, and HLS packages are derived and regenerable.

1. Take an online consistent snapshot (safe while the service is running):
   ```bash
   $PY scripts/ozma_media_service.py backup --root "$ROOT" --include-config
   ```
   The snapshot is written under `<root>/backups/` with mode `0600`; each
   backup result includes exact stop/restore/restart/health commands. Restrict
   `--include-config` backups because the copied env file may contain secrets.
   Neither backup mode copies signing keys or the master key. The optional
   environment copy records the ticket key path. Back up the dedicated key
   and its matching master key separately in protected storage and restore
   them before startup to preserve the signing identity.
2. To replace/restore the index, stop the service first:
   ```bash
   $PY scripts/ozma_media_service.py stop --root "$ROOT"
   # systemd deployment: sudo systemctl stop ozma-media-controller.service
   ```
3. Restore to a **new path** using the existing restore tool (it verifies the
   private snapshot and refuses to overwrite files):
   ```bash
   $PY scripts/media_migration_restore.py \
     "$ROOT/backups/media-index-<stamp>.sqlite" \
     "$ROOT/state/media-index.restored.sqlite"
   ```
   Point `OZMA_MEDIA_INDEX_PATH` in `media.env` at the restored file, keeping
   mode `0600` and the parent directory `0700`. Keep the old index until
   verification succeeds.
4. Restart and verify:
   ```bash
   $PY scripts/ozma_media_service.py restart --root "$ROOT"
   $PY scripts/ozma_media_service.py health --root "$ROOT"
   # systemd deployment: sudo systemctl restart ozma-media-controller.service, then health
   ```
   Re-run `scan` only if source files changed while the service was stopped.

## Tests

The unit tests create temporary service roots and synthetic FFmpeg media, run
the explicit allowlisted entrypoint with temporary state/auth/HLS paths, and
do not touch the live controller, existing deployment paths, or repository
controller state:

```bash
../ozma/.venv/bin/python -m pytest -q \
  tests/unit/test_ozma_media_service.py \
  tests/unit/test_media_ticket_authority.py \
  tests/unit/test_packaged_media_owner.py
```
