#!/usr/bin/env python3
"""Unit tests for the J12 rendered-terminal comparison harness.

These tests are offline/privacy-preserving: they do not spawn Copilot, do not
contact a network, and write no transcript or raw terminal artifacts.  They
exercise arm/flag parsing, synthetic Unicode/code replies, pyte snapshot
region separation, style/cursor comparison, raw stream normalization and
artifact sanitization.
"""

from __future__ import annotations

import json
import sys
import unittest
import unicodedata
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

import render_compare as rc  # noqa: E402


def load_pyte():
    if rc.DEFAULT_PYTE_PATH.is_dir():
        if str(rc.DEFAULT_PYTE_PATH) not in sys.path:
            sys.path.insert(0, str(rc.DEFAULT_PYTE_PATH))
    import pyte

    return pyte


def display_width(text: str) -> int:
    width = 0
    for char in text:
        if unicodedata.combining(char):
            continue
        width += 2 if unicodedata.east_asian_width(char) in ("W", "F") else 1
    return width


def build_screen(
    pyte,
    rows: list[tuple[str, str]],
    *,
    cols: int = 64,
    lines: int = 16,
    cursor_x: int = 2,
    cursor_y: int = 13,
    border: bool = True,
):
    screen = pyte.Screen(cols, lines)
    hist = pyte.HistoryScreen(cols, lines, history=64)
    stream = pyte.Stream(screen)
    hist_stream = pyte.Stream(hist)
    for y, (text, color) in enumerate(rows[:lines]):
        seq = f"\x1b[{y + 1};1H"
        if color:
            seq += color + text + "\x1b[0m"
        else:
            seq += text
        if border and y < lines - 2:
            seq += f"\x1b[{y + 1};{cols}H┃"
        stream.feed(seq)
        hist_stream.feed(seq)
    cursor_seq = f"\x1b[{cursor_y + 1};{cursor_x + 1}H"
    stream.feed(cursor_seq)
    hist_stream.feed(cursor_seq)
    return screen, hist, stream, hist_stream


def reply_rows(turn: int, expected: list[dict], *, color_override=None):
    rows = []
    for index, item in enumerate(expected):
        prefix = "● " if index == 0 and item["kind"] == "message" else "   "
        text = prefix + item["text"]
        if item["kind"] == "code":
            color = "\x1b[36m" if index % 2 == 0 else "\x1b[33m"
        elif item["kind"] == "marker":
            color = "\x1b[32m"
        else:
            color = ""
        if color_override and color_override.get(index) is not None:
            color = color_override[index]
        rows.append((text, color))
    rows.append((" / dynamic status line   claude-sonnet-4.6", "\x1b[90m"))
    rows.append(("", ""))
    rows.append(("", ""))
    return rows


class TestArmAndCliParsing(unittest.TestCase):
    def test_default_and_extra_v8_flags(self):
        self.assertEqual(
            rc.parse_arm_specs(),
            [("default", []), ("optimize", ["--optimize-for-size"])],
        )
        arms = rc.parse_arm_specs(
            ["--max-old-space-size=512 --no-lazy", "--predictable"]
        )
        self.assertEqual(arms[0], ("default", []))
        self.assertEqual(arms[1], ("optimize", ["--optimize-for-size"]))
        self.assertEqual(
            arms[2],
            ("extra_1", ["--max-old-space-size=512", "--no-lazy"]),
        )
        self.assertEqual(arms[3], ("extra_2", ["--predictable"]))

    def test_cli_accepts_dash_valued_extra_flag_with_space(self):
        argv = [
            "--extra-v8-flags",
            "--max-old-space-size=512",
            "--turns",
            "5",
            "--in-netns",
        ]
        self.assertEqual(
            rc.normalize_cli_argv(argv),
            [
                "--extra-v8-flags=--max-old-space-size=512",
                "--turns",
                "5",
                "--in-netns",
            ],
        )

    def test_cli_preserves_equals_form(self):
        argv = ["--extra-v8-flags=--optimize-for-size --no-lazy"]
        self.assertEqual(rc.normalize_cli_argv(argv), argv)


