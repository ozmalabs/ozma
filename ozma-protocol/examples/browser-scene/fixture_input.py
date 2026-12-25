#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Test-only XTEST sink for KeyA on the fixture's dedicated Xvfb display."""

import ctypes
import os
import sys
import time
from pathlib import Path

if not os.environ.get("DISPLAY", "").startswith(":"):
    raise SystemExit("the fixture requires a dedicated local Xvfb display")
x11 = ctypes.CDLL("libX11.so.6")
xtst = ctypes.CDLL("libXtst.so.6")
x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
x11.XOpenDisplay.restype = ctypes.c_void_p
x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
x11.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
x11.XGetInputFocus.argtypes = [
    ctypes.c_void_p,
    ctypes.POINTER(ctypes.c_ulong),
    ctypes.POINTER(ctypes.c_int),
]
x11.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
x11.XKeysymToKeycode.restype = ctypes.c_ubyte
xtst.XTestFakeKeyEvent.argtypes = [
    ctypes.c_void_p,
    ctypes.c_uint,
    ctypes.c_int,
    ctypes.c_ulong,
]
display = x11.XOpenDisplay(None)
if not display:
    raise SystemExit("could not open Xvfb")
try:
    key = x11.XKeysymToKeycode(display, ord("a"))
    if not key:
        raise SystemExit("could not resolve KeyA")
    print("ready", flush=True)
    for line in sys.stdin:
        action = line.strip()
        if action not in {"down", "up"}:
            raise SystemExit("expected down or up")
        focused = ctypes.c_ulong()
        revert = ctypes.c_int()
        x11.XGetInputFocus(display, ctypes.byref(focused), ctypes.byref(revert))
        if not os.getenv("C4_SETUP_UI"):
            print(f"XTEST {action} key {key}; X focus={focused.value:#x}", file=sys.stderr)
        if not xtst.XTestFakeKeyEvent(display, key, action == "down", 0):
            raise SystemExit("XTEST did not accept KeyA")
        x11.XSync(display, 0)
        if os.getenv('C4_LIFECYCLE') and action == 'up':
            # Only the completion clock; no event data, key code or session ID.
            stamp = Path('neutral.tmp')
            stamp.write_text(str(time.monotonic_ns()))
            stamp.replace('neutral.clock')
        print("ok", flush=True)
finally:
    x11.XCloseDisplay(display)
