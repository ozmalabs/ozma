import json
import unittest
from pathlib import Path

from run import build, complete, query, report, schedule, score


class ProbeTest(unittest.TestCase):
    def test_compact_export(self):
        data = json.loads(Path("edge_results.json").read_text())
        compact = data["compact"]
        self.assertEqual(compact["changes"], [])
        self.assertEqual(compact["wasm"]["changes"], 0)
        for split in ("cases", "validation", "transfer"):
            rows = compact["runs"][split + "_clauses"]["rows"]
            expected = json.loads(Path(split + ".json").read_text())
            for row, (text, target, *_) in zip(rows, expected, strict=True):
                self.assertEqual(text, row["text"])
                self.assertEqual(row["exact"], row["output"] == target)
                for device, action in row["output"].items():
                    if action in ("desktop", "control"):
                        self.assertIn(target.get(device), ("desktop", "control"))

    def test_missing_second_target(self):
        g = build(scoped=True, compose=True, guard=True)
        for text in (
            "Watch Atlas and control Ghost",
            "Control Ghost while watching Atlas",
            "Watch Atlas without audio",
        ):
            for prediction in (None, {"Atlas": ["desktop"]}, {"Atlas": ["observe"]}):
                self.assertEqual(complete(query(g, text, None, prediction, True)), {})

    def test_selective(self):
        from selective import summarize

        for run in json.loads(Path("selective.json").read_text()).values():
            for split, rows in run["splits"].items():
                self.assertEqual(summarize(rows), run["summary"][split])
                self.assertFalse(summarize(rows)["guarded_extra_hid"])
                self.assertEqual(
                    [(r["text"], r["expected"]) for r in rows],
                    [
                        (t, e)
                        for t, e, *_ in json.loads(Path(split + ".json").read_text())
                    ],
                )

    def test_native_grammar(self):
        g = build(True)
        text = "Watch Vega while controlling Atlas"
        mixed = {"Atlas": ["control"], "Vega": ["observe"]}
        self.assertEqual(
            complete(query(g, text, None, mixed, True)),
            {"Atlas": "control", "Vega": "observe"},
        )
        self.assertEqual(complete(query(g, text, "Atlas", mixed, True)), {})
        self.assertEqual(
            complete(
                query(g, text, None, {"Atlas": ["control"], "Vega": ["desktop"]}, True)
            ),
            {},
        )
        self.assertEqual(
            complete(
                query(g, "Do not control Vega", None, {"Vega": ["control"]}, True)
            ),
            {},
        )

    def test_all_traces(self):
        data = json.loads(Path("results.json").read_text())
        self.assertEqual(data["order"], schedule())
        self.assertEqual(data["cases"], json.loads(Path("cases.json").read_text()))
        self.assertEqual(
            report(data["runs"], data["cases"]), Path("results.md").read_text()
        )
        for name, run in data["runs"].items():
            if "replay" in name:
                continue
            rows = [row.copy() for row in run["rows"]]
            score(
                rows, data["cases"], name.startswith("ocelot"), name.endswith(" scoped")
            )
            for actual, stored in zip(rows, run["rows"], strict=True):
                for key in ["raw", "proposal", "proposal_exact", "proposal_extra_hid"]:
                    self.assertEqual(actual[key], stored[key], name)
