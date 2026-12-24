#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Run the I5 media-owner readiness vectors through the Python reference model.

Local-only differential oracle: imports controller/media_owner_trace.py,
executes the checked-in sanitized vectors, and emits normalized step results.
No provider, receiver, controller, or network endpoint is contacted.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

from controller.media_owner_trace import MediaOwnerTrace  # noqa: E402


def binding_value(binding):
    return [binding.identity, binding.generation]


def state_value(state):
    return {
        "owner": binding_value(state.owner),
        "encoder": binding_value(state.encoder) if state.encoder is not None else None,
        "destination": binding_value(state.destination),
        "playing": state.playing,
        "feedback_available": state.feedback_available,
        "confirmed_state": state.confirmed_state,
        "confirmed_encoder": binding_value(state.confirmed_encoder),
        "confirmed_destination": binding_value(state.confirmed_destination),
        "feedback_binding": (
            [binding_value(item) for item in state.feedback_binding]
            if state.feedback_binding is not None
            else None
        ),
        "pending": [delta.delta_id for delta in state.pending],
        "cancelled": list(state.cancelled),
        "effect_count": state.effect_count,
    }


def transition_value(transition):
    return {
        "accepted": list(transition.accepted),
        "cancelled": list(transition.cancelled),
        "refused": transition.refused,
        "owner_receipt": transition.owner_receipt,
        "confirmed": transition.confirmed,
        "feedback_bound": transition.feedback_bound,
    }


def run_case(case: dict) -> dict:
    initial = case["initial"]
    trace = MediaOwnerTrace(
        owner_id=initial["owner"][0],
        encoder_id=initial["encoder"][0],
        destination_id=initial["destination"][0],
    )
    deltas = {}
    results = []
    for step in case["steps"]:
        op = step["op"]
        if op == "enqueue":
            delta, result = trace.enqueue(step["operation"], step["value"])
            if delta is not None:
                deltas[delta.delta_id] = delta
        elif op == "replace_owner":
            result = trace.replace_owner(step["owner"])
        elif op == "bind_feedback":
            owner = step["owner"]
            encoder = step["encoder"]
            destination = step["destination"]
            result = trace.bind_owner_feedback(
                owner_id=owner[0],
                owner_generation=owner[1],
                encoder_id=encoder[0],
                encoder_generation=encoder[1],
                destination_id=destination[0],
                destination_generation=destination[1],
            )
        elif op == "remove_encoder":
            result = trace.remove_encoder(fallback_id=step.get("fallback"))
        elif op == "change_destination":
            result = trace.change_destination(step["destination"])
        elif op == "withdraw_feedback":
            result = trace.withdraw_feedback()
        elif op == "receipt":
            delta = deltas[step["delta"]]
            owner = step.get("owner")
            if owner is None:
                owner = [trace.state.owner.identity, trace.state.owner.generation]
            encoder = step.get("encoder")
            if encoder is None:
                bound_encoder = trace.state.encoder
                encoder = (
                    [bound_encoder.identity, bound_encoder.generation]
                    if bound_encoder is not None
                    else [delta.encoder_id, delta.encoder_generation]
                )
            destination = step.get("destination")
            if destination is None:
                destination = [
                    trace.state.destination.identity,
                    trace.state.destination.generation,
                ]
            result = trace.owner_receipt(
                delta,
                owner_id=owner[0],
                owner_generation=owner[1],
                encoder_id=encoder[0],
                encoder_generation=encoder[1],
                destination_id=destination[0],
                destination_generation=destination[1],
                confirmed_state=step.get("confirmed_state", "paused"),
            )
        else:
            raise RuntimeError(f"unsupported owner trace op {op}")
        results.append({
            "result": transition_value(result),
            "state": state_value(trace.state),
        })
    return {"id": case["id"], "steps": results}


def main() -> int:
    path = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "docs" / "media-migration" / "i5-readiness-vectors.json"
    fixture = json.loads(path.read_text())
    output = {"cases": [run_case(case) for case in fixture["cases"]]}
    json.dump(output, sys.stdout, separators=(",", ":"))
    sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
