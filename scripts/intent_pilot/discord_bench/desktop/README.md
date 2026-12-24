# Discord desktop benchmark (R1)

Measures the official pinned Discord desktop 1.0.177 at the **unauthenticated login screen**
(no account, no credentials). Three clean launches reuse the cached app under fresh isolated
`HOME` / `XDG_CONFIG_HOME` copies and run the official launcher under `xvfb-run`.

## Artifacts

- `measure_desktop.py` — orchestrator, per-launch worker, `/proc` sampler and report writer.
- `test_measure_desktop.py` — unit tests for parsing, isolation, medians and report contract.
- `results/desktop_report.json` — measured report (package hashes, raw samples, key log lines, medians).

## Package identity and download source

| Item | Value |
| --- | --- |
| Launcher | `/tmp/opencode/discord-bench/Discord` (`launcher.conf`: `channel = "stable"`, `executable = "Discord"`, `version = "0.1.3"`) |
| Launcher tarball | `/tmp/opencode/discord-bench/Discord.tar.gz` — sha256 `25b8b59c2dfd1acd04282ae5bcebfe6ef3adb626126f06e5ac7f90ffbb5c6d74`, 4,668,440 bytes |
| Download URL | `https://discord.com/api/download?platform=linux&format=tar.gz` → `https://discord.com/api/downloads/distributions/app/installers/latest?arch=x64&channel=stable&platform=linux&format=tar.gz` → `https://stable.dl2.discordapp.net/distro/app/stable/linux/x64/1.0.177/Discord.tar.gz` |
| Tarball check | Remote file re-downloaded and sha256 matched the local tarball (`25b8b59c…`) |
| Cached app | `/tmp/opencode/discord-config/discord/app-1.0.177` (1,460 files, 586,188,811 bytes, tree sha256 `647b4b5541f6074f4f04d20c86d127d66444ea9a255c145a9f7fba374b90b757`) |
| App version | 1.0.177 (stable, build 700817, version hash `99135869e21828fca888b077da0bf5f3cf790bb2`, native modules build 102153) |
| App binary | `app-1.0.177/Discord` sha256 `b23ae1d15bd24670784ece5db29f3dbea333af236ac9fae83b3de344e7cf06e9` (matches before and after each launch) |
| `resources/app.asar` | sha256 `3a40b56079d7f7ec48888718f2a916a07687e9ca4acacf84f62be1b02b79b11a` |
| Runtime | Chrome/152.0.7977.169, Electron/44.13.3 (strings verified in the app binary) |
| Launcher binary | `Discord/discord` sha256 `bea0dd247343c7216895784922845716af340d7aa372f00bcfbedf2f5138fb23`; `updater_bootstrap` sha256 `1fa17fe714efff36cf0d1c5334d2c4c897a73408c19df0eeb2f1164689ad740a` |

## Isolated setup per launch

For each launch `n` the script creates `/tmp/opencode/discord-bench-runs/run-<n>` and copies the
seed `discord-home` and `discord-config` with `shutil.copytree(..., symlinks=True)`. It then removes
volatile browser/profile state from the copy (`Singleton*`, `logs`, `Cache`, `Code Cache`, `GPUCache`,
`Dawn*`, `Crashpad`, `sentry`, `Session Storage`, `Local Storage`, `WebStorage`, `blob_storage`,
`Service Worker`, `Shared Dictionary`, `Cookies*`, `DIPS*`, `Trust Tokens*`, `Network Persistent State`,
`declarative_performance_observer.db*`, `GPUPersistentCache`, `updater_launcher.log`). It retains
`app-1.0.177`, `install-state`, `installer.db`, `settings.json`, `Preferences`, `Local State`,
`module_data`, `discord_asset_cache` and the `Discord` symlink so the cached app is reused.

Environment of the launched app:

- `HOME=run-<n>/home`, `XDG_CONFIG_HOME=run-<n>/xdg`, `XDG_CACHE_HOME=run-<n>/home/.cache`
- `XDG_RUNTIME_DIR=run-<n>/run` (0700), `TMPDIR=run-<n>/tmp`, `DISCORD_USER_DATA_DIR=run-<n>/xdg`
- `LANG=C.UTF-8`, `DISPLAY`/`XAUTHORITY` from `xvfb-run -a -s "-screen 0 1280x900x24"`
- Command: `/tmp/opencode/discord-bench/Discord/discord --no-sandbox` (launcher selects the cached
  `run-<n>/xdg/discord/app-1.0.177/Discord`; `updater_launcher.log` records the selection)

No user configuration or credentials are read; no account exists in the isolated profiles.

### Offline/unauthenticated note

