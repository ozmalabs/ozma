# SPDX-License-Identifier: AGPL-3.0-only
"""The direct native Setup candidate; graph explanations are advisory."""

from dataclasses import dataclass
from datetime import datetime, timedelta
import secrets


VERSION = "ozma-core-plan-experimental-1"
SCOPE = "controller-native"
ALTERNATIVE = "direct-native"


@dataclass(frozen=True)
class SetupPlan:
    principal: str
    node_id: str
    api_url: str
    plan: dict
    spec: dict
    expires_at: datetime
    browser: bool
    expected_input_owner: str | None = None

    def confirmed_session_id(self, payload: object) -> str | None:
        """Match the native feedback without deriving one opaque ID from another."""
        if not isinstance(payload, dict):
            return None
        session = payload.get("session")
        setup = payload.get("setup")
        if not isinstance(session, dict) or not isinstance(setup, dict):
            return None
        feedback = setup.get("feedback")
        session_id, state = session.get("id"), session.get("state")
        if not isinstance(session_id, str) or not isinstance(state, str) or not state:
            return None
        expected = {
            "request_id": self.plan["request_id"], "plan_id": self.plan["plan_id"],
            "alternative_id": ALTERNATIVE, "session_id": session_id, "session_state": state,
        }
        if not isinstance(feedback, dict) or any(feedback.get(k) != v for k, v in expected.items()):
            return None
        return session_id

    @classmethod
    def from_binding(cls, principal, client_id, node_id, api_url, binding, choices):
        observation = binding["observation"]
        start = datetime.fromisoformat(observation["observed_at"])
        if observation["status"] != "complete" or observation["scope"] != SCOPE:
            raise ValueError("The target did not supply a complete native-route observation.")
        age = observation["max_age_seconds"]
        if type(age) is not int or not 0 < age <= 120:
            raise ValueError("The target did not supply a short-lived native-route observation.")
        expires = start + timedelta(seconds=age)
        target = binding["target"]
        if target != {"scope": SCOPE, "resource_id": node_id}:
            raise ValueError("The native listener did not identify itself as the selected target.")
        control = choices["control"]
        interaction = binding["interaction"] if control else None
        if control and not interaction:
            raise ValueError("The target has no keyboard and absolute pointer provider.")
        plan_id = secrets.token_hex(16)
        plan = {
            "version": VERSION,
            "request_id": plan_id,
            "plan_id": plan_id,
            "scope": SCOPE,
            "observation": observation,
            "valid_from": start.isoformat(),
            "expires_at": expires.isoformat(),
            "requirements": [{"id": name, "capability": name}
                             for name in (["picture", "input"] if control else ["picture"])],
            "required_grants": ["view", "control"] if control else ["view"],
            "alternatives": [{"id": ALTERNATIVE, "target": target,
                              "route_id": binding["route_id"], "interaction": interaction}],
        }
        spec = {
            "client_id": client_id, "principal": principal,
            "tracks": [{"track_id": "video0", "kind": "capture", "source_id": binding["capture_id"]}],
            "quality": choices["quality"],
            "input": {"keyboard": control, "pointer": "absolute" if control else "none",
                      "gamepad": False, "touch": False, "pen": False, "clipboard": False, "owner_only": True},
            "privacy": {"consent": "always", "indicate": True},
            "transport": "quic", "ttl_seconds": choices["ttl_seconds"],
        }
        return cls(principal, node_id, api_url, plan, spec, expires, binding["browser"] is True,
                   choices.get("expected_input_owner"))
