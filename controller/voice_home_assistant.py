"""Execute a configured voice action using Home Assistant's REST API."""

from __future__ import annotations

import asyncio
from datetime import datetime, timezone
import math
import re

import aiohttp
from yarl import URL


class HomeAssistantError(RuntimeError):
    """A Home Assistant failure with a message safe to speak to the user."""


_ENTITY_ID = re.compile(r"[a-z0-9_]+\.[a-z0-9_]+")
_SERVICES = {
    "light.turn_on": "/api/services/light/turn_on",
    "script.turn_on": "/api/services/script/turn_on",
}
_REQUEST_TIMEOUT = 4.0
_VERIFICATION_TIMEOUT = 4.0
_VERIFICATION_INTERVAL = 0.2
_UNKNOWN_OUTCOME = "I couldn't confirm whether Home Assistant carried out the request"


def _trusted_origin(origin: str) -> URL:
    if not isinstance(origin, str) or re.search(r"[\s\x00-\x1f\x7f\\]", origin):
        raise HomeAssistantError("The Home Assistant address is invalid.")
    try:
        # Keep the original path so a dot segment cannot normalize to '/'.
        raw_url = URL(origin, encoded=True)
        url = URL(origin)
    except (ValueError, TypeError):
        raise HomeAssistantError("The Home Assistant address is invalid.") from None
    if (
        url.scheme not in {"http", "https"}
        or not url.raw_host
        or url.user is not None
        or "?" in origin
        or "#" in origin
        or raw_url.raw_path != "/"
    ):
        raise HomeAssistantError("Use a Home Assistant address without credentials or a path.")
    # Match the observer's loopback exception; other origins require TLS.
    if url.scheme == "http" and url.raw_host.lower() not in {"localhost", "127.0.0.1", "::1"}:
        raise HomeAssistantError("Home Assistant requires HTTPS outside loopback.")
    return URL(origin)


def _valid_entity(entity_id: str | None) -> bool:
    return isinstance(entity_id, str) and _ENTITY_ID.fullmatch(entity_id) is not None


def _valid_state(state: object) -> bool:
    return isinstance(state, str) and 0 < len(state) <= 255 and state.isprintable() and bool(state.strip())


async def _read_entity(client: aiohttp.ClientSession, url: URL, entity_id: str) -> dict:
    try:
        async with client.get(url.with_path(f"/api/states/{entity_id}"), allow_redirects=False) as response:
            if response.status != 200:
                raise HomeAssistantError("I couldn't read the Home Assistant entity state.")
            data = await response.json()
    except (aiohttp.ClientError, TimeoutError, ValueError):
        raise HomeAssistantError("I couldn't read the Home Assistant entity state.") from None

    if not isinstance(data, dict) or data.get("entity_id") != entity_id or not _valid_state(data.get("state")):
        raise HomeAssistantError("Home Assistant didn't return a usable state for the requested entity.")
    return data


async def _read_state(client: aiohttp.ClientSession, url: URL, entity_id: str) -> str:
    return (await _read_entity(client, url, entity_id))["state"]


async def read_power(origin: str, token: str, entity_id: str, *, max_age_seconds: int = 300) -> str:
    url = _trusted_origin(origin)
    if not _valid_entity(entity_id) or not entity_id.startswith("sensor.") or not re.fullmatch(r"[!-~]+", token):
        raise HomeAssistantError("The configured power sensor or credential is invalid.")
    async with aiohttp.ClientSession(
        headers={"Authorization": f"Bearer {token}"}, timeout=aiohttp.ClientTimeout(total=_REQUEST_TIMEOUT),
    ) as client:
        data = await _read_entity(client, url, entity_id)
    try:
        attributes = data["attributes"]
        scale = {"mW": 0.001, "W": 1, "kW": 1000}[attributes["unit_of_measurement"]]
        watts = float(data["state"]) * scale
        observed = datetime.fromisoformat(data.get("last_reported") or data["last_updated"])
        age = (datetime.now(timezone.utc) - observed).total_seconds()
        if attributes.get("device_class") != "power" or not math.isfinite(watts) or not 0 <= age <= max_age_seconds:
            raise ValueError
    except (AttributeError, KeyError, TypeError, ValueError, OverflowError):
        raise HomeAssistantError("I don't have a fresh power measurement in watts for that fixture.") from None
    return f"The configured fixture sensor reports {watts:g} watts."


async def execute(
    *,
    origin: str,
    token: str,
    operation: str,
    entity_id: str,
    verify_entity_id: str | None = None,
    verify_state: str | None = None,
) -> str:
    """Run one configured operation and return feedback suitable for voice."""
    url = _trusted_origin(origin)
    if not isinstance(token, str) or re.fullmatch(r"[!-~]+", token) is None:
        raise HomeAssistantError("The Home Assistant credential is missing or invalid.")
    if not _valid_entity(entity_id):
        raise HomeAssistantError("The configured Home Assistant entity is invalid.")
    if operation not in ("read_state", "light.turn_on", "script.turn_on"):
        raise HomeAssistantError("That Home Assistant operation isn't supported.")

    readback_entity, expected_state = entity_id, "on"
    if operation == "script.turn_on":
        if not entity_id.startswith("script."):
            raise HomeAssistantError("A script operation requires a script entity.")
        if (
            verify_entity_id is None
            or not _valid_entity(verify_entity_id)
            or verify_state is None
            or not _valid_state(verify_state)
        ):
            raise HomeAssistantError("A script operation requires a verification entity and state.")
        readback_entity, expected_state = verify_entity_id, verify_state
    elif verify_entity_id is not None or verify_state is not None:
        raise HomeAssistantError("Only script operations use a configured verification entity and state.")
    elif operation == "light.turn_on" and not entity_id.startswith("light."):
        raise HomeAssistantError("A light operation requires a light entity.")

    async with aiohttp.ClientSession(
        headers={"Authorization": f"Bearer {token}"},
        timeout=aiohttp.ClientTimeout(total=_REQUEST_TIMEOUT),
    ) as client:
        if operation == "read_state":
            state = await _read_state(client, url, entity_id)
            return f"{entity_id} is {state}."

        try:
            async with client.post(
                url.with_path(_SERVICES[operation]),
                json={"entity_id": entity_id},
                allow_redirects=False,
            ) as response:
                status = response.status
        except (aiohttp.ClientError, TimeoutError, ValueError):
            status = None

        if status is not None and 400 <= status < 500 and status != 408:
            raise HomeAssistantError("Home Assistant rejected the request.")
        if status is None or not 200 <= status < 300:
            if operation == "light.turn_on":
                # A fresh observation can establish the light's state, but cannot
                # tell whether this request caused it. Never repeat the POST.
                try:
                    state = await _read_state(client, url, entity_id)
                except HomeAssistantError:
                    pass
                else:
                    if state == "on":
                        return f"{_UNKNOWN_OUTCOME}, but the light is on."
            return f"{_UNKNOWN_OUTCOME}."

        # Scripts can finish after the service accepts them. Retry only successful
        # reads that have not yet reached the expected state, never the POST.
        try:
            async with asyncio.timeout(_VERIFICATION_TIMEOUT):
                while await _read_state(client, url, readback_entity) != expected_state:
                    await asyncio.sleep(_VERIFICATION_INTERVAL)
        except (HomeAssistantError, TimeoutError):
            return "Home Assistant accepted the request, but I couldn't verify the result."

        if operation == "light.turn_on":
            return "The light is on."
        return "Home Assistant accepted the script request, and I observed the expected state."
