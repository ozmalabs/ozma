# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Tests for Phase 1 parity: AutoHotkey, Ambilight, SignalRGB, Twinkle Tray, and CoolerControl."""

from __future__ import annotations

import sys
from pathlib import Path

from fastapi import FastAPI
from fastapi.testclient import TestClient

_CONTROLLER_DIR = Path(__file__).resolve().parents[3] / "controller"
if str(_CONTROLLER_DIR) not in sys.path:
    sys.path.insert(0, str(_CONTROLLER_DIR))

from ambilight import (  # noqa: E402
    encode_adalight_packet,
    encode_wled_warls_packet,
    evaluate_signalrgb_canvas,
    sample_ambilight_perimeter,
)
from cooling_control import evaluate_fan_curve  # noqa: E402
from hardware_parity_api import build_hardware_parity_router  # noqa: E402
from macro_rules import expand_hotstring, parse_ahk_script  # noqa: E402
from twinkle_ddc import resolve_scheduled_brightness  # noqa: E402


def test_ahk_hotif_hotstrings_and_expansion() -> None:
    script = """
    ; Global hotstring
    ::btw::by the way

    #HotIf ahk_exe code.exe
    ^!k::Send("ok")
    #HotIf
    #Space::Launcher
    """
    parsed = parse_ahk_script(script)
    assert len(parsed.hotstrings) == 1
    assert parsed.hotstrings[0].trigger == "btw"
    assert expand_hotstring("hello btw", parsed.hotstrings) == "hello by the way"

    assert len(parsed.hotkeys) == 2
    assert parsed.hotkeys[0].hotkey == "Ctrl+Alt+k"
    assert parsed.hotkeys[0].matches(app_id="code.exe", title="main.py")
    assert not parsed.hotkeys[0].matches(app_id="firefox.exe", title="main.py")
    assert parsed.hotkeys[1].hotkey == "Win+Space"
    assert parsed.hotkeys[1].matches(app_id="anything.exe")


def test_ambilight_sampling_packets_and_signalrgb_canvas() -> None:
    # 6x4 image: top/bottom black bars (letterbox), middle red/blue
    frame = [
        [(0, 0, 0)] * 4,
        [(255, 0, 0), (255, 0, 0), (0, 0, 255), (0, 0, 255)],
        [(255, 0, 0), (255, 0, 0), (0, 0, 255), (0, 0, 255)],
        [(0, 0, 0)] * 4,
    ]
    leds = sample_ambilight_perimeter(frame, top_leds=2, right_leds=1, bottom_leds=2, left_leds=1)
    assert len(leds) == 6
    assert leds[0] == (255, 0, 0)
    assert leds[1] == (0, 0, 255)

    ada = encode_adalight_packet(leds)
    assert ada[:3] == b"Ada"
    assert len(ada) == 6 + 6 * 3

    wled = encode_wled_warls_packet(leds)
    assert wled[0] == 2
    assert len(wled) == 2 + 6 * 3

    canvas = evaluate_signalrgb_canvas(
        [{"id": "ram-1", "leds": [{"x": 10, "y": 50}, {"x": 90, "y": 50}]}],
        canvas_w=100,
        canvas_h=100,
        effect="rainbow_wave",
    )
    assert len(canvas["ram-1"]) == 2
    assert canvas["ram-1"][0] != canvas["ram-1"][1]


def test_twinkle_schedule_idle_and_cooling_hysteresis() -> None:
    sched = [{"time": "08:00", "brightness": 85}, {"time": "21:00", "brightness": 35}]
    day = resolve_scheduled_brightness(
        sched, "14:30", monitor_offsets={"DP-1": 0, "HDMI-1": -10}
    )
    assert day["base_brightness"] == 85
    assert day["per_monitor"] == {"DP-1": 85, "HDMI-1": 75}

    night_idle = resolve_scheduled_brightness(
        sched, "22:00", idle_seconds=300, idle_timeout_sec=120, idle_dim_percent=15
    )
    assert night_idle["idle_dimmed"] is True
    assert night_idle["base_brightness"] == 15

    curve = [(30.0, 20.0), (60.0, 50.0), (80.0, 100.0)]
    step1 = evaluate_fan_curve(curve, [60.0, 45.0], prev_duty_pct=20.0, max_step_up_pct=15.0)
    assert step1["effective_temp_c"] == 60.0
    assert step1["duty_pct"] == 35.0  # clamped by max_step_up_pct=15

    # Hysteresis holds 60.0C when temp only dropped by 1.0C (<2.0C)
    step2 = evaluate_fan_curve(
        curve, [59.0, 44.0], prev_duty_pct=35.0, prev_temp_c=60.0, hysteresis_c=2.0
    )
    assert step2["effective_temp_c"] == 60.0


def test_hardware_parity_rest_api() -> None:
    app = FastAPI()
    app.include_router(build_hardware_parity_router())
    client = TestClient(app)

    ahk = client.post("/api/v1/hardware-parity/ahk/import", json={"script": "::omw::on my way\n^j::Save"})
    assert ahk.status_code == 200
    assert ahk.json()["hotstrings"][0]["replacement"] == "on my way"

    cool = client.post(
        "/api/v1/hardware-parity/cooling/evaluate",
        json={"points": [[30, 20], [70, 90]], "sensor_temps_c": [50], "zero_rpm_below_c": 40},
    )
    assert cool.status_code == 200
    assert cool.json()["duty_pct"] == 55.0
