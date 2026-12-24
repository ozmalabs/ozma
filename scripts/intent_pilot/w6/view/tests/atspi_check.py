#!/usr/bin/env python3
"""AT-SPI + keyboard integration check for the GTK w6-view (run under dbus-run-session).

The Rust test supplies DISPLAY (private Xvfb) and the w6-view binary path.
This script serves the unmodified W6 fixture in-process, launches w6-view,
drives it through AT-SPI actions and XTest keyboard input, and checks roles,
names, toggle checked state, status metadata, focus, selection, row text,
control order, handoff and request logs.
"""
import ctypes
import json
import os
import subprocess
import sys
import threading
import time
from pathlib import Path

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
import fixture  # noqa: E402


def fail(message, app=None):
    print("ATSPI FAIL:", message, file=sys.stderr)
    if app is not None:
        try:
            dump(app)
        except Exception as error:  # pragma: no cover - diagnostics only
            print("tree dump failed:", error, file=sys.stderr)
    raise AssertionError(message)


def dump(obj, indent=0):
    try:
        print(
            " " * indent
            + f"{obj.get_role_name()} {obj.get_name()!r} {sorted(states(obj))}",
            file=sys.stderr,
        )
        for index in range(obj.get_child_count()):
            dump(obj.get_child_at_index(index), indent + 2)
    except Exception as error:
        print(" " * indent + f"ERR {error}", file=sys.stderr)


def states(obj):
    state_set = obj.get_state_set()
    return {
        state.value_nick
        for state in Atspi.StateType.__enum_values__.values()
        if state_set.contains(state)
    }


