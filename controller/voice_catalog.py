"""Deployment-bound movie catalogue offers that delegate playback to receivers."""

import asyncio
from dataclasses import dataclass
import json
import re
from urllib.parse import urlsplit

import httpx
from pydantic import BaseModel, ConfigDict, Field

from .intent_fulfillment import Result, Status


class Catalog(BaseModel):
    model_config = ConfigDict(extra="forbid")
    provider: str
    endpoint: str
    destinations: list[str] = Field(min_length=1)


class Offer(BaseModel):
    model_config = ConfigDict(extra="forbid")
    subject: str
    title: str
    destination: str
    reference: str
    entitlement: str
    codec: str | None = None
    width: int | None = Field(default=None, gt=0)
    height: int | None = Field(default=None, gt=0)


class Receiver(BaseModel):
    model_config = ConfigDict(extra="forbid")
    codecs: set[str] = Field(min_length=1)
    max_width: int = Field(gt=0)
    max_height: int = Field(gt=0)


@dataclass(frozen=True)
class CatalogRoute:
    catalog: Catalog
    offer: Offer

def parse_movie_request(text: str, providers: set[str], destinations: set[str]) -> tuple[str, str | None, str] | None:
    """Interpret a source and a receiver independently, without dropping unknown qualifiers."""
    match = re.fullmatch(r"play\s+(.+)", text.strip(), re.I)
    if not match:
        return None
    title, source, destination = match[1], None, None
    sources = {name.casefold(): name for name in providers}
    outputs = {name.replace('-', ' ').casefold(): name for name in sorted(destinations)}
    outputs.update({'display': 'virtual-display', 'virtual display': 'virtual-display'})
    # Peel recognized suffixes from the right. Internal prepositions can
    # belong to the title (e.g. Murder on the Orient Express).
    while qualifier := re.fullmatch(r"(.+)\s+(from|on)\s+(.+)", title, re.I):
        prefix, relation, value = qualifier.groups()
        key = value.casefold().removeprefix('the ')
        output = outputs.get(key.replace('-', ' '))
        if (destination is not None or source is not None) and not output and key not in sources:
            if relation.casefold() != 'from':
                break
        if relation.casefold() == 'on' and (output or key not in sources):
            if destination is not None:
                return None
            destination = output or value
        else:
            if source is not None:
                return None
            source = sources.get(key, value)
        title = prefix
    return title, source, destination or 'virtual-display'


async def _call(catalog: Catalog, operation: str, data: dict) -> dict:
    endpoint = urlsplit(catalog.endpoint)
    if (
        endpoint.username is not None or endpoint.password is not None or endpoint.query or endpoint.fragment
        or not endpoint.hostname or (endpoint.scheme != "https" and not (
            endpoint.scheme == "http" and endpoint.hostname in {"127.0.0.1", "localhost", "::1"}
        ))
    ):
        raise ValueError("Invalid catalogue endpoint")
    async with asyncio.timeout(5), httpx.AsyncClient(trust_env=False) as client:
        async with client.stream("POST", catalog.endpoint.rstrip("/") + "/" + operation, json=data) as response:
            response.raise_for_status()
            content = bytearray()
            async for chunk in response.aiter_bytes():
                content.extend(chunk)
                if len(content) > 65536:
                    raise ValueError("Catalogue reply too large")
    reply = json.loads(content)
    if not isinstance(reply, dict):
        raise ValueError("Invalid catalogue reply")
    return reply


async def find_catalog_routes(
    title: str, catalogs: list[Catalog], *, source: str | None, destination: str, receiver: Receiver | None = None,
) -> list[CatalogRoute] | Result:
    routes = []
    unavailable = False
    for catalog in catalogs:
        if source and catalog.provider.casefold() != source.casefold():
            continue
        if destination not in catalog.destinations:
            continue
        try:
            reply = await _call(catalog, "search", {"title": title, "kind": "movie", "destination": destination})
            for item in reply["offers"]:
                offer = Offer.model_validate(item)
                if offer.entitlement == "included" and offer.destination == destination and (receiver is None or (
                    offer.codec in receiver.codecs and offer.width is not None and offer.height is not None
                    and offer.width <= receiver.max_width and offer.height <= receiver.max_height
                )):
                    routes.append(CatalogRoute(catalog, offer))
                elif offer.destination == destination:
                    unavailable = True
        except (httpx.HTTPError, TimeoutError, ValueError, KeyError, TypeError):
            unavailable = True
    if not routes:
        return Result(Status.UNAVAILABLE if unavailable else Status.NOT_FOUND,
                      "I couldn't verify a catalogue offer for that title on this display.")
    if len({route.offer.subject for route in routes}) != 1:
        return Result(Status.REJECTED, "I found more than one matching movie. Which edition did you mean?")
    return routes

async def play_routes(routes: list[CatalogRoute], destination: str) -> Result:
    for route in routes:
        try:
            result = await _call(route.catalog, "play", {
                "reference": route.offer.reference, "subject": route.offer.subject, "destination": destination,
            })
        except (httpx.HTTPError, TimeoutError, ValueError):
            return Result(Status.UNKNOWN, "I couldn't verify whether the catalogue provider started playback.")
        if result.get("status") == "rejected":
            continue
        if (
            result.get("status") == "launched"
            and result.get("subject") == route.offer.subject
            and result.get("destination") == destination
        ):
            return Result(
                Status.LAUNCHED,
                f"Opened {route.offer.title} on {destination}; playback has not been verified.",
            )
        if result.get("status") == "playing" and result.get("subject") == route.offer.subject and result.get("destination") == destination:
            return Result(Status.FULFILLED, f"Playing {route.offer.title} from {route.catalog.provider}.")
        return Result(Status.UNKNOWN, "The catalogue provider hasn't verified playback on the requested display.")
    return Result(Status.UNAVAILABLE, "I found that movie, but couldn't verify an included playback offer for this display.")

async def play_catalog_movie(
    title: str, catalogs: list[Catalog], *, source: str | None, destination: str, receiver: Receiver | None = None,
) -> Result:
    routes = await find_catalog_routes(title, catalogs, source=source, destination=destination, receiver=receiver)
    return routes if isinstance(routes, Result) else await play_routes(routes, destination)
