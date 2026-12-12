"""Read-only Home Assistant provider: scoped snapshots and state changes.

Run with ``python -m controller.home_assistant_observer``. The provider is
operator-configured and does not expose a controller API or send HA actions.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import re
from collections.abc import AsyncIterator, Iterable
from datetime import datetime, timezone
from typing import Any

import aiohttp
from yarl import URL


class ObserverError(RuntimeError):
    """The provider connection or protocol did not meet the observer contract."""


async def _reject_redirect(*_args: Any) -> None:
    raise ObserverError("Home Assistant WebSocket redirects are not allowed")


class HomeAssistantObserver:
    def __init__(self, origin: str, token: str, instance: str, entities: Iterable[str]):
        url = URL(origin)
        if (
            url.scheme not in {"http", "https"}
            or not url.host
            or url.user is not None
            or url.query_string
            or url.fragment
            or url.path != "/"
        ):
            raise ValueError("Use a Home Assistant HTTP(S) origin without credentials or a path")
        if url.scheme == "http" and url.host not in {"localhost", "127.0.0.1", "::1"}:
            raise ValueError("Non-loopback Home Assistant connections require HTTPS")
        self.entities = frozenset(entities)
        if not token or not instance or not self.entities or not all(
            re.fullmatch(r"[a-z0-9_]+\.[a-z0-9_]+", entity) for entity in self.entities
        ):
            raise ValueError("A token, instance ID and explicit entity IDs are required")
        self.url = url.with_scheme("wss" if url.scheme == "https" else "ws").with_path("/api/websocket")
        self._token = token
        self.instance = instance

    async def records(self) -> AsyncIterator[dict[str, Any]]:
        """Observe one connection. EOF or failure invalidates its observations."""
        trace = aiohttp.TraceConfig()
        trace.on_request_redirect.append(_reject_redirect)
        try:
            async with aiohttp.ClientSession(
                timeout=aiohttp.ClientTimeout(total=15), trace_configs=[trace]
            ) as client:
                async with client.ws_connect(self.url, heartbeat=20) as socket:
                    async with asyncio.timeout(15):
                        greeting = await self._receive(socket)
                        if greeting.get("type") != "auth_required":
                            raise ObserverError("Home Assistant did not request authentication")
                        await socket.send_json({"type": "auth", "access_token": self._token})
                        if (await self._receive(socket)).get("type") != "auth_ok":
                            raise ObserverError("Home Assistant authentication failed")
                        # HA installs this scoped subscription and sends its initial
                        # state on the same stream without a snapshot/subscribe gap.
                        await socket.send_json({
                            "id": 1, "type": "subscribe_entities", "entity_ids": sorted(self.entities)
                        })
                        result = await self._receive(socket)
                        if (
                            result.get("id") != 1
                            or result.get("type") != "result"
                            or result.get("success") is not True
                        ):
                            raise ObserverError("Home Assistant rejected entity observation")
                        initial = self._entity_event(await self._receive(socket))
                        if set(initial) != {"a"} or not isinstance(initial["a"], dict):
                            raise ObserverError("Home Assistant returned an invalid entity snapshot")
                        states = {
                            entity: self._project(entity, state)
                            for entity, state in initial["a"].items() if entity in self.entities
                        }
                    yield {
                        "kind": "snapshot",
                        "instance": self.instance,
                        "version": greeting.get("ha_version"),
                        "states": [state.copy() for state in states.values()],
                    }
                    while True:
                        event = self._entity_event(await self._receive(socket))
                        for entity, raw in event.get("a", {}).items():
                            if entity in self.entities:
                                states[entity] = self._project(entity, raw)
                                yield self._change(entity, states[entity])
                        for entity, diff in event.get("c", {}).items():
                            if entity in self.entities:
                                if entity not in states:
                                    raise ObserverError("Home Assistant updated an unknown entity")
                                states[entity] = self._project(entity, diff["+"], states[entity])
                                yield self._change(entity, states[entity])
                        for entity in event.get("r", []):
                            if entity in self.entities:
                                states.pop(entity, None)
                                yield self._change(entity, None)
        except (aiohttp.ClientError, TimeoutError, ValueError, TypeError, AttributeError, KeyError, OverflowError):
            raise ObserverError("Home Assistant connection or protocol failed") from None

    def _change(self, entity: str, state: dict[str, Any] | None) -> dict[str, Any]:
        return {
            "kind": "state_changed", "instance": self.instance, "entity_id": entity,
            "state": state.copy() if state is not None else None,
        }

    @staticmethod
    def _project(entity: str, raw: dict[str, Any], previous: dict[str, Any] | None = None) -> dict[str, Any]:
        state = previous.copy() if previous is not None else {"entity_id": entity}
        if "s" in raw:
            if not isinstance(raw["s"], str):
                raise ObserverError("Home Assistant returned a non-text entity state")
            state["state"] = raw["s"]
        if "lc" in raw:
            changed = datetime.fromtimestamp(raw["lc"], timezone.utc).isoformat()
            state.update(last_changed=changed, last_updated=changed)
        if "lu" in raw:
            state["last_updated"] = datetime.fromtimestamp(raw["lu"], timezone.utc).isoformat()
        if "state" not in state or "last_changed" not in state:
            raise ObserverError("Home Assistant returned an incomplete entity state")
        return state

    @staticmethod
    def _entity_event(frame: dict[str, Any]) -> dict[str, Any]:
        event = frame.get("event")
        if frame.get("type") != "event" or frame.get("id") != 1 or not isinstance(event, dict):
            raise ObserverError("Invalid Home Assistant entity event")
        return event

    @staticmethod
    async def _receive(socket) -> dict[str, Any]:
        frame = await socket.receive_json()
        if not isinstance(frame, dict):
            raise ObserverError("Invalid Home Assistant WebSocket message")
        return frame


def _sdk_record(observer: HomeAssistantObserver, record: dict[str, Any], generation: int) -> dict[str, Any]:
    """Project normalized observer records, with provenance from the local stream."""
    def state_row(state: dict[str, Any]) -> dict[str, Any]:
        return {field: state[field] for field in ("entity_id", "state", "last_changed", "last_updated")}

    kind = record["kind"]
    if record["instance"] != observer.instance:
        raise ObserverError("Entity observation does not match the configured instance")
    envelope = {"kind": kind, "instance": observer.instance, "generation": generation}
    if kind == "snapshot":
        version = record.get("version")
        if not isinstance(version, str) or not version:
            raise ObserverError("Home Assistant did not report a version for the SDK draft snapshot")
        return envelope | {"version": version, "states": [
            state_row(state) for state in record["states"] if state["entity_id"] in observer.entities
        ]}
    if kind == "state_changed":
        entity = record["entity_id"]
        state = record["state"]
        if entity not in observer.entities or (state is not None and state["entity_id"] != entity):
            raise ObserverError("Entity change does not match the configured scope")
        return envelope | {"entity_id": entity, "state": state_row(state) if state is not None else None}
    raise ObserverError("Unexpected entity observation record")


async def stream(observer: HomeAssistantObserver, watch: bool, *, output_format: str = "legacy") -> None:
    retry = 1
    sdk_draft = output_format == "sdk-draft"
    generation = 0
    while True:
        established = False
        records = observer.records()
        try:
            async for record in records:
                if sdk_draft:
                    if established:
                        if record["kind"] != "state_changed":
                            raise ObserverError("Expected an entity change after the snapshot")
                        record = _sdk_record(observer, record, generation)
                    else:
                        if record["kind"] != "snapshot":
                            raise ObserverError("Expected a snapshot at the start of the connection")
                        record = _sdk_record(observer, record, generation + 1)
                        generation += 1
                        established = True
                print(json.dumps(record), flush=True)
                retry = 1
                if not watch:
                    return
        except ObserverError:
            if not watch:
                raise
        finally:
            await records.aclose()
        if not sdk_draft or established:
            disconnected = {"kind": "disconnected", "instance": observer.instance}
            if sdk_draft:
                disconnected["generation"] = generation
            print(json.dumps(disconnected), flush=True)
        await asyncio.sleep(retry)
        retry = min(retry * 2, 30)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--origin", required=True)
    parser.add_argument("--instance", required=True)
    parser.add_argument("--entity", action="append", required=True)
    parser.add_argument("--watch", action="store_true")
    parser.add_argument("--format", choices=("legacy", "sdk-draft"), default="legacy")
    args = parser.parse_args()
    try:
        observer = HomeAssistantObserver(args.origin, os.environ.get("OZMA_HA_TOKEN", ""), args.instance, args.entity)
        asyncio.run(stream(observer, args.watch, output_format=args.format))
    except (ValueError, ObserverError) as error:
        parser.exit(1, f"{error}\n")
    except KeyboardInterrupt:
        parser.exit(130)


if __name__ == "__main__":
    main()
