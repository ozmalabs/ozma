"""Exercise the OzmaDisclosure component in a page that already has it loaded."""

import argparse
import json
import subprocess
from pathlib import Path

from playwright.sync_api import Error as PlaywrightError
from playwright.sync_api import sync_playwright
from subpacks import digest

HERE = Path(__file__).resolve().parent
SOURCE = HERE / "components" / "disclosure.js"
ROOT_ID = "ozma-disclosure-exercise"
BUTTON_TEXT = "Toggle details"
PANEL_TEXT = "Disclosure panel content"
EXPECTED_CALLS = [True, False, True, False, True]
HTML = "<!doctype html><html><head><meta charset=\"utf-8\"></head><body></body></html>"


def _check(condition, message):
    if not condition:
        raise AssertionError(message)


def _mount(page):
    return page.evaluate(
        """() => {
          const old = document.getElementById("ozma-disclosure-exercise");
          if (old) old.remove();
          const parent = document.body || document.documentElement;
          const root = document.createElement("div");
          root.id = "ozma-disclosure-exercise";
          parent.appendChild(root);
          const calls = [];
          const observations = [];
          window.__ozmaDisclosureExercise = { calls: calls, observations: observations, disclosure: null };
          try {
            window.__ozmaDisclosureExercise.disclosure = window.OzmaDisclosure.create(root, function (state) {
              calls.push(state);
              const button = root.querySelector("button");
              const panel = root.querySelector('[role="region"]');
              const wrapper = root.firstElementChild;
              observations.push({
                state: state,
                expanded: button ? button.getAttribute("aria-expanded") : null,
                hidden: panel ? panel.hidden : null,
                open: wrapper ? wrapper.dataset.open : null
              });
            });
          } catch (error) {
            return { mounted: false, error: String(error) };
          }
          return { mounted: true, error: null };
        }"""
    )


def _snapshot(page):
    return page.evaluate(
        """() => {
          const root = document.getElementById("ozma-disclosure-exercise");
          const experiment = window.__ozmaDisclosureExercise || { calls: [], observations: [] };
          const calls = experiment.calls.slice();
          const observations = experiment.observations.slice();
          if (!root) {
            return { error: "missing root", calls: calls, observations: observations };
          }
          const button = root.querySelector("button");
          const panel = root.querySelector('[role="region"]');
          const wrapper = root.firstElementChild;
          const disclosure = experiment.disclosure;
          return {
            error: null,
            button: button ? {
              tag: button.tagName.toLowerCase(),
              text: button.textContent,
              type: button.getAttribute("type"),
              id: button.id,
              expanded: button.getAttribute("aria-expanded"),
              controls: button.getAttribute("aria-controls")
            } : null,
            panel: panel ? {
              text: panel.textContent,
              id: panel.id,
              role: panel.getAttribute("role"),
              labelledby: panel.getAttribute("aria-labelledby"),
              hidden: panel.hidden,
              hidden_attr: panel.hasAttribute("hidden")
            } : null,
            wrapper: wrapper ? {
              tag: wrapper.tagName.toLowerCase(),
              open: wrapper.dataset.open
            } : null,
            active: document.activeElement === button,
            is_open: disclosure && typeof disclosure.isOpen === "function" ? disclosure.isOpen() : null,
            calls: calls,
            observations: observations
          };
        }"""
    )


def _focus(page):
    page.evaluate(
        """() => {
          const root = document.getElementById("ozma-disclosure-exercise");
          const button = root ? root.querySelector("button") : null;
          if (button) button.focus();
        }"""
    )


def _record(steps, name, page):
    state = _snapshot(page)
    steps.append({"step": name, "state": state})
    return state


