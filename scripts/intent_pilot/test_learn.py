#!/usr/bin/env python3
"""Negative and held-out tests for offline transition learning."""

from __future__ import annotations

import copy
import json
from pathlib import Path
import unittest

import learn


TRANSITIONS_PATH = Path(__file__).with_name("transitions.json")


def load_edges() -> list[dict]:
    with TRANSITIONS_PATH.open(encoding="utf-8") as handle:
        return json.load(handle)


class FitAndPredictTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.edges = load_edges()
        cls.model = learn.fit(cls.edges)

    def test_model_is_deterministic_and_json_serializable(self) -> None:
        self.assertEqual(self.model, json.loads(json.dumps(self.model)))
        self.assertEqual(self.model, learn.fit(copy.deepcopy(self.edges)))
        self.assertEqual(self.model, learn.fit(list(reversed(self.edges))))

    def test_model_generalizes_channel_and_unifies_select_gestures(self) -> None:
        self.assertNotIn("a:3@1,4@1", json.dumps(self.model))
        self.assertEqual(self.model["gestures"]["switch"]["kind"], "select")
        self.assertEqual(self.model["gestures"]["return"]["kind"], "select")
        self.assertEqual(sorted(self.model["select"]["gestures"]), ["return", "switch"])

        actions = [
            ("open", "a"),
            ("older", "a"),
            ("events", "a"),
            ("switch", "b"),
            ("return", "a"),
        ]
        self.assertEqual(learn.predict(self.model, actions), self.edges)

    def test_predict_held_out_sequence(self) -> None:
        actions = [
            ("open", "b"),
            ("older", "b"),
            ("events", "b"),
            ("switch", "a"),
            ("return", "b"),
        ]
        expected = [
            {
                "from": "start",
                "gesture": "open",
                "to": "b:3@1,4@1",
                "responses": 1,
            },
            {
                "from": "b:3@1,4@1",
                "gesture": "older",
                "to": "b:1@1,2@1,3@1,4@1",
                "responses": 1,
            },
            {
                "from": "b:1@1,2@1,3@1,4@1",
                "gesture": "events",
                "to": "b:1@1,2@1,3@2,5@1",
                "responses": 1,
            },
            {
                "from": "b:1@1,2@1,3@2,5@1",
                "gesture": "switch",
                "to": "a:3@1,4@1",
                "responses": 1,
            },
            {
                "from": "a:3@1,4@1",
                "gesture": "return",
                "to": "b:1@1,2@1,3@2,5@1",
                "responses": 0,
            },
        ]
        self.assertEqual(learn.predict(self.model, actions), expected)
        round_tripped = json.loads(json.dumps(self.model))
        self.assertEqual(learn.predict(round_tripped, actions), expected)

    def test_select_response_depends_on_cache_not_label(self) -> None:
        base = [
            ("open", "b"),
            ("older", "b"),
            ("events", "b"),
            ("switch", "a"),
            ("return", "b"),
        ]
        swapped_labels = [
            ("open", "b"),
            ("older", "b"),
            ("events", "b"),
            ("return", "a"),
            ("switch", "b"),
        ]
        first = learn.predict(self.model, base)
        second = learn.predict(self.model, swapped_labels)
        self.assertEqual([e["responses"] for e in first[3:]], [1, 0])
        self.assertEqual([e["responses"] for e in second[3:]], [1, 0])
        self.assertEqual([e["to"] for e in first[3:]], [e["to"] for e in second[3:]])
        self.assertEqual([e["from"] for e in first[3:]], [e["from"] for e in second[3:]])

    def test_learns_ids_revisions_channels_and_counts_from_edges(self) -> None:
        alt_edges = [
            {
                "from": "start",
                "gesture": "open",
                "to": "north:30@2,40@2",
                "responses": 2,
            },
            {
                "from": "north:30@2,40@2",
                "gesture": "older",
                "to": "north:10@3,20@3,30@2,40@2",
                "responses": 2,
            },
            {
                "from": "north:10@3,20@3,30@2,40@2",
                "gesture": "events",
                "to": "north:10@3,20@3,30@5,50@2",
                "responses": 2,
            },
            {
                "from": "north:10@3,20@3,30@5,50@2",
                "gesture": "switch",
                "to": "south:30@2,40@2",
                "responses": 2,
            },
            {
                "from": "south:30@2,40@2",
                "gesture": "return",
                "to": "north:10@3,20@3,30@5,50@2",
                "responses": 0,
            },
        ]
        model = learn.fit(alt_edges)
        self.assertEqual(model, json.loads(json.dumps(model)))
        self.assertEqual(model["initial"]["rows"], [[30, 2], [40, 2]])
        self.assertEqual(model["gestures"]["older"]["prepend"], [[10, 3], [20, 3]])
        self.assertEqual(
            model["gestures"]["events"]["edit"],
            [{"id": 30, "from": 2, "to": 5}],
        )
        self.assertEqual(model["gestures"]["events"]["delete"], [40])
        self.assertEqual(model["gestures"]["events"]["append"], [[50, 2]])
        actions = [
            ("open", "south"),
            ("older", "south"),
            ("events", "south"),
            ("switch", "north"),
            ("return", "south"),
        ]
        self.assertEqual(
            learn.predict(model, actions),
            [
                {
                    "from": "start",
                    "gesture": "open",
                    "to": "south:30@2,40@2",
                    "responses": 2,
                },
                {
                    "from": "south:30@2,40@2",
                    "gesture": "older",
                    "to": "south:10@3,20@3,30@2,40@2",
                    "responses": 2,
                },
                {
                    "from": "south:10@3,20@3,30@2,40@2",
                    "gesture": "events",
                    "to": "south:10@3,20@3,30@5,50@2",
                    "responses": 2,
                },
                {
                    "from": "south:10@3,20@3,30@5,50@2",
                    "gesture": "switch",
                    "to": "north:30@2,40@2",
                    "responses": 2,
                },
                {
                    "from": "north:30@2,40@2",
                    "gesture": "return",
                    "to": "south:10@3,20@3,30@5,50@2",
                    "responses": 0,
                },
            ],
        )

    def test_empty_actions(self) -> None:
        self.assertEqual(learn.predict(self.model, []), [])