The desktop launches are unauthenticated and start from clean profiles with no account state. A
fully network-isolated probe was attempted first (`unshare -rn`, local HTTP mirror serving the cached
`app.html` + 312 downloaded JS files via `DISCORD_WEBAPP_ENDPOINT`, and
`DESKTOP_TTI_UPDATE_CHECK_DEADLINE_MS=3000` in the isolated copy so the updater fails open). The app
reached fail-open and launched a renderer, but the web client then failed to load 278 additional
assets not present in the 312-file JS download (276 CSS, 1 ICO, 1 PNG and dynamically hashed JS
chunks), leaving a chunk-load error instead of the login UI. The measured launches therefore use
fresh isolated profiles to load Discord's public login page and the unauthenticated remote-auth
gateway over the network; no credentials are entered and no account is signed in. The login
screenshot shows the empty email/password form and "Log in with QR Code"; the log shows
`active user changed (now: undefined, was: null, ...)` and `[useAuthWebsocket] ... handshake complete
awaiting remote auth.`

## Method

1. Launch via the official launcher under `xvfb-run`, capture stdout/stderr to `run-<n>/launch.log`.
2. Wait for first paint + login readiness: the log line `handshake complete awaiting remote auth.`
   (with `splashScreen.pageReady` and `renderer-first-paint` timing marks recorded). Median readiness:
   **13.698 s** after launch.
3. Sample the full app process tree (argv[0] under the isolated `app-1.0.177` directory: browser,
   zygotes, GPU, network/audio utilities, renderer, crashpad) at readiness + **5/10/20/30 s**.
   Each process reads `/proc/<pid>/smaps_rollup`; totals sum PSS, RSS, Pss_Anon and Pss_File (kB).
4. Clean kill: `SIGTERM` to the process group and every app pid, 6 s grace, then `SIGKILL` fallback
   if needed; verify no pid remains by scanning `/proc` from both worker and parent.
5. Copy full logs/screenshots to `/tmp/opencode/discord-bench-runs/logs/` and remove the run copy.

## Measured medians (3 launches; kB from smaps_rollup, MiB in parentheses)

| At readiness + | Processes | PSS | RSS | Pss_Anon | Pss_File |
| --- | ---: | ---: | ---: | ---: | ---: |
| 5 s | 8 | 698,120 kB (681.76 MiB) | 1,119,524 kB (1093.29 MiB) | 417,732 kB (407.94 MiB) | 264,303 kB (258.11 MiB) |
| 10 s | 8 | 696,434 kB (680.11 MiB) | 1,117,848 kB (1091.65 MiB) | 417,580 kB (407.79 MiB) | 264,196 kB (258.00 MiB) |
| 20 s | 8 | 618,379 kB (603.89 MiB) | 1,040,708 kB (1016.32 MiB) | 339,160 kB (331.21 MiB) | 264,758 kB (258.55 MiB) |
| 30 s | 8 | 610,987 kB (596.67 MiB) | 1,031,228 kB (1007.06 MiB) | 331,768 kB (323.99 MiB) | 264,594 kB (258.39 MiB) |

Per-run readiness: 13.704 s, 13.698 s, 13.683 s. First-paint timing marks: 2359.85 ms, 1996.47 ms,
2008.78 ms. Process mix at sample 0 for all runs: browser 1, zygote 2, gpu-process 1, renderer 1,
utility:network 1, utility:audio 1, crashpad 1. All three kills used `SIGTERM` only, reported no
lingering pids (`lingering_pids: []`, `sigkill_sent: false`), and `app_binary_sha256_matches_package:
true`. Raw per-process samples and key log lines are in `results/desktop_report.json`.

Key log lines from run 1 (full set in report):

```
09:38:25.693 › [DatabaseManager] active user changed (now: undefined, was: null, was: undefined)
09:38:25.734 › [default] [BUILD INFO] Release Channel: stable, Build Number: 700817, Version Hash: 99135869e21828fca888b077da0bf5f3cf790bb2
09:38:36.857 › [useAuthWebsocket] [0ms] connecting to wss://remote-auth-gateway.discord.gg/?v=2
09:38:37.152 › [useAuthWebsocket] [296ms] got hello, auth timeout=263370ms
09:38:37.238 › [useAuthWebsocket] [382ms] connected, handshaking with fingerprint: <ephemeral>
09:38:37.463 › [useAuthWebsocket] [607ms] computed nonce proof
09:38:37.688 › [useAuthWebsocket] [831ms] handshake complete awaiting remote auth.
```

## Limitations

- **A logged-in guild cannot be measured without credentials.** No account was used; these numbers
  describe the unauthenticated login screen only.
- **Discord already has virtualized lists** in its web client; no guild message list was measured.
- Memory totals are sums of PSS across the tree, so shared pages are not double counted; RSS totals
  are sums of per-process RSS and therefore include shared pages repeatedly.

## Run, test, lint

```sh
cd ozma/scripts/intent_pilot/discord_bench/desktop
python measure_desktop.py \
    --runs 3 --out results/desktop_report.json          # ~2.5 min (3 x ~45 s)
python -m pytest -q test_measure_desktop.py
ruff check .
ruff format --check .
node -e 'JSON.parse(require("fs").readFileSync("results/desktop_report.json","utf8"));console.log("json ok")'
```