def _assert_state(state, name, expanded, calls, focused=None):
    if state.get("error"):
        raise AssertionError(f"{name}: {state['error']}")
    button = state.get("button") or {}
    panel = state.get("panel") or {}
    wrapper = state.get("wrapper") or {}
    expected_expanded = "true" if expanded else "false"

    _check(button.get("tag") == "button", f"{name}: button tag {button.get('tag')!r}")
    _check(button.get("text") == BUTTON_TEXT, f"{name}: button text {button.get('text')!r}")
    _check(button.get("type") == "button", f"{name}: button type {button.get('type')!r}")
    _check(button.get("expanded") == expected_expanded,
           f"{name}: aria-expanded {button.get('expanded')!r} != {expected_expanded!r}")
    _check(panel.get("text") == PANEL_TEXT, f"{name}: panel text {panel.get('text')!r}")
    _check(panel.get("role") == "region", f"{name}: panel role {panel.get('role')!r}")
    _check(panel.get("hidden") == (not expanded), f"{name}: panel hidden {panel.get('hidden')!r}")
    _check(panel.get("hidden_attr") == (not expanded),
           f"{name}: panel hidden attribute {panel.get('hidden_attr')!r}")
    _check(bool(button.get("id")) and panel.get("labelledby") == button.get("id"),
           f"{name}: aria-labelledby {panel.get('labelledby')!r} != button id {button.get('id')!r}")
    _check(bool(panel.get("id")) and button.get("controls") == panel.get("id"),
           f"{name}: aria-controls {button.get('controls')!r} != panel id {panel.get('id')!r}")
    _check(wrapper.get("open") == expected_expanded,
           f"{name}: wrapper data-open {wrapper.get('open')!r} != {expected_expanded!r}")
    _check(state.get("is_open") == expanded, f"{name}: isOpen() {state.get('is_open')!r} != {expanded!r}")
    _check(state.get("calls") == calls, f"{name}: callback calls {state.get('calls')!r} != {calls!r}")
    if focused is not None:
        _check(state.get("active") == focused, f"{name}: button focus {state.get('active')!r} != {focused!r}")

    observations = state.get("observations") or []
    _check(len(observations) == len(calls),
           f"{name}: observed callbacks {len(observations)} != {len(calls)}")
    for index, observation in enumerate(observations):
        expected = calls[index]
        expected_text = "true" if expected else "false"
        _check(observation.get("state") == expected,
               f"{name}: callback {index} state {observation.get('state')!r} != {expected!r}")
        _check(observation.get("expanded") == expected_text,
               f"{name}: callback {index} saw aria-expanded {observation.get('expanded')!r}")
        _check(observation.get("hidden") == (not expected),
               f"{name}: callback {index} saw hidden {observation.get('hidden')!r}")
        _check(observation.get("open") == expected_text,
               f"{name}: callback {index} saw data-open {observation.get('open')!r}")


def _click(page):
    try:
        page.locator("#" + ROOT_ID + " button").click(timeout=3000)
        return {"clicked": True, "error": None}
    except PlaywrightError as error:
        return {"clicked": False, "error": type(error).__name__}


def exercise(page):
    """Run deterministic disclosure interactions and return a JSON-serializable trace."""
    mount = _mount(page)
    _check(mount.get("mounted"), f"mount failed: {mount.get('error')}")

    steps = []
    state = _record(steps, "mount", page)
    _assert_state(state, "mount", False, [])

    _focus(page)
    state = _record(steps, "focus", page)
    _assert_state(state, "focus", False, [], focused=True)

    page.keyboard.press("Enter")
    state = _record(steps, "enter_open", page)
    _assert_state(state, "enter_open", True, [True], focused=True)

    page.keyboard.press("Space")
    state = _record(steps, "space_close", page)
    _assert_state(state, "space_close", False, [True, False], focused=True)

    page.keyboard.press("Space")
    state = _record(steps, "space_open", page)
    _assert_state(state, "space_open", True, [True, False, True], focused=True)

    click_action = _click(page)
    _check(click_action == {"clicked": True, "error": None},
           f"click failed: {click_action.get('error')}")
    steps[-1]["action"] = {"click": click_action}
    state = _record(steps, "click_close", page)
    _assert_state(state, "click_close", False, [True, False, True, False])

    _focus(page)
    page.keyboard.press("Enter")
    state = _record(steps, "enter_open_again", page)
    _assert_state(state, "enter_open_again", True, EXPECTED_CALLS, focused=True)

    final_state = state
    _check(final_state.get("calls") == EXPECTED_CALLS,
           f"callback order {final_state.get('calls')!r} != {EXPECTED_CALLS!r}")
    _check(len(final_state.get("observations") or []) == len(EXPECTED_CALLS),
           "unexpected number of callbacks")

    button = final_state.get("button") or {}
    panel = final_state.get("panel") or {}
    return {
        "ok": True,
        "checks": {
            "text": button.get("text") == BUTTON_TEXT and panel.get("text") == PANEL_TEXT,
            "keyboard": final_state.get("calls") == EXPECTED_CALLS,
            "aria": (
                button.get("expanded") == "true"
                and panel.get("role") == "region"
                and panel.get("labelledby") == button.get("id")
                and button.get("controls") == panel.get("id")
            ),
            "callback_order": (
                final_state.get("calls") == EXPECTED_CALLS
                and len(final_state.get("observations") or []) == len(EXPECTED_CALLS)
            ),
        },
        "labels": {
            "button": button.get("text"),
            "panel": panel.get("text"),
            "button_id": button.get("id"),
            "panel_id": panel.get("id"),
        },
        "callback_calls": final_state.get("calls"),
        "callback_observations": final_state.get("observations"),
        "steps": steps,
    }


