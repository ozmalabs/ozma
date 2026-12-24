"""Exercise the OzmaPager component in a page that already has it loaded."""

from playwright.sync_api import Error as PlaywrightError

ROOT_ID = "ozma-pager-exercise"
EXPECTED_CALLS = [2, 3, 2, 1, 3, 2]


def _mount(page):
    return page.evaluate(
        """() => {
          const old = document.getElementById("ozma-pager-exercise");
          if (old) old.remove();
          const parent = document.body || document.documentElement;
          const root = document.createElement("div");
          root.id = "ozma-pager-exercise";
          parent.appendChild(root);
          const calls = [];
          window.__ozmaPagerExercise = { calls: calls, pager: null };
          try {
            window.__ozmaPagerExercise.pager = window.OzmaPager.create(root, function (page) {
              calls.push(page);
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
          const root = document.getElementById("ozma-pager-exercise");
          const experiment = window.__ozmaPagerExercise || { calls: [] };
          if (!root) {
            return {
              error: "missing root",
              status: null,
              buttons: [],
              calls: experiment.calls.slice(),
            };
          }
          const nav = root.querySelector("nav");
          const status = root.querySelector('[role="status"]');
          const buttons = [...root.querySelectorAll("button")].map(function (button) {
            return {
              text: button.textContent,
              disabled: button.disabled,
              type: button.getAttribute("type"),
              aria_label: button.getAttribute("aria-label"),
            };
          });
          return {
            error: null,
            nav: nav ? nav.tagName.toLowerCase() : null,
            nav_label: nav ? nav.getAttribute("aria-label") : null,
            status: status ? status.textContent : null,
            status_role: status ? status.getAttribute("role") : null,
            status_live: status ? status.getAttribute("aria-live") : null,
            buttons: buttons,
            calls: experiment.calls.slice(),
          };
        }"""
    )


def _render(page, value, count):
    return page.evaluate(
        """args => {
          const experiment = window.__ozmaPagerExercise;
          try {
            const result = experiment.pager.render(args.page, args.total);
            return { returned: result === undefined ? null : result, error: null };
          } catch (error) {
            return { returned: null, error: String(error) };
          }
        }""",
        {"page": value, "total": count},
    )


def _focus(page, index):
    page.evaluate(
        """index => {
          const root = document.getElementById("ozma-pager-exercise");
          const buttons = root ? root.querySelectorAll("button") : [];
          if (buttons[index]) buttons[index].focus();
        }""",
        index,
    )


def _click(page, index):
    try:
        page.locator("#" + ROOT_ID + " button").nth(index).click(timeout=3000)
        return {"clicked": True, "error": None}
    except PlaywrightError as error:
        return {"clicked": False, "error": type(error).__name__}


def _record(steps, name, page, action=None):
    state = _snapshot(page)
    entry = {"step": name, "state": state}
    if action is not None:
        entry["action"] = action
    steps.append(entry)
    return state


def _expected_buttons(prev_disabled, next_disabled):
    return [
        {
            "text": "Previous",
            "disabled": prev_disabled,
            "type": "button",
            "aria_label": None,
        },
        {
            "text": "Next",
            "disabled": next_disabled,
            "type": "button",
            "aria_label": None,
        },
    ]


def _matches(state, status, prev_disabled, next_disabled, calls):
    return (
        state.get("status") == status
        and state.get("buttons") == _expected_buttons(prev_disabled, next_disabled)
        and state.get("calls") == calls
    )


