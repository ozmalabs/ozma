#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Test-only XTEST sink for KeyA on the fixture's dedicated Xvfb display."""

import ctypes
import os
import sys

if len(sys.argv) != 2 or sys.argv[1] not in {"down", "up"}:
    raise SystemExit("expected down or up")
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
    focused = ctypes.c_ulong()
    revert = ctypes.c_int()
    x11.XGetInputFocus(display, ctypes.byref(focused), ctypes.byref(revert))
    print(f"XTEST {sys.argv[1]} key {key}; X focus={focused.value:#x}", file=sys.stderr)
    if not key or not xtst.XTestFakeKeyEvent(display, key, sys.argv[1] == "down", 0):
        raise SystemExit("XTEST did not accept KeyA")
    x11.XSync(display, 0)
finally:
    x11.XCloseDisplay(display)