class TestSyntheticReply(unittest.TestCase):
    def test_turns_include_unicode_code_fences_and_markers(self):
        for turn in range(6):
            spec = rc.reply_spec(turn)
            text = spec["text"]
            self.assertIn(f"Here is turn {turn}", text)
            self.assertIn("café", text)
            self.assertIn("日本語", text)
            self.assertIn("Ελληνικά", text)
            self.assertIn("emoji 🚀", text)
            self.assertIn("```ts", text)
            self.assertIn(f"export interface Result{turn}", text)
            self.assertIn(f"Summary line for turn {turn}", text)
            self.assertIn(f"ENDREPLY{turn:04d}", text)
            kinds = [item["kind"] for item in spec["expected"]]
            self.assertEqual(kinds.count("marker"), 1)
            self.assertGreaterEqual(kinds.count("code"), 8)
            self.assertGreaterEqual(
                sum(
                    1
                    for item in spec["expected"]
                    if any(ord(ch) > 127 for ch in item["text"])
                ),
                6,
            )

    def test_expected_lines_fit_terminal_widths_without_wrap(self):
        for turn in range(6):
            for item in rc.expected_visible_lines(turn):
                # TUI adds up to three display columns of prefix/indent and one
                # right border column; resized comparison width is 80 columns.
                self.assertLessEqual(
                    display_width(("● " if item["kind"] == "message" else "   ") + item["text"]),
                    74,
                    msg=f"line too wide for resize geometry: {item['text']!r}",
                )

    def test_synthetic_reply_is_deterministic(self):
        self.assertEqual(rc.synthetic_reply(3), rc.synthetic_reply(3))
        self.assertEqual(rc.synthetic_reply(None), "OK")
        self.assertNotEqual(rc.synthetic_reply(3), rc.synthetic_reply(4))