def exercise(page):
    """Run deterministic pager interactions and return a JSON-serializable trace."""
    mount = _mount(page)
    if not mount["mounted"]:
        return {
            "ok": False,
            "mount": mount,
            "checks": {},
            "labels": {},
            "callback_calls": [],
            "steps": [],
        }

    steps = []
    mount_state = _record(steps, "mount", page)

    start_action = _render(page, 1, 3)
    start_state = _record(steps, "render_start", page, {"render": start_action})

    _focus(page, 0)
    page.keyboard.press("Enter")
    page.keyboard.press("Space")
    first_boundary_state = _record(steps, "first_boundary_keys", page)

    _focus(page, 1)
    page.keyboard.press("Enter")
    next_one_state = _record(steps, "next_enter_1", page)

    _focus(page, 1)
    page.keyboard.press("Enter")
    next_two_state = _record(steps, "next_enter_2", page)

    page.keyboard.press("Enter")
    last_enter_state = _record(steps, "last_boundary_enter", page)

    page.keyboard.press("Space")
    last_space_state = _record(steps, "last_boundary_space", page)

    _focus(page, 0)
    page.keyboard.press("Enter")
    prev_enter_state = _record(steps, "prev_enter", page)

    _focus(page, 0)
    page.keyboard.press("Space")
    prev_space_state = _record(steps, "prev_space", page)

    page.keyboard.press("Enter")
    first_again_enter = _record(steps, "first_boundary_again_enter", page)

    page.keyboard.press("Space")
    first_again_space = _record(steps, "first_boundary_again_space", page)

    middle_action = _render(page, 2, 4)
    middle_state = _record(steps, "render_middle", page, {"render": middle_action})

    _focus(page, 1)
    page.keyboard.press("Space")
    next_space_state = _record(steps, "next_space", page)

    click_action = _click(page, 0)
    prev_click_state = _record(steps, "prev_click", page, {"click": click_action})

    last_action = _render(page, 4, 4)
    last_state = _record(steps, "render_last", page, {"render": last_action})

    high_action = _render(page, 5, 4)
    high_state = _record(steps, "render_clamp_high", page, {"render": high_action})

    low_action = _render(page, 0, 4)
    low_state = _record(steps, "render_clamp_low", page, {"render": low_action})

    single_action = _render(page, 2, 1)
    single_state = _record(steps, "render_single", page, {"render": single_action})

    _focus(page, 1)
    page.keyboard.press("Enter")
    page.keyboard.press("Space")
    single_boundary_state = _record(steps, "single_boundary_keys", page)

    final_state = _snapshot(page)

    checks = {
        "mount": _matches(mount_state, "Page 1 of 1", True, True, []),
        "labels": (
            start_state.get("status") == "Page 1 of 3"
            and start_state.get("nav_label") == "Pagination"
            and [b["text"] for b in start_state.get("buttons", [])] == ["Previous", "Next"]
        ),
        "status_roles": (
            start_state.get("status_role") == "status"
            and start_state.get("status_live") == "polite"
            and start_state.get("nav") == "nav"
        ),
        "start_render": _matches(start_state, "Page 1 of 3", True, False, []),
        "first_boundary": _matches(first_boundary_state, "Page 1 of 3", True, False, []),
        "keyboard_next_enter": (
            _matches(next_one_state, "Page 2 of 3", False, False, [2])
            and _matches(next_two_state, "Page 3 of 3", False, True, [2, 3])
        ),
        "last_boundary": (
            _matches(last_enter_state, "Page 3 of 3", False, True, [2, 3])
            and _matches(last_space_state, "Page 3 of 3", False, True, [2, 3])
        ),
        "keyboard_prev": (
            _matches(prev_enter_state, "Page 2 of 3", False, False, [2, 3, 2])
            and _matches(prev_space_state, "Page 1 of 3", True, False, [2, 3, 2, 1])
        ),
        "first_boundary_again": (
            _matches(first_again_enter, "Page 1 of 3", True, False, [2, 3, 2, 1])
            and _matches(first_again_space, "Page 1 of 3", True, False, [2, 3, 2, 1])
        ),
        "render_no_callback": (
            middle_action == {"returned": {"page": 2, "total": 4}, "error": None}
            and middle_state.get("calls") == [2, 3, 2, 1]
            and last_action == {"returned": {"page": 4, "total": 4}, "error": None}
            and last_state.get("calls") == EXPECTED_CALLS
        ),
        "next_space": _matches(next_space_state, "Page 3 of 4", False, False, [2, 3, 2, 1, 3]),
        "prev_click": (
            click_action == {"clicked": True, "error": None}
            and _matches(prev_click_state, "Page 2 of 4", False, False, EXPECTED_CALLS)
        ),
        "clamping": (
            _matches(last_state, "Page 4 of 4", False, True, EXPECTED_CALLS)
            and high_action == {"returned": {"page": 4, "total": 4}, "error": None}
            and _matches(high_state, "Page 4 of 4", False, True, EXPECTED_CALLS)
            and low_action == {"returned": {"page": 1, "total": 4}, "error": None}
            and _matches(low_state, "Page 1 of 4", True, False, EXPECTED_CALLS)
        ),
        "single_page": (
            single_action == {"returned": {"page": 1, "total": 1}, "error": None}
            and _matches(single_state, "Page 1 of 1", True, True, EXPECTED_CALLS)
            and _matches(single_boundary_state, "Page 1 of 1", True, True, EXPECTED_CALLS)
        ),
        "callback_count": final_state.get("calls") == EXPECTED_CALLS,
    }

    start_buttons = start_state.get("buttons", [])
    return {
        "ok": all(checks.values()),
        "checks": checks,
        "labels": {
            "nav": start_state.get("nav_label"),
            "status": start_state.get("status"),
            "previous": start_buttons[0]["text"] if len(start_buttons) > 0 else None,
            "next": start_buttons[1]["text"] if len(start_buttons) > 1 else None,
        },
        "callback_calls": final_state.get("calls", []),
        "steps": steps,
    }