def _run_source(browser, label, source):
    page = browser.new_page()
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    try:
        page.set_content(HTML)
        page.add_script_tag(content=source)
        if errors:
            raise AssertionError(f"{label}: script error: {errors}")
        report = exercise(page)
        if report.get("ok") is not True:
            raise AssertionError(f"{label}: exercise returned {report!r}")
        return report
    finally:
        page.close()


def _variants(esbuild):
    original = SOURCE.read_text(encoding="utf-8")
    bundled = subprocess.check_output(
        [esbuild, str(SOURCE), "--minify", "--bundle", "--format=iife"],
        text=True,
    )
    return {"original": original, "minified_bundle": bundled}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--chrome", required=True)
    parser.add_argument("--esbuild", required=True)
    args = parser.parse_args()

    variants = _variants(args.esbuild)
    report = {
        "ok": True,
        "esbuild": subprocess.check_output([args.esbuild, "--version"], text=True).strip(),
        "variants": {name: {"bytes": len(source.encode("utf-8")), "digest": digest(source.encode())}
                     for name, source in variants.items()},
        "engines": {},
    }
    reference = None
    with sync_playwright() as pw:
        for engine in ("chromium", "firefox"):
            options = {"executable_path": args.chrome} if engine == "chromium" else {}
            browser = getattr(pw, engine).launch(**options)
            try:
                results = {}
                baseline = None
                for name, source in variants.items():
                    result = _run_source(browser, f"{engine}/{name}", source)
                    results[name] = result
                    if baseline is None:
                        baseline = result
                    elif result != baseline:
                        raise AssertionError(f"{engine}: {name} behavior differs from original")
                    if reference is None:
                        reference = result
                    elif result != reference:
                        raise AssertionError(f"{engine}/{name} behavior differs between engines")
                report["engines"][engine] = {
                    "version": browser.version,
                    "results": results,
                }
                # A controlled counterexample: an instrumented global produces
                # exactly the same boolean but records an observable call.
                calls = {}
                for name, source in variants.items():
                    page = browser.new_page()
                    page.add_script_tag(content='''
                        window.booleanCalls = 0;
                        const originalBoolean = window.Boolean;
                        window.Boolean = new Proxy(originalBoolean, {
                            apply(target, receiver, args) {
                                window.booleanCalls += 1;
                                return Reflect.apply(target, receiver, args);
                            }
                        });
                    ''')
                    page.add_script_tag(content=source)
                    calls[name] = page.evaluate('''() => {
                        const panel = OzmaDisclosure.create(document.createElement('div'), () => {});
                        window.booleanCalls = 0;
                        panel.toggle();
                        if (!panel.isOpen()) throw Error('toggle failed');
                        return window.booleanCalls;
                    }''')
                    page.close()
                if calls != {"original": 1, "minified_bundle": 0}:
                    raise AssertionError(calls)
                report["engines"][engine]["observable_boolean_calls"] = calls
            finally:
                browser.close()

    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