class TestRenderedSnapshots(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.pyte = load_pyte()

    def snapshot(self, rows, expected, turn=0, **kwargs):
        screen, hist, stream, hist_stream = build_screen(
            self.pyte, rows, **kwargs
        )
        return rc.snapshot(self.pyte, screen, hist, expected, turn)

    def test_match_expected_rows_strips_scrollbar_chrome_and_ignores_dynamic(self):
        expected = rc.expected_visible_lines(0)
        rows = reply_rows(0, expected)
        screen, hist, _, _ = build_screen(self.pyte, rows)
        matched = rc.match_expected_rows(screen.display, expected)
        self.assertEqual(len(matched), len(expected))
        self.assertTrue(any(row["kind"] == "code" for row in matched))
        # Dynamic chrome row is not part of the stable match.
        self.assertTrue(all(item["y"] < len(expected) for item in matched))

    def test_stable_and_dynamic_separation_on_status_and_cursor_change(self):
        expected = rc.expected_visible_lines(0)
        base_rows = reply_rows(0, expected)
        base = self.snapshot(base_rows, expected)
        modified_status = list(base_rows)
        modified_status[len(expected)] = (
            " / different status timing 12:34:56",
            "\x1b[90m",
        )
        changed_status = self.snapshot(modified_status, expected)
        full = rc.compare_snapshots(base, changed_status)
        stable = rc.compare_stable(base, changed_status)
        dynamic = rc.compare_dynamic(base, changed_status)
        self.assertFalse(full["text_equal"])
        self.assertTrue(stable["text_equal"])
        self.assertTrue(stable["styles_equal"])
        self.assertTrue(stable["kind_sequence_equal"])
        self.assertFalse(dynamic["text_equal"])
        self.assertGreater(full["differing_text_lines"], 0)

        changed_cursor = self.snapshot(
            base_rows, expected, cursor_x=7, cursor_y=14
        )
        cursor_full = rc.compare_snapshots(base, changed_cursor)
        self.assertFalse(cursor_full["cursor_equal"])
        self.assertIn("x", cursor_full["cursor_differing_fields"])
        self.assertTrue(rc.compare_stable(base, changed_cursor)["text_equal"])

    def test_stable_style_and_text_changes_are_detected(self):
        expected = rc.expected_visible_lines(0)
        base_rows = reply_rows(0, expected)
        base = self.snapshot(base_rows, expected)
        # Find a code row index in the expected list.
        code_index = next(
            i for i, item in enumerate(expected) if item["kind"] == "code"
        )
        styled_rows = list(base_rows)
        text, _ = styled_rows[code_index]
        styled_rows[code_index] = (text, "\x1b[31m")
        style_changed = self.snapshot(styled_rows, expected)
        style_cmp = rc.compare_stable(base, style_changed)
        self.assertTrue(style_cmp["text_equal"])
        self.assertFalse(style_cmp["styles_equal"])
        self.assertGreater(style_cmp["differing_styled_cells"], 0)

        text_rows = list(base_rows)
        text_rows[code_index] = (
            text[:-1] + ("Z" if not text.endswith("Z") else "Y"),
            "\x1b[36m",
        )
        text_changed = self.snapshot(text_rows, expected)
        text_cmp = rc.compare_stable(base, text_changed)
        self.assertFalse(text_cmp["text_equal"])
        self.assertGreater(text_cmp["differing_text_chars"], 0)

    def test_syntax_highlight_metrics_and_unicode_content_detected(self):
        expected = rc.expected_visible_lines(1)
        rows = reply_rows(1, expected)
        snap = self.snapshot(rows, expected, turn=1)
        stable = snap["stable"]
        self.assertEqual(
            stable["matched_non_marker_lines"],
            stable["expected_non_marker_lines"],
        )
        self.assertTrue(stable["matched_marker_line"])
        self.assertEqual(stable["matched_unicode_lines"], stable["expected_unicode_lines"])
        self.assertEqual(stable["matched_code_rows"], stable["expected_code_rows"])
        self.assertGreaterEqual(stable["code_distinct_fg_colors"], 2)
        self.assertGreater(stable["code_styled_cells"], 0)

    def test_public_snapshot_has_no_raw_display_content(self):
        expected = rc.expected_visible_lines(0)
        snap = self.snapshot(reply_rows(0, expected), expected)
        public = rc.public_snapshot(snap)
        blob = json.dumps(public, sort_keys=True)
        self.assertNotIn("Here is turn", blob)
        self.assertNotIn("café", blob)
        self.assertNotIn("ENDREPLY0000", blob)
        self.assertNotIn("_display", blob)
        self.assertNotIn("_stable_rows", blob)
        self.assertTrue(all(not key.startswith("_") for key in public))

    def test_history_screen_scrollback_capture_and_comparison(self):
        expected = rc.expected_visible_lines(0)
        # Feed more rows than the 4-line screen to force HistoryScreen records.
        pyte = self.pyte
        screen = pyte.Screen(40, 4)
        hist = pyte.HistoryScreen(40, 4, history=32)
        stream = pyte.Stream(screen)
        hstream = pyte.Stream(hist)
        payload = "".join(f"line {i} — café\r\n" for i in range(8))
        stream.feed(payload)
        hstream.feed(payload)
        self.assertGreater(len(hist.history.top), 0)
        snap_a = rc.snapshot(pyte, screen, hist, expected, 2)
        snap_b = rc.snapshot(pyte, screen, hist, expected, 2)
        self.assertGreaterEqual(snap_a["scrollback"]["history_lines_total"], 4)
        self.assertTrue(rc.compare_history(snap_a, snap_b)["text_equal"])
        self.assertGreaterEqual(
            snap_a["scrollback"]["history_lines_nonempty"], 4
        )


class TestRawStreamsAndSanitization(unittest.TestCase):
    def test_normalized_stream_redacts_paths_and_uuids(self):
        private_path = "/" + "tmp/" + "secret-render-dir/work"
        raw = (
            b"\x1b[?1049hHello "
            + private_path.encode()
            + b" 123e4567-e89b-12d3-a456-426614174000\r\n\x1b[0m"
        )
        redactions = [(private_path, b"<work>")]
        norm = rc.normalized_stream(raw, redactions)
        self.assertIn(b"<work>", norm)
        self.assertIn(b"<UUID>", norm)
        self.assertNotIn(private_path.encode(), norm)
        self.assertNotIn(b"123e4567", norm)
        counts = rc.count_normalized(raw, norm)
        self.assertTrue(counts["alternate_screen_sequence_seen"])
        self.assertGreater(counts["csi_sequences"], 0)
        self.assertGreater(counts["carriage_returns"], 0)

    def test_stream_diff_reports_byte_and_count_differences(self):
        a = b"\x1b[31mone\r\ntwo\r\n"
        b = b"\x1b[31mone\r\ntwo-extra\r\n"
        redactions = []
        na = rc.normalized_stream(a, redactions)
        nb = rc.normalized_stream(b, redactions)
        ca = rc.count_normalized(a, na)
        cb = rc.count_normalized(b, nb)
        same = rc.stream_diff(a, na, a, na, ca, ca)
        self.assertTrue(same["raw_equal"])
        self.assertTrue(same["normalized_equal"])
        self.assertEqual(same["raw_byte_differences"], 0)
        diff = rc.stream_diff(a, na, b, nb, ca, cb)
        self.assertFalse(diff["raw_equal"])
        self.assertGreater(diff["raw_byte_differences"], 0)
        self.assertNotEqual(diff["raw_length_delta"], 0)
        self.assertIn("text_bytes", diff["normalized_count_differences"])

    def test_sanitize_removes_private_paths_and_internal_keys(self):
        private = "/" + "tmp/" + "private-render-output/report.json"
        report = {
            "ok": True,
            "path": private,
            "nested": [{"_display": ["secret transcript"]}],
            "home": "/" + "home/" + "someone/private",
        }
        clean = rc.sanitize(report)
        blob = json.dumps(clean)
        self.assertNotIn(private, blob)
        self.assertNotIn("/" + "tmp/", blob)
        self.assertNotIn("/" + "home/", blob)
        self.assertNotIn("_display", blob)
        self.assertNotIn("secret transcript", blob)
        self.assertEqual(clean["path"], "<tmp>")
        self.assertEqual(clean["home"], "<home>")


if __name__ == "__main__":
    unittest.main()
