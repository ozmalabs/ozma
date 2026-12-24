#!/usr/bin/env python3
"""Offline learning of fixture transitions and deterministic prediction.

The model is learned only from edge dictionaries shaped like
``transitions.json`` entries::

    {"from": ..., "gesture": ..., "to": ..., "responses": ...}

State labels are either ``start`` or ``<channel>:<id>@<revision>,...``.
Nothing in this module contacts a service or knows concrete row IDs,
revisions, response counts, or channel names in advance.
"""

from __future__ import annotations

from collections import Counter
from dataclasses import dataclass
import re
from typing import Any, Iterable


class LearnError(ValueError):
    """Base class for rejected models and predictions."""


class AmbiguityError(LearnError):
    """The observations or model do not determine one unique behavior."""


class PreconditionError(LearnError):
    """An action is not valid from the current state or cache."""


_CHANNEL_RE = re.compile(r"^[A-Za-z0-9_.-]+$")


@dataclass(frozen=True)
class _Obs:
    gesture: str
    responses: int
    from_channel: str | None
    from_rows: tuple[tuple[int, int], ...] | None
    to_channel: str
    to_rows: tuple[tuple[int, int], ...]
    from_label: str
    to_label: str


def _pos_int(value: Any, what: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
        raise LearnError(f"{what} must be a positive integer")
    return value


def _response(value: Any, what: str = "responses") -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise LearnError(f"{what} must be a non-negative integer")
    return value


def _parse_state(label: Any) -> tuple[str, tuple[tuple[int, int], ...]]:
    if not isinstance(label, str):
        raise LearnError("state label must be a string")
    channel, sep, body = label.partition(":")
    if not sep or not channel or not body or channel == "start":
        raise LearnError(f"invalid state label: {label!r}")
    if not _CHANNEL_RE.fullmatch(channel):
        raise LearnError(f"invalid channel name: {channel!r}")
    rows: dict[int, int] = {}
    for item in body.split(","):
        id_part, at, rev_part = item.partition("@")
        if not at or not id_part or not rev_part or "@" in rev_part:
            raise LearnError(f"invalid row in state {label!r}: {item!r}")
        try:
            row_id = int(id_part)
            revision = int(rev_part)
        except ValueError as exc:
            raise LearnError(f"invalid row in state {label!r}: {item!r}") from exc
        if row_id <= 0 or revision <= 0:
            raise LearnError(f"row ids and revisions must be positive: {item!r}")
        if row_id in rows:
            raise LearnError(f"duplicate row id {row_id} in state {label!r}")
        rows[row_id] = revision
    return channel, tuple(sorted(rows.items()))


def _fmt_state(channel: str, rows: Iterable[tuple[int, int]]) -> str:
    return channel + ":" + ",".join(f"{row_id}@{rev}" for row_id, rev in sorted(rows))


def _rows_json(rows: Iterable[tuple[int, int]]) -> list[list[int]]:
    return [[row_id, rev] for row_id, rev in sorted(rows)]


def _rows_from_model(raw: Any, what: str, *, allow_empty: bool = False) -> tuple[tuple[int, int], ...]:
    if not isinstance(raw, (list, tuple)):
        raise AmbiguityError(f"model {what} rows must be a list")
    rows: dict[int, int] = {}
    for item in raw:
        if not isinstance(item, (list, tuple)) or len(item) != 2:
            raise AmbiguityError(f"model {what} has malformed row: {item!r}")
        try:
            row_id = _pos_int(item[0], f"{what} row id")
            rev = _pos_int(item[1], f"{what} revision")
        except LearnError as exc:
            raise AmbiguityError(str(exc)) from exc
        if row_id in rows:
            raise AmbiguityError(f"model {what} has duplicate row id {row_id}")
        rows[row_id] = rev
    if not rows and not allow_empty:
        raise AmbiguityError(f"model {what} rows must not be empty")
    return tuple(sorted(rows.items()))


def _model_response(value: Any, what: str) -> int:
    try:
        return _response(value, what)
    except LearnError as exc:
        raise AmbiguityError(str(exc)) from exc


def _parse_edge(raw: Any) -> _Obs:
    if not isinstance(raw, dict):
        raise LearnError("each edge must be a dictionary")
    for key in ("from", "gesture", "to", "responses"):
        if key not in raw:
            raise LearnError(f"edge missing required key {key!r}")
    gesture = raw["gesture"]
    if not isinstance(gesture, str) or not gesture:
        raise LearnError("gesture must be a non-empty string")
    responses = _response(raw["responses"])
    from_label = raw["from"]
    if from_label == "start":
        from_channel = None
        from_rows = None
        canonical_from = "start"
    else:
        from_channel, from_rows = _parse_state(from_label)
        canonical_from = _fmt_state(from_channel, from_rows)
    to_channel, to_rows = _parse_state(raw["to"])
    canonical_to = _fmt_state(to_channel, to_rows)
    return _Obs(
        gesture=gesture,
        responses=responses,
        from_channel=from_channel,
        from_rows=from_rows,
        to_channel=to_channel,
        to_rows=to_rows,
        from_label=canonical_from,
        to_label=canonical_to,
    )


def _derive_transform(
    before: tuple[tuple[int, int], ...],
    after: tuple[tuple[int, int], ...],
) -> tuple[Any, ...]:
    before_map = dict(before)
    after_map = dict(after)
    before_ids = set(before_map)
    after_ids = set(after_map)

    edits = tuple(
        (row_id, before_map[row_id], after_map[row_id])
        for row_id in sorted(before_ids & after_ids)
        if before_map[row_id] != after_map[row_id]
    )
    for row_id, old_rev, new_rev in edits:
        if new_rev <= old_rev:
            raise AmbiguityError(
                f"edit of row {row_id} does not advance revision ({old_rev} -> {new_rev})"
            )

    deletes = tuple(sorted(before_ids - after_ids))
    added = tuple((row_id, after_map[row_id]) for row_id in sorted(after_ids - before_ids))

    if not edits and not deletes and added:
        smallest_existing = min(before_ids) if before_ids else None
        if smallest_existing is None or all(row_id < smallest_existing for row_id, _ in added):
            return ("prepend", added)

    if not edits and not deletes and not added:
        raise AmbiguityError("same-channel gesture has no observable effect")
    return ("events", edits, deletes, added)


def _parse_events_effect(spec: dict[str, Any]) -> tuple[list[tuple[int, int, int]], list[int], tuple[tuple[int, int], ...]]:
    raw_edits = spec.get("edit", [])
    raw_deletes = spec.get("delete", [])
    raw_appends = spec.get("append", [])
    if not isinstance(raw_edits, list):
        raise AmbiguityError("events edit effect must be a list")
    if not isinstance(raw_deletes, list):
        raise AmbiguityError("events delete effect must be a list")

    edits: list[tuple[int, int, int]] = []
    edit_ids: set[int] = set()
    for entry in raw_edits:
        if not isinstance(entry, dict) or not all(k in entry for k in ("id", "from", "to")):
            raise AmbiguityError(f"malformed edit effect: {entry!r}")
        try:
            row_id = _pos_int(entry["id"], "edit id")
            old_rev = _pos_int(entry["from"], "edit from")
            new_rev = _pos_int(entry["to"], "edit to")
        except LearnError as exc:
            raise AmbiguityError(str(exc)) from exc
        if new_rev <= old_rev:
            raise AmbiguityError(f"edit of row {row_id} does not advance revision")
        if row_id in edit_ids:
            raise AmbiguityError(f"duplicate edit effect for row {row_id}")
        edit_ids.add(row_id)
        edits.append((row_id, old_rev, new_rev))

    deletes: list[int] = []
    delete_ids: set[int] = set()
    for raw_id in raw_deletes:
        try:
            row_id = _pos_int(raw_id, "delete id")
        except LearnError as exc:
            raise AmbiguityError(str(exc)) from exc
        if row_id in delete_ids:
            raise AmbiguityError(f"duplicate delete effect for row {row_id}")
        delete_ids.add(row_id)
        deletes.append(row_id)

    appends = _rows_from_model(raw_appends, "append", allow_empty=True)
    append_ids = {row_id for row_id, _ in appends}
    if (edit_ids & delete_ids) or (edit_ids & append_ids) or (delete_ids & append_ids):
        raise AmbiguityError("events assign conflicting effects to the same row id")
    if not edits and not deletes and not appends:
        raise AmbiguityError("events effect must not be empty")
    return sorted(edits), sorted(deletes), appends


def fit(edges: Iterable[dict[str, Any]]) -> dict[str, Any]:
    """Learn a deterministic, JSON-serializable model from transition edges."""
    if not isinstance(edges, (list, tuple)):
        raise LearnError("edges must be a list")
    by_gesture: dict[str, list[_Obs]] = {}
    seen: set[tuple[str, str, str, int]] = set()
    for raw in edges:
        obs = _parse_edge(raw)
        exact_key = (obs.from_label, obs.gesture, obs.to_label, obs.responses)
        if exact_key in seen:
            continue
        seen.add(exact_key)
        by_gesture.setdefault(obs.gesture, []).append(obs)

    kinds: dict[str, str] = {}
    open_obs: list[_Obs] = []
    select_obs: list[_Obs] = []
    transform_obs: dict[str, list[_Obs]] = {}
    for gesture in sorted(by_gesture):
        observations = sorted(
            by_gesture[gesture],
            key=lambda o: (o.from_label, o.to_label, o.responses),
        )
        categories: set[str] = set()
        for obs in observations:
            if obs.from_channel is None:
                categories.add("open")
            elif obs.to_channel != obs.from_channel:
                categories.add("select")
            else:
                categories.add("transform")
        if len(categories) != 1:
            raise AmbiguityError(
                f"gesture {gesture!r} mixes transition kinds: {sorted(categories)}"
            )
        category = next(iter(categories))
        kinds[gesture] = category
        if category == "open":
            open_obs.extend(observations)
        elif category == "select":
            select_obs.extend(observations)
        else:
            transform_obs[gesture] = observations

    if not open_obs:
        raise AmbiguityError("no open transition observed")
    initial_rows: tuple[tuple[int, int], ...] | None = None
    initial_responses: int | None = None
    for obs in sorted(open_obs, key=lambda o: (o.gesture, o.to_label, o.responses)):
        if initial_rows is None:
            initial_rows = obs.to_rows
            initial_responses = obs.responses
        else:
            if obs.to_rows != initial_rows:
                raise AmbiguityError("open transitions disagree on initial rows")
            if obs.responses != initial_responses:
                raise AmbiguityError("open transitions disagree on response counts")
    assert initial_rows is not None and initial_responses is not None

    transform_outcomes: dict[tuple[tuple[tuple[int, int], ...], str], tuple[tuple[tuple[int, int], ...], int]] = {}
    for observations in transform_obs.values():
        for obs in observations:
            assert obs.from_rows is not None
            key = (obs.from_rows, obs.gesture)
            value = (obs.to_rows, obs.responses)
            previous = transform_outcomes.get(key)
            if previous is not None and previous != value:
                raise AmbiguityError(
                    f"conflicting transitions for from={obs.from_label!r}, gesture={obs.gesture!r}"
                )
            transform_outcomes[key] = value

    select_outcomes: dict[tuple[tuple[tuple[int, int], ...], str, str], tuple[tuple[tuple[int, int], ...], int]] = {}
    for obs in select_obs:
        assert obs.from_rows is not None
        key = (obs.from_rows, obs.gesture, obs.to_channel)
        value = (obs.to_rows, obs.responses)
        previous = select_outcomes.get(key)
        if previous is not None and previous != value:
            raise AmbiguityError(
                f"conflicting transitions for from={obs.from_label!r}, gesture={obs.gesture!r}"
            )
        select_outcomes[key] = value

    gesture_specs: dict[str, dict[str, Any]] = {}
    for gesture in sorted(by_gesture):
        category = kinds[gesture]
        if category == "open":
            responses_values = {o.responses for o in by_gesture[gesture]}
            if len(responses_values) != 1:
                raise AmbiguityError(f"open gesture {gesture!r} has ambiguous response counts")
            gesture_specs[gesture] = {
                "kind": "open",
                "responses": next(iter(responses_values)),
            }
        elif category == "select":
            gesture_specs[gesture] = {"kind": "select"}
        else:
            observations = transform_obs[gesture]
            responses_values = {o.responses for o in observations}
            if len(responses_values) != 1:
                raise AmbiguityError(
                    f"gesture {gesture!r} has ambiguous response counts: {sorted(responses_values)}"
                )
            responses = next(iter(responses_values))
            derived = [
                _derive_transform(obs.from_rows, obs.to_rows)
                for obs in observations
            ]
            signature = derived[0]
            if any(other != signature for other in derived[1:]):
                raise AmbiguityError(
                    f"gesture {gesture!r} has inconsistent effects across observations"
                )
            if signature[0] == "prepend":
                from_rows_values = {obs.from_rows for obs in observations}
                if len(from_rows_values) != 1:
                    raise AmbiguityError(
                        f"prepend gesture {gesture!r} is observed from different states"
                    )
                from_rows = next(iter(from_rows_values))
                prepend = signature[1]
                gesture_specs[gesture] = {
                    "kind": "prepend",
                    "from_rows": _rows_json(from_rows),
                    "prepend": _rows_json(prepend),
                    "responses": responses,
                }
            else:
                _, edits, deletes, appends = signature
                spec = {
                    "kind": "events",
                    "edit": [
                        {"id": row_id, "from": old_rev, "to": new_rev}
                        for row_id, old_rev, new_rev in edits
                    ],
                    "delete": list(deletes),
                    "append": _rows_json(appends),
                    "responses": responses,
                }
                _parse_events_effect(spec)
                gesture_specs[gesture] = spec

    state_refs: Counter[tuple[str, tuple[tuple[int, int], ...]]] = Counter()
    channels: set[str] = set()
    for observations in by_gesture.values():
        for obs in observations:
            states = {(obs.to_channel, obs.to_rows)}
            if obs.from_channel is not None and obs.from_rows is not None:
                states.add((obs.from_channel, obs.from_rows))
                channels.add(obs.from_channel)
            channels.add(obs.to_channel)
            for state in states:
                state_refs[state] += 1

    hit_candidates: list[int] = []
    for obs in sorted(
        select_obs,
        key=lambda o: (o.gesture, o.from_label, o.to_label, o.responses),
    ):
        if obs.to_rows == initial_rows:
            if obs.responses == initial_responses:
                continue
            hit_candidates.append(obs.responses)
        else:
            if state_refs[(obs.to_channel, obs.to_rows)] < 2:
                raise AmbiguityError(
                    f"select target {obs.to_label!r} is not an established cached state"
                )
            hit_candidates.append(obs.responses)
    if hit_candidates:
        if len(set(hit_candidates)) != 1:
            raise AmbiguityError(
                f"select cache-hit response counts are ambiguous: {sorted(set(hit_candidates))}"
            )
        hit_responses: int | None = hit_candidates[0]
    else:
        hit_responses = None

    return {
        "version": 1,
        "channels": sorted(channels),
        "initial": {
            "rows": _rows_json(initial_rows),
            "responses": initial_responses,
        },
        "gestures": {gesture: gesture_specs[gesture] for gesture in sorted(gesture_specs)},
        "select": {
            "gestures": sorted(g for g in kinds if kinds[g] == "select"),
            "cache_hit_responses": hit_responses,
            "cache_miss_responses": initial_responses,
        },
    }


def _parse_model(model: Any) -> tuple[
    tuple[tuple[int, int], ...],
    int,
    dict[str, dict[str, Any]],
    int | None,
    int,
]:
    if not isinstance(model, dict):
        raise AmbiguityError("model must be a dictionary")
    if model.get("version") != 1:
        raise AmbiguityError("unsupported or missing model version")
    initial = model.get("initial")
    if not isinstance(initial, dict):
        raise AmbiguityError("model initial section is missing")
    initial_rows = _rows_from_model(initial.get("rows"), "initial")
    initial_responses = _model_response(initial.get("responses"), "initial responses")

    raw_gestures = model.get("gestures")
    if not isinstance(raw_gestures, dict):
        raise AmbiguityError("model gestures section is missing")
    parsed_gestures: dict[str, dict[str, Any]] = {}
    for gesture, spec in raw_gestures.items():
        if not isinstance(gesture, str) or not gesture or not isinstance(spec, dict):
            raise AmbiguityError(f"malformed gesture spec: {gesture!r}")
        kind = spec.get("kind")
        if kind == "open":
            responses = _model_response(spec.get("responses"), f"{gesture} responses")
            if responses != initial_responses:
                raise AmbiguityError("open response count disagrees with initial response count")
            parsed_gestures[gesture] = {"kind": "open", "responses": responses}
        elif kind == "prepend":
            from_rows = _rows_from_model(spec.get("from_rows"), f"{gesture} from_rows")
            prepend = _rows_from_model(spec.get("prepend"), f"{gesture} prepend")
            if any(row_id in dict(from_rows) for row_id, _ in prepend):
                raise AmbiguityError(f"{gesture} prepend overlaps existing rows")
            if any(row_id >= min(dict(from_rows)) for row_id, _ in prepend):
                raise AmbiguityError(f"{gesture} prepend rows must precede existing rows")
            responses = _model_response(spec.get("responses"), f"{gesture} responses")
            parsed_gestures[gesture] = {
                "kind": "prepend",
                "from_rows": from_rows,
                "prepend": prepend,
                "responses": responses,
            }
        elif kind == "events":
            edits, deletes, appends = _parse_events_effect(spec)
            responses = _model_response(spec.get("responses"), f"{gesture} responses")
            parsed_gestures[gesture] = {
                "kind": "events",
                "edit": edits,
                "delete": deletes,
                "append": appends,
                "responses": responses,
            }
        elif kind == "select":
            parsed_gestures[gesture] = {"kind": "select"}
        else:
            raise AmbiguityError(f"unknown gesture kind {kind!r} for {gesture!r}")

    select = model.get("select")
    if not isinstance(select, dict):
        raise AmbiguityError("model select section is missing")
    listed_select = select.get("gestures")
    if not isinstance(listed_select, list) or not all(isinstance(g, str) for g in listed_select):
        raise AmbiguityError("model select gestures must be a list of strings")
    actual_select = sorted(g for g, spec in parsed_gestures.items() if spec["kind"] == "select")
    if sorted(listed_select) != actual_select:
        raise AmbiguityError("model select gesture list disagrees with gesture specs")

    hit_raw = select.get("cache_hit_responses")
    hit_responses = (
        None if hit_raw is None else _model_response(hit_raw, "select cache-hit responses")
    )
    miss_responses = _model_response(
        select.get("cache_miss_responses"), "select cache-miss responses"
    )
    return initial_rows, initial_responses, parsed_gestures, hit_responses, miss_responses


def predict(model: dict[str, Any], actions: list[tuple[str, str]]) -> list[dict[str, Any]]:
    """Predict transitions for ``(gesture, channel)`` actions.

    Raises :class:`AmbiguityError` for undetermined model behavior and
    :class:`PreconditionError` for invalid action preconditions or cache use.
    """
    initial_rows, _, gestures, hit_responses, miss_responses = _parse_model(model)
    if not isinstance(actions, (list, tuple)):
        raise PreconditionError("actions must be a list of (gesture, channel) pairs")

    current: str | None = None
    current_rows: tuple[tuple[int, int], ...] | None = None
    cache: dict[str, tuple[tuple[int, int], ...]] = {}
    result: list[dict[str, Any]] = []

    for index, action in enumerate(actions):
        if not isinstance(action, (list, tuple)) or len(action) != 2:
            raise PreconditionError(f"action {index} must be a (gesture, channel) pair")
        gesture, channel = action
        if not isinstance(gesture, str) or gesture not in gestures:
            raise PreconditionError(f"action {index}: unknown or unlearned gesture {gesture!r}")
        if (
            not isinstance(channel, str)
            or channel == "start"
            or not _CHANNEL_RE.fullmatch(channel)
        ):
            raise PreconditionError(f"action {index}: invalid channel {channel!r}")

        spec = gestures[gesture]
        kind = spec["kind"]
        before = "start" if current is None else _fmt_state(current, current_rows)
        assert current_rows is not None or current is None

        if kind == "open":
            if current is not None:
                raise PreconditionError(f"action {index}: open requires the start state")
            if channel in cache:
                raise PreconditionError(f"action {index}: channel {channel!r} is already cached")
            rows = initial_rows
            responses = spec["responses"]
            cache[channel] = rows
            current = channel
            current_rows = rows
        elif kind == "prepend":
            if current is None or current_rows is None:
                raise PreconditionError(f"action {index}: {gesture} requires an open channel")
            if channel != current:
                raise PreconditionError(
                    f"action {index}: {gesture} channel {channel!r} does not match current {current!r}"
                )
            if current_rows != spec["from_rows"]:
                raise PreconditionError(
                    f"action {index}: {gesture} precondition rows do not match current state"
                )
            prepend = spec["prepend"]
            existing_ids = {row_id for row_id, _ in current_rows}
            if any(row_id in existing_ids for row_id, _ in prepend):
                raise PreconditionError(f"action {index}: {gesture} would duplicate existing rows")
            rows = tuple(sorted(prepend + current_rows))
            responses = spec["responses"]
            cache[current] = rows
            current_rows = rows
        elif kind == "events":
            if current is None or current_rows is None:
                raise PreconditionError(f"action {index}: {gesture} requires an open channel")
            if channel != current:
                raise PreconditionError(
                    f"action {index}: {gesture} channel {channel!r} does not match current {current!r}"
                )
            state = dict(current_rows)
            for row_id, old_rev, _ in spec["edit"]:
                if row_id not in state:
                    raise PreconditionError(
                        f"action {index}: {gesture} edit target row {row_id} is not loaded"
                    )
                if state[row_id] != old_rev:
                    raise PreconditionError(
                        f"action {index}: {gesture} edit target row {row_id} has revision "
                        f"{state[row_id]}, expected {old_rev}"
                    )
            for row_id in spec["delete"]:
                if row_id not in state:
                    raise PreconditionError(
                        f"action {index}: {gesture} delete target row {row_id} is not loaded"
                    )
            for row_id, _ in spec["append"]:
                if row_id in state:
                    raise PreconditionError(
                        f"action {index}: {gesture} append target row {row_id} already exists"
                    )
            for row_id, _, new_rev in spec["edit"]:
                state[row_id] = new_rev
            for row_id in spec["delete"]:
                del state[row_id]
            for row_id, rev in spec["append"]:
                state[row_id] = rev
            rows = tuple(sorted(state.items()))
            responses = spec["responses"]
            cache[current] = rows
            current_rows = rows
        elif kind == "select":
            if current is None or current_rows is None:
                raise PreconditionError(f"action {index}: {gesture} requires an open channel")
            if channel == current:
                raise PreconditionError(
                    f"action {index}: {gesture} must select a different channel"
                )
            cache[current] = current_rows
            if channel in cache:
                if hit_responses is None:
                    raise AmbiguityError(
                        f"action {index}: cache-hit response count was not learned"
                    )
                rows = cache[channel]
                responses = hit_responses
            else:
                rows = initial_rows
                responses = miss_responses
                cache[channel] = rows
            current = channel
            current_rows = rows
        else:  # pragma: no cover - _parse_model already rejects unknown kinds
            raise AmbiguityError(f"unhandled gesture kind {kind!r}")

        result.append(
            {
                "from": before,
                "gesture": gesture,
                "to": _fmt_state(current, current_rows),
                "responses": responses,
            }
        )
    return result