class FitNegativeTests(unittest.TestCase):
    def setUp(self) -> None:
        self.edges = load_edges()

    def test_conflicting_transition_rejected(self) -> None:
        bad = self.edges + [
            {
                "from": "start",
                "gesture": "open",
                "to": "a:9@1,10@1",
                "responses": 1,
            }
        ]
        with self.assertRaises(learn.AmbiguityError):
            learn.fit(bad)

    def test_conflicting_responses_rejected(self) -> None:
        bad = copy.deepcopy(self.edges)
        bad[1]["responses"] = 3
        extra = copy.deepcopy(bad[1])
        extra["from"] = "b:3@1,4@1"
        extra["to"] = "b:1@1,2@1,3@1,4@1"
        extra["responses"] = 4
        bad.append(extra)
        with self.assertRaises(learn.AmbiguityError):
            learn.fit(bad)

    def test_inconsistent_events_effect_rejected(self) -> None:
        bad = self.edges + [
            {
                "from": "b:1@1,2@1,3@1,4@1",
                "gesture": "events",
                "to": "b:1@1,2@1,3@3,5@1",
                "responses": 1,
            }
        ]
        with self.assertRaises(learn.AmbiguityError):
            learn.fit(bad)

    def test_unestablished_cached_select_target_rejected(self) -> None:
        bad = copy.deepcopy(self.edges)
        bad[-1]["to"] = "a:9@1,10@1"
        with self.assertRaises(learn.AmbiguityError):
            learn.fit(bad)

    def test_select_gesture_mixing_channel_change_rejected(self) -> None:
        bad = self.edges + [
            {
                "from": "a:3@1,4@1",
                "gesture": "switch",
                "to": "a:3@1,4@1",
                "responses": 1,
            }
        ]
        with self.assertRaises(learn.AmbiguityError):
            learn.fit(bad)

    def test_conflicting_select_cache_hit_responses_rejected(self) -> None:
        bad = self.edges + [
            {
                "from": "b:1@1,2@1,3@1,4@1",
                "gesture": "switch",
                "to": "a:1@1,2@1,3@2,5@1",
                "responses": 7,
            }
        ]
        with self.assertRaises(learn.AmbiguityError):
            learn.fit(bad)

    def test_missing_open_rejected(self) -> None:
        bad = self.edges[1:]
        with self.assertRaises(learn.AmbiguityError):
            learn.fit(bad)

    def test_malformed_states_and_edges_rejected(self) -> None:
        malformed_states = [
            "a:3@1,3@2",
            "a:3@0",
            "a:3",
            "a:",
            ":3@1",
            "start:3@1",
            "a:3@1,",
            "nope",
        ]
        for state in malformed_states:
            with self.subTest(state=state):
                bad = copy.deepcopy(self.edges)
                bad[0]["to"] = state
                with self.assertRaises(learn.LearnError):
                    learn.fit(bad)

        missing_key = copy.deepcopy(self.edges)
        del missing_key[0]["to"]
        with self.assertRaises(learn.LearnError):
            learn.fit(missing_key)

        negative_response = copy.deepcopy(self.edges)
        negative_response[0]["responses"] = -1
        with self.assertRaises(learn.LearnError):
            learn.fit(negative_response)

        not_a_list = {"edges": self.edges}
        with self.assertRaises(learn.LearnError):
            learn.fit(not_a_list)


class PredictNegativeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.edges = load_edges()
        cls.model = learn.fit(cls.edges)

    def test_open_requires_start(self) -> None:
        with self.assertRaises(learn.PreconditionError):
            learn.predict(self.model, [("open", "a"), ("open", "b")])

    def test_actions_before_open_rejected(self) -> None:
        for action in [("older", "a"), ("events", "a"), ("switch", "b"), ("return", "b")]:
            with self.subTest(action=action):
                with self.assertRaises(learn.PreconditionError):
                    learn.predict(self.model, [action])

    def test_older_preconditions(self) -> None:
        with self.assertRaises(learn.PreconditionError):
            learn.predict(self.model, [("open", "a"), ("older", "a"), ("older", "a")])
        with self.assertRaises(learn.PreconditionError):
            learn.predict(self.model, [("open", "a"), ("older", "b")])
        with self.assertRaises(learn.PreconditionError):
            learn.predict(
                self.model,
                [("open", "a"), ("older", "a"), ("events", "a"), ("older", "a")],
            )

    def test_events_preconditions(self) -> None:
        with self.assertRaises(learn.PreconditionError):
            learn.predict(self.model, [("open", "a"), ("events", "b")])
        with self.assertRaises(learn.PreconditionError):
            learn.predict(
                self.model,
                [("open", "a"), ("older", "a"), ("events", "a"), ("events", "a")],
            )

    def test_select_preconditions(self) -> None:
        with self.assertRaises(learn.PreconditionError):
            learn.predict(self.model, [("open", "a"), ("switch", "a")])
        with self.assertRaises(learn.PreconditionError):
            learn.predict(self.model, [("open", "a"), ("return", "a")])

    def test_bad_actions_rejected(self) -> None:
        bad_actions = [
            [("refresh", "a")],
            [("open",)],
            [("open", "a", "b")],
            ["open"],
            [("open", "")],
            [("open", "a:b")],
            [("open", "start")],
            [("open", 3)],
            "open a",
        ]
        for actions in bad_actions:
            with self.subTest(actions=actions):
                with self.assertRaises(learn.PreconditionError):
                    learn.predict(self.model, actions)

    def test_missing_learned_cache_hit_count_rejected(self) -> None:
        miss_only = copy.deepcopy(self.edges)
        miss_only[-1]["to"] = "a:3@1,4@1"
        miss_only[-1]["responses"] = 1
        partial = learn.fit(miss_only)
        self.assertIsNone(partial["select"]["cache_hit_responses"])
        with self.assertRaises(learn.AmbiguityError):
            learn.predict(
                partial,
                [
                    ("open", "a"),
                    ("older", "a"),
                    ("events", "a"),
                    ("switch", "b"),
                    ("return", "a"),
                ],
            )

    def test_inconsistent_model_effects_rejected(self) -> None:
        bad = copy.deepcopy(self.model)
        bad["gestures"]["events"]["delete"] = [3]
        with self.assertRaises(learn.AmbiguityError):
            learn.predict(bad, [("open", "a")])

        bad = copy.deepcopy(self.model)
        bad["select"]["gestures"] = ["switch"]
        with self.assertRaises(learn.AmbiguityError):
            learn.predict(bad, [("open", "a")])

        with self.assertRaises(learn.AmbiguityError):
            learn.predict({"version": 99}, [])


if __name__ == "__main__":
    unittest.main()