def find_app(timeout=8.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        desktop = Atspi.get_desktop(0)
        for index in range(desktop.get_child_count()):
            app = desktop.get_child_at_index(index)
            try:
                if app is not None and app.get_name() == "w6-view":
                    return app
            except Exception:
                pass
        time.sleep(0.1)
    return None


def walk(obj, out=None):
    if out is None:
        out = []
    try:
        out.append(obj)
        for index in range(obj.get_child_count()):
            walk(obj.get_child_at_index(index), out)
    except Exception:
        pass
    return out


def find_by_name(app, name, role=None):
    for obj in walk(app):
        try:
            if obj.get_name() == name and (role is None or obj.get_role_name() == role):
                return obj
        except Exception:
            pass
    return None


def find_role(app, role):
    for obj in walk(app):
        try:
            if obj.get_role_name() == role:
                return obj
        except Exception:
            pass
    return None


def find_text(app, substring):
    for obj in walk(app):
        try:
            name = obj.get_name() or ""
            if substring in name:
                return obj
        except Exception:
            pass
    return None


def wait_text(app_name, substring, timeout=5.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        app = find_app(2.0)
        if app is not None:
            obj = find_text(app, substring)
            if obj is not None:
                return app, obj
        time.sleep(0.05)
    app = find_app(1.0)
    fail(f"status/text {substring!r} did not appear", app)


def click(app, name):
    obj = find_by_name(app, name)
    if obj is None:
        fail(f"missing action {name!r}", app)
    if "sensitive" not in states(obj):
        fail(f"action {name!r} is disabled", app)
    iface = obj.get_action_iface() if hasattr(obj, "get_action_iface") else None
    if iface is not None:
        iface.do_action(0)
    else:
        obj.do_action(0)


def list_box(app):
    return find_by_name(app, "Messages", "list")


def list_items(app):
    box = list_box(app)
    if box is None:
        return []
    return [box.get_child_at_index(index) for index in range(box.get_child_count())]


def item_text(item):
    """Reconstruct listitem content from the item and its child labels once."""
    parts = []

    def collect(obj):
        try:
            name = obj.get_name() or ""
            role = obj.get_role_name()
            text = ""
            try:
                text = Atspi.Text.get_text(obj, 0, -1) or ""
            except Exception:
                pass
            if name:
                parts.append(name)
            elif text and role in ("label", "static text"):
                parts.append(text)
            for index in range(obj.get_child_count()):
                collect(obj.get_child_at_index(index))
        except Exception:
            pass

    collect(item)
    return "".join(parts).strip()


def item_texts(app):
    return [item_text(item) for item in list_items(app)]


def selected_texts(app):
    return [item_text(item) for item in list_items(app) if "selected" in states(item)]


def buttons(app):
    out = []
    for obj in walk(app):
        try:
            role = obj.get_role_name()
            if role in ("push button", "toggle button", "button"):
                out.append(obj)
        except Exception:
            pass
    return out


def button_names(app):
    return [obj.get_name() for obj in buttons(app)]


def focused_nodes(app):
    out = []
    for obj in walk(app):
        try:
            if "focused" in states(obj):
                out.append(obj)
        except Exception:
            pass
    return out


def focused_button_name(app):
    for obj in focused_nodes(app):
        try:
            if obj.get_role_name() in ("push button", "toggle button", "button"):
                return obj.get_name()
        except Exception:
            pass
    return None


def assert_body_focus(app, label):
    nodes = focused_nodes(app)
    if not nodes:
        fail(f"{label}: no focused node for body state", app)
    for node in nodes:
        try:
            role = node.get_role_name()
        except Exception:
            role = ""
        if role in ("push button", "toggle button", "button"):
            fail(f"{label}: button {node.get_name()!r} still focused, expected body", app)
    roles = []
    for node in nodes:
        try:
            roles.append((node.get_role_name(), node.get_name()))
        except Exception:
            pass
    if ("filler", "") not in roles and ("frame", "Ozma W6 Channel View") not in roles:
        fail(f"{label}: focused nodes {roles!r} do not include body container", app)


def assert_focused_button(app, name, label):
    focused = focused_button_name(app)
    if focused != name:
        fail(f"{label}: focused button {focused!r}, expected {name!r}", app)


def wait_button_focus(app_name, name, timeout=3.0):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        app = find_app(2.0)
        if app is not None:
            last = focused_button_name(app)
            if last == name:
                return app
        time.sleep(0.05)
    fail(f"button focus did not become {name!r} (last {last!r})", find_app(1.0))


def wait_rows(app_name, expected, timeout=5.0):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        app = find_app(2.0)
        if app is not None:
            last = item_texts(app)
            if last == expected:
                return app
        time.sleep(0.05)
    fail(f"rows did not become {expected!r} (last {last!r})", find_app(1.0))


def wait_body_focus(app_name, timeout=3.0):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        app = find_app(2.0)
        if app is not None:
            last = [(n.get_role_name(), n.get_name()) for n in focused_nodes(app)]
            if focused_button_name(app) is None and any(
                role == "filler" for role, _ in last
            ):
                return app
        time.sleep(0.05)
    fail(f"body focus did not settle (last focused {last!r})", find_app(1.0))


def wait_checked(app_name, channel, timeout=3.0):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        app = find_app(2.0)
        if app is not None:
            a = find_by_name(app, "Channel a", "toggle button")
            b = find_by_name(app, "Channel b", "toggle button")
            if a is not None and b is not None:
                pa = "checked" in states(a)
                pb = "checked" in states(b)
                last = {"Channel a": pa, "Channel b": pb}
                expected = {
                    "Channel a": channel == "a",
                    "Channel b": channel == "b",
                }
                if last == expected:
                    return app
        time.sleep(0.05)
    fail(f"toggle checked state wrong for {channel!r}: {last!r}", find_app(1.0))


def select_row(app, text):
    box = list_box(app)
    items = list_items(app)
    target_index = None
    for index, item in enumerate(items):
        if item_text(item) == text:
            target_index = index
            break
    if target_index is None:
        fail(f"row {text!r} not present", app)
    try:
        box.select_child(target_index)
    except Exception:
        item = items[target_index]
        iface = item.get_action_iface() if hasattr(item, "get_action_iface") else None
        if iface is not None:
            iface.do_action(0)
        else:
            item.do_action(0)
    deadline = time.time() + 2.0
    while time.time() < deadline:
        if selected_texts(app) == [text]:
            return
        time.sleep(0.05)
    fail(f"row {text!r} was not selected", app)


def send_key(key):
    x = ctypes.CDLL("libX11.so.6")
    xt = ctypes.CDLL("libXtst.so.6")
    x.XOpenDisplay.restype = ctypes.c_void_p
    x.XStringToKeysym.restype = ctypes.c_ulong
    x.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
    xt.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
    display = ctypes.c_void_p(x.XOpenDisplay(None))
    if not display.value:
        raise RuntimeError("cannot open X display for XTest")
    tree = subprocess.check_output(["xwininfo", "-root", "-tree"], text=True)
    window = None
    for line in tree.splitlines():
        if '"Ozma W6 Channel View"' in line:
            window = int(line.split()[0], 16)
            break
    if window is None:
        raise RuntimeError("window id not found")
    x.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
    x.XSetInputFocus(display, window, 2, 0)
    x.XSync(display, 0)
    keysyms = {"Tab": 0xFF09, "Return": 0xFF0D, "Escape": 0xFF1B}
    keysym = keysyms[key] if key in keysyms else ord(key)
    code = x.XKeysymToKeycode(display, keysym)
    if not code:
        raise RuntimeError(f"no keycode for {key}")
    for pressed in (1, 0):
        xt.XTestFakeKeyEvent(display, code, pressed, 0)
    x.XSync(display, 0)
    x.XCloseDisplay(display)


def assert_control_layout(app):
    """Browser controls first in browser order; shell actions in a separate group."""
    names = button_names(app)
    browser = ["Channel a", "Channel b", "Apply events", "Load older"]
    if names[:4] != browser:
        fail(f"first buttons {names[:4]!r} != browser order {browser!r}", app)
    if names[4:] != ["Open full site", "Disable native view", "Restore native view", "Quit"]:
        fail(f"shell actions not separate after browser controls: {names!r}", app)
    for name, role in [
        ("Channel a", "toggle button"),
        ("Channel b", "toggle button"),
        ("Apply events", "push button"),
        ("Load older", "push button"),
    ]:
        obj = find_by_name(app, name, role)
        if obj is None:
            fail(f"{name!r} must have AT-SPI role {role!r}", app)
    nav = find_by_name(app, "Channels and actions", "filler")
    if nav is None:
        fail("navigation group missing", app)
    nav_buttons = []
    for index in range(nav.get_child_count()):
        child = nav.get_child_at_index(index)
        if child.get_role_name() in ("push button", "toggle button"):
            nav_buttons.append(child.get_name())
    if nav_buttons != ["Channel a", "Channel b", "Apply events"]:
        fail(f"navigation contains non-browser controls: {nav_buttons!r}", app)
    shell = find_by_name(app, "Native view actions", "filler")
    if shell is None:
        fail("separate shell actions group missing", app)
    shell_buttons = []
    for index in range(shell.get_child_count()):
        child = shell.get_child_at_index(index)
        if child.get_role_name() in ("push button", "toggle button"):
            shell_buttons.append(child.get_name())
    if shell_buttons != [
        "Open full site",
        "Disable native view",
        "Restore native view",
        "Quit",
    ]:
        fail(f"shell action group wrong: {shell_buttons!r}", app)


def assert_semantics(app):
    heading = find_by_name(app, "Demo channels")
    if heading is None or heading.get_role_name() != "heading":
        fail(f"heading role wrong: {heading.get_role_name() if heading else None!r}", app)
    status = find_by_name(app, "Ready. Select a channel.")
    if status is None or status.get_role_name() != "status bar":
        fail(
            f"status role wrong: {status.get_role_name() if status else None!r}",
            app,
        )
    description = status.get_description() or ""
    if "aria-live=polite" not in description or "aria-atomic=true" not in description:
        fail(f"status metadata description missing: {description!r}", app)
    messages = list_box(app)
    if messages is None:
        fail("Messages must be an AT-SPI list", app)
    assert_control_layout(app)
    for name in ("Channel a", "Channel b"):
        toggle = find_by_name(app, name, "toggle button")
        if toggle is None:
            fail(f"toggle {name!r} missing", app)
    # Checked state always exposed on channel toggles (true for the active one).
    a = find_by_name(app, "Channel a", "toggle button")
    if "checked" not in states(a) and "checked" not in states(
        find_by_name(app, "Channel b", "toggle button")
    ):
        # On the initial empty shell both are unchecked; that is still a real
        # checked-state property, verified after opening a channel below.
        pass


def main():
    binary = sys.argv[1]
    mode = sys.argv[2] if len(sys.argv) > 2 else "native"
    server = fixture.make_server(0)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    port = server.server_address[1]
    env = {**os.environ, "NO_AT_BRIDGE": "0"}
    proc = subprocess.Popen(
        [binary, "--mode", mode, "--port", str(port)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
    )
    try:
        app = find_app()
        if app is None:
            fail("w6-view did not register on the AT-SPI bus")
        if find_by_name(app, "Ozma W6 Channel View", "frame") is None:
            fail("frame name missing", app)
        assert_semantics(app)
        app = wait_body_focus("w6-view")
        if item_texts(app) != []:
            fail("initial rows should be empty", app)
        if listed := button_names(app):
            if listed[:4] != ["Channel a", "Channel b", "Apply events", "Load older"]:
                fail(f"unexpected button order {listed!r}", app)

        # Keyboard usability: Tab from the body reaches the first toggle,
        # Return activates it. Async loading disables controls, so real GTK
        # focus returns to the body container (not faked on a button).
        send_key("Tab")
        app = wait_button_focus("w6-view", "Channel a")
        send_key("Return")
        app, _ = wait_text("w6-view", "Channel a — loaded 2 messages.")
        app = wait_body_focus("w6-view")
        app = wait_rows("w6-view", ["Ada: a-3", "Ada: a-4"])
        app = wait_checked("w6-view", "a")
        if selected_texts(app) != ["Ada: a-3"]:
            fail(f"initial selection wrong: {selected_texts(app)!r}", app)
        if list(server.requests) != ["/history?channel=a"]:
            fail(f"unexpected requests after open: {server.requests!r}", app)
        # Row content text matches exactly once; rows have empty accessible
        # names like the browser AX listitems and child labels supply text.
        for item in list_items(app):
            if item.get_name() != "":
                fail(f"listitem name should be empty, got {item.get_name()!r}", app)

        # Load older through AT-SPI. The async button is disabled while busy
        # and remains disabled at the end, so real focus is on the body.
        click(app, "Load older")
        app, _ = wait_text("w6-view", "Channel a — 4 messages loaded.")
        app = wait_body_focus("w6-view")
        app = wait_rows(
            "w6-view", ["Ada: a-1", "Ada: a-2", "Ada: a-3", "Ada: a-4"]
        )
        app = wait_checked("w6-view", "a")
        if selected_texts(app) != ["Ada: a-3"]:
            fail(f"selection lost after older: {selected_texts(app)!r}", app)

        # Apply events; async focus returns to body; selection stays on row 3.
        click(app, "Apply events")
        app, _ = wait_text("w6-view", "applied 3 events, sequence 3.")
        app = wait_body_focus("w6-view")
        app = wait_rows(
            "w6-view", ["Ada: a-1", "Ada: a-2", "Ada: a-3-edited", "Ada: a-5"]
        )
        if selected_texts(app) != ["Ada: a-3-edited"]:
            fail(f"selection lost after events: {selected_texts(app)!r}", app)

        # Select another row; selection survives channel switches/cached return.
        select_row(app, "Ada: a-5")
        if selected_texts(app) != ["Ada: a-5"]:
            fail("could not select row 5", app)

        # Native keyboard input switches to uncached B: async -> body focus,
        # checked toggle moves to Channel b.
        send_key("b")
        app, _ = wait_text("w6-view", "Channel b — loaded 2 messages.")
        app = wait_body_focus("w6-view")
        app = wait_rows("w6-view", ["Ada: b-3", "Ada: b-4"])
        app = wait_checked("w6-view", "b")
        requests_before_return = list(server.requests)

        # Cached return 'a' is synchronous in the browser: the button keeps
        # real keyboard focus, is checked, and makes no request.
        send_key("a")
        app, _ = wait_text("w6-view", "Channel a — 4 messages, sequence 3.")
        app = wait_checked("w6-view", "a")
        app = wait_rows(
            "w6-view", ["Ada: a-1", "Ada: a-2", "Ada: a-3-edited", "Ada: a-5"]
        )
        app = wait_button_focus("w6-view", "Channel a")
        if "checked" not in states(find_by_name(app, "Channel a", "toggle button")):
            fail("cached return toggle not checked", app)
        if selected_texts(app) != ["Ada: a-5"]:
            fail(f"selection not preserved per channel: {selected_texts(app)!r}", app)
        if list(server.requests) != requests_before_return:
            fail("cached channel return made a request", app)

        # Safe handoff: no request, stale rows hidden, focus on safe control.
        click(app, "Open full site")
        app, _ = wait_text("w6-view", "Handed off to the full site")
        app = wait_rows("w6-view", [])
        app = wait_button_focus("w6-view", "Restore native view")
        if list(server.requests) != requests_before_return:
            fail("handoff made a request", app)

        # Restore revalidates with an async fresh read -> body focus.
        click(app, "Restore native view")
        app, _ = wait_text("w6-view", "Channel a — loaded 2 messages.")
        app = wait_body_focus("w6-view")
        app = wait_rows("w6-view", ["Ada: a-3", "Ada: a-4"])
        app = wait_checked("w6-view", "a")
        if list(server.requests)[-1] != "/history?channel=a":
            fail(f"restore did not revalidate: {server.requests!r}", app)
        if len(server.requests) != len(requests_before_return) + 1:
            fail(f"unexpected restore request count: {server.requests!r}", app)

        # Disable clears state; browser controls and handoff are disabled,
        # Restore remains an enabled safe keyboard shell control.
        requests_before_disable = list(server.requests)
        click(app, "Disable native view")
        app, _ = wait_text("w6-view", "Native view disabled")
        app = wait_rows("w6-view", [])
        app = wait_button_focus("w6-view", "Restore native view")
        for name in (
            "Channel a",
            "Channel b",
            "Apply events",
            "Load older",
            "Open full site",
            "Disable native view",
        ):
            obj = find_by_name(app, name)
            if obj is not None and "sensitive" in states(obj):
                fail(f"{name!r} should be disabled after disable", app)
        if list(server.requests) != requests_before_disable:
            fail("disable made a request", app)

        # Restore from disable is a synchronous empty shell focused on the
        # first channel toggle.
        click(app, "Restore native view")
        app, _ = wait_text("w6-view", "Native view restored")
        app = wait_rows("w6-view", [])
        app = wait_button_focus("w6-view", "Channel a")

        # Reopen (async -> body) then quit via accessible action; no protocol
        # lines on stdout for GUI actions.
        click(app, "Channel a")
        app, _ = wait_text("w6-view", "Channel a — loaded 2 messages.")
        app = wait_body_focus("w6-view")
        app = find_app()
        click(app, "Quit")
        proc.wait(timeout=5)
        if proc.returncode != 0:
            raise AssertionError(
                f"w6-view exit status {proc.returncode}: {proc.stderr.read()}"
            )
        stdout = proc.stdout.read()
        if stdout:
            raise AssertionError(f"GUI actions must not write protocol stdout: {stdout!r}")
        print(json.dumps({"atspi": True, "keyboard": True, "requests": server.requests}))
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    main()
