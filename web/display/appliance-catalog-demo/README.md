# Synthetic appliance demo

Open `appliance-catalog-demo/index.html` under a static `web/display/` origin.
The browser needs the parent `appliance-catalog.js` ES module. No backend or
device is required. For an offline Firefox run without starting a server:

```sh
PYTHONPATH=/tmp/opencode/ozma-timer-pw .venv/bin/python web/display/appliance-catalog-demo/check_firefox.py
```

The fixtures only change local state. Launch acknowledgement precedes the
foreground change by half a second. Stock Home clears the simulated source;
the readback reports only allowlisted apps. Use **Share reading** to admit a
fresh ten-second sample. Reconnecting never restores a previous sample.

## Reuse from a trusted host

Import `mount.js` without `demo.js`. Supply an existing catalogue, and pass
the callbacks only to separately authorised, read-only sensor subscriptions:

```js
const panel = mountCatalog(root, createVidaaCatalog({
  sdk, source, allowlist, admitted, stockHome,
}));
const stopKeys = enableDpad(root); // optional; leave hardware Home/Back alone
const updateTV = panel.bind('tv');
const updateTouch = panel.bind('touch');
// Each sink takes (text, expiresUtcMilliseconds), including ('', 0) to clear.
```

Call `panel.refresh()` on catalogue changes, foreground polls and resume.
On audience change, disconnect or withdrawal, call `panel.revoke()` (or
`panel.revoke('tv')` for one scope) and stop the corresponding subscriptions.
Rebinding invalidates old callbacks. Call `stopKeys()` and `panel.dispose()`
on teardown. Both outputs share a document here; use separate authorised
delivery contexts for physically distinct audiences. The owner enforces grants.
