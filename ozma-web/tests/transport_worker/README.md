Run from this directory with the cached browser and Playwright environment:

```sh
OZMA_CHROMIUM=$HOME/.cache/ms-playwright/chromium-1255/chrome-linux64/chrome /tmp/opencode/intent-cpu/bin/python run.py
```

Cargo builds offline. Playwright serves a blank page and grants its loopback origin local network access. The dedicated Worker pins the ephemeral fixture certificate. The fixture checks the origin and a random per-run URL token. This tests fixture authentication and synthetic datagrams only; it does not exercise Ozma admission, codecs or production transport.

Each lane starts with a 12-packet burst to force drop-oldest overflow. Queue caps exclude one shared pending write. Steady traffic is one audio packet per 20 ms and three video packets per 33 ms. Receipt windows use the host wall clock in milliseconds. The server revokes during the second page stall, discards subsequent packets and signals the Worker via a reliable stream. Producers continue for 600 ms to measure blocked submissions before a denied reconnect. `unobserved` counts writes absent from both server receipt and discard logs. Successful runs write `/tmp/opencode/ov-cb.json`.
