# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Ambilight screen-edge backlighting & SignalRGB 2D LED canvas mapper."""

from __future__ import annotations

from typing import Any, Mapping, Sequence


def _clamp_u8(val: float) -> int:
    return max(0, min(255, int(round(val))))


def sample_ambilight_perimeter(
    pixels: Sequence[Sequence[tuple[int, int, int]]],
    *,
    top_leds: int = 16,
    right_leds: int = 9,
    bottom_leds: int = 16,
    left_leds: int = 9,
    prev_leds: list[tuple[int, int, int]] | None = None,
    smoothing: float = 0.35,
    black_bar_threshold: int = 8,
) -> list[tuple[int, int, int]]:
    """Sample screen perimeter into clockwise Ambilight LEDs (top->right->bottom->left)."""
    height = len(pixels)
    width = len(pixels[0]) if height > 0 else 0
    if height == 0 or width == 0:
        return [(0, 0, 0)] * (top_leds + right_leds + bottom_leds + left_leds)

    # Detect horizontal letterbox black bars at top/bottom
    top_y = 0
    while top_y < height // 3:
        row = pixels[top_y]
        if any(max(r, g, b) > black_bar_threshold for r, g, b in row):
            break
        top_y += 1

    bottom_y = height - 1
    while bottom_y > (2 * height) // 3:
        row = pixels[bottom_y]
        if any(max(r, g, b) > black_bar_threshold for r, g, b in row):
            break
        bottom_y -= 1

    usable_h = max(1, bottom_y - top_y + 1)

    def _avg_box(x0: int, y0: int, x1: int, y1: int) -> tuple[int, int, int]:
        x0c, x1c = max(0, x0), min(width, max(x0 + 1, x1))
        y0c, y1c = max(0, y0), min(height, max(y0 + 1, y1))
        sr = sg = sb = count = 0
        for yy in range(y0c, y1c):
            row = pixels[yy]
            for xx in range(x0c, x1c):
                r, g, b = row[xx]
                sr += r
                sg += g
                sb += b
                count += 1
        if count == 0:
            return (0, 0, 0)
        return (sr // count, sg // count, sb // count)

    depth_x = max(1, width // 12)
    depth_y = max(1, usable_h // 10)
    leds: list[tuple[int, int, int]] = []

    for i in range(max(0, top_leds)):
        x0 = (i * width) // max(1, top_leds)
        x1 = ((i + 1) * width) // max(1, top_leds)
        leds.append(_avg_box(x0, top_y, x1, top_y + depth_y))

    for i in range(max(0, right_leds)):
        y0 = top_y + (i * usable_h) // max(1, right_leds)
        y1 = top_y + ((i + 1) * usable_h) // max(1, right_leds)
        leds.append(_avg_box(width - depth_x, y0, width, y1))

    for i in range(max(0, bottom_leds)):
        idx = bottom_leds - 1 - i
        x0 = (idx * width) // max(1, bottom_leds)
        x1 = ((idx + 1) * width) // max(1, bottom_leds)
        leds.append(_avg_box(x0, bottom_y - depth_y + 1, x1, bottom_y + 1))

    for i in range(max(0, left_leds)):
        idx = left_leds - 1 - i
        y0 = top_y + (idx * usable_h) // max(1, left_leds)
        y1 = top_y + ((idx + 1) * usable_h) // max(1, left_leds)
        leds.append(_avg_box(0, y0, depth_x, y1))

    if prev_leds and len(prev_leds) == len(leds):
        alpha = max(0.0, min(1.0, smoothing))
        leds = [
            (
                _clamp_u8((1.0 - alpha) * nr + alpha * pr),
                _clamp_u8((1.0 - alpha) * ng + alpha * pg),
                _clamp_u8((1.0 - alpha) * nb + alpha * pb),
            )
            for (nr, ng, nb), (pr, pg, pb) in zip(leds, prev_leds)
        ]

    return leds


def encode_adalight_packet(leds: Sequence[tuple[int, int, int]]) -> bytes:
    """Encode LEDs into an Adalight (`Ada` + count + checksum + RGB) serial frame."""
    n = max(1, len(leds))
    hi = ((n - 1) >> 8) & 0xFF
    lo = (n - 1) & 0xFF
    chk = hi ^ lo ^ 0x55
    body = bytearray(6 + len(leds) * 3)
    body[0:3] = b"Ada"
    body[3], body[4], body[5] = hi, lo, chk
    for idx, (r, g, b) in enumerate(leds):
        off = 6 + idx * 3
        body[off], body[off + 1], body[off + 2] = _clamp_u8(r), _clamp_u8(g), _clamp_u8(b)
    return bytes(body)


def encode_wled_warls_packet(leds: Sequence[tuple[int, int, int]], *, timeout_sec: int = 2) -> bytes:
    """Encode LEDs into a WLED DRGB UDP realtime packet (`[2, timeout, r0, g0, b0, ...]`)."""
    body = bytearray(2 + len(leds) * 3)
    body[0] = 2  # DRGB protocol
    body[1] = max(1, min(255, int(timeout_sec)))
    for idx, (r, g, b) in enumerate(leds):
        off = 2 + idx * 3
        body[off], body[off + 1], body[off + 2] = _clamp_u8(r), _clamp_u8(g), _clamp_u8(b)
    return bytes(body)


def evaluate_signalrgb_canvas(
    devices: list[Mapping[str, Any]],
    *,
    canvas_w: float,
    canvas_h: float,
    effect: str = "rainbow_wave",
    phase: float = 0.0,
) -> dict[str, list[tuple[int, int, int]]]:
    """Evaluate a 2D SignalRGB-style LED canvas across positioned RGB devices."""
    import math

    w = max(1.0, float(canvas_w))
    h = max(1.0, float(canvas_h))
    out: dict[str, list[tuple[int, int, int]]] = {}
    for dev in devices:
        dev_id = str(dev.get("id") or "rgb-dev")
        leds = dev.get("leds") or []
        colors: list[tuple[int, int, int]] = []
        for pt in leds:
            nx = max(0.0, min(1.0, float(pt.get("x", 0.0)) / w))
            ny = max(0.0, min(1.0, float(pt.get("y", 0.0)) / h))
            if effect == "solid":
                c = dev.get("color") or [255, 255, 255]
                colors.append((_clamp_u8(c[0]), _clamp_u8(c[1]), _clamp_u8(c[2])))
            else:
                angle = (nx + ny * 0.5 + phase) * 2.0 * math.pi
                r = _clamp_u8(127.5 + 127.5 * math.sin(angle))
                g = _clamp_u8(127.5 + 127.5 * math.sin(angle + 2.094))
                b = _clamp_u8(127.5 + 127.5 * math.sin(angle + 4.188))
                colors.append((r, g, b))
        out[dev_id] = colors
    return out
