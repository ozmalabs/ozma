"""Viewer-scoped Jellyfin sequences. Config keys are spoken playlist names;
entries are exact movie titles or ``series:Title``. Series rotate in list order.
Handoff: checkpoint_sequence(config, expected_mpv_path, seconds) saves only a
matching active item; the caller must verify ownership of its playback session.
For a handoff, read mpv's current `path` query parameter `ozma_owner`. The tag
is part of the confirmed load itself, not a separately updated mpv property.
"""

import asyncio
from datetime import date
import hashlib
import json
import math
import os
from pathlib import Path
import re
from tempfile import NamedTemporaryFile

from pydantic import BaseModel, Field
from yarl import URL

from .jellyfin_auth import jellyfin_authorization_header
from .media_router import MediaRouter, MediaRouterConfig, MediaRouterError
from .voice_display import DisplayError, play
from .voice_live import playback_owner


class SequenceConfig(BaseModel):
    state_path: Path
    playlists: dict[str, list[str]] = Field(default_factory=dict)


MACHETE = [
    "A New Hope",
    "The Empire Strikes Back",
    "Attack of the Clones",
    "Revenge of the Sith",
    "Return of the Jedi",
]
_lock = asyncio.Lock()


class SequenceError(Exception):
    pass


def _id(value):
    if not re.fullmatch(r"[a-fA-F0-9-]{32,36}", value):
        raise SequenceError("Jellyfin returned an invalid item ID.")
    return value


class SequenceAdapter:
    def __init__(self, jellyfin, token):
        self.origin = URL(jellyfin.origin)
        if (
            (
                self.origin.scheme != "https"
                and not (
                    self.origin.scheme == "http"
                    and self.origin.host in {"localhost", "127.0.0.1", "::1"}
                )
            )
            or self.origin.user
            or self.origin.query
            or self.origin.fragment
            or self.origin.path != "/"
        ):
            raise SequenceError("A secure Jellyfin origin is required.")
        if not re.fullmatch(r"[\w.~-]+", token):
            raise SequenceError("A Jellyfin credential is required.")
        self.user = jellyfin.user_id
        self.token = token
        self.socket = jellyfin.display_socket
        self.router = MediaRouter(
            MediaRouterConfig(
                jellyfin_url=str(self.origin).rstrip("/"),
                jellyfin_api_key=token,
                jellyfin_user_id=self.user,
            )
        )

    async def find(self, title, kind):
        items = await self.router.search_jellyfin(title, kind, limit=100)
        matches = [
            i.raw
            for i in items
            if i.title.casefold() == title.casefold()
            or (
                title in MACHETE and i.title.casefold().endswith(" " + title.casefold())
            )
        ]
        if len(matches) != 1:
            raise SequenceError(
                f"No unique {kind} match for {title} in your Jellyfin library."
            )
        return matches[0]

    async def episodes(self, series):
        rows = (
            await self.router._jellyfin(
                "/Shows/" + _id(series["Id"]) + "/Episodes",
                {
                    "UserId": self.user,
                    "Fields": "PremiereDate",
                    "EnableUserData": "true",
                },
            )
        )["Items"]
        regular = {}
        for row in rows:
            key = row.get("ParentIndexNumber"), row.get("IndexNumber")
            if not all(isinstance(n, int) and n > 0 for n in key) or row.get(
                "IsVirtualItem"
            ):
                continue
            if str(row.get("PremiereDate") or "")[:10] > date.today().isoformat():
                continue
            if "Played" not in (row.get("UserData") or {}):
                raise SequenceError("Viewing history is unavailable for this profile.")
            if key not in regular or row["UserData"]["Played"]:
                regular[key] = row
        return [regular[k] for k in sorted(regular)]

    def path(self, item):
        return str(
            self.origin.with_path("/Videos/" + _id(item["Id"]) + "/stream").with_query(
                Static="true"
            )
        )

    async def start(self, path):
        await play(self.socket, path, jellyfin_authorization_header(self.token))

    async def command(self, *args):
        async with asyncio.timeout(4):
            reader, writer = await asyncio.open_unix_connection(self.socket)
            try:
                writer.write(
                    json.dumps({"command": args, "request_id": 1}).encode() + b"\n"
                )
                await writer.drain()
                while line := await reader.readline():
                    reply = json.loads(line)
                    if reply.get("request_id") == 1:
                        if reply.get("error") == "property unavailable" and args == (
                            "get_property",
                            "path",
                        ):
                            return None
                        if reply.get("error") != "success":
                            break
                        return reply.get("data")
                raise SequenceError("The display did not confirm the control.")
            finally:
                writer.close()
                await writer.wait_closed()


def _file(config):
    base = Path(config.sequences.state_path)
    scope = hashlib.sha256(
        json.dumps([config.jellyfin.origin, config.jellyfin.user_id]).encode()
    ).hexdigest()[:24]
    return base.with_name(base.name + "." + scope)


def _receiver(config):
    return str(getattr(config.jellyfin, "display_socket", "local"))


def _load(config):
    try:
        data = json.loads(_file(config).read_text())
        session = data.get("sessions", {}).get(_receiver(config), {})
        return {"saved": data.get("saved", {}), **session}
    except FileNotFoundError:
        return {}


def _save(config, state):
    path = _file(config)
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    try:
        data = json.loads(path.read_text())
    except FileNotFoundError:
        data = {}
    data["saved"] = state.get("saved", {})
    data.setdefault("sessions", {})[_receiver(config)] = {k: v for k, v in state.items() if k != "saved"}
    with NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as f:
        json.dump(data, f)
        f.flush()
        os.fsync(f.fileno())
    os.replace(f.name, path)


def active_intent(config):
    """Return the occurrence attached to this receiver's confirmed sequence load."""
    state = _load(config)
    record = state.get('lists', {}).get(state.get('active'), {})
    return record.get('intent')


def record_handoff(config, occurrence, **changes):
    state = _load(config)
    record = state.get('lists', {}).get(state.get('active'), {})
    intent = record.get('intent')
    if not intent or intent['occurrence'] != occurrence:
        return False
    intent.update(changes)
    _save(config, state)
    return True


async def checkpoint_sequence(config, expected_path, seconds):
    async with _lock:
        state = _load(config)
        record = state.get("lists", {}).get(state.get("active"), {})
        if (
            not expected_path
            or record.get("path") != expected_path
            or not math.isfinite(seconds)
            or seconds < 0
        ):
            return False
        record["seconds"] = seconds
        _save(config, state)
        return True


async def _status(adapter, title, new):
    if new:
        try:
            series = await adapter.find(title, "series")
        except SequenceError:
            episode = await adapter.find(title, "episode")
            series = {"Id": episode["SeriesId"], "Name": episode["SeriesName"]}
    else:
        series = await adapter.find(title, "series")
    episodes = await adapter.episodes(series)
    remaining = [e for e in episodes if not e["UserData"]["Played"]]
    if new:
        return (
            f"The latest unwatched regular episode of {series['Name']} in your Jellyfin library is {remaining[-1]['Name']}."
            if remaining
            else f"No unwatched regular episodes of {series['Name']} in your Jellyfin library."
        )
    return f"You have {len(remaining)} of {len(episodes)} regular episodes of {series['Name']} remaining in your Jellyfin library."


async def _choose(adapter, entries, record, advance):
    cursor = record.get("index", -1)
    rotation = any(e.lower().startswith("series:") for e in entries)
    start = cursor + 1 if advance else max(cursor, 0)
    for offset in range(len(entries)):
        i = start + offset
        if i >= len(entries) and not rotation:
            break
        i %= len(entries)
        entry = entries[i]
        if not entry.lower().startswith("series:"):
            item = await adapter.find(entry.removeprefix("movie:"), "movie")
            return i, item, item["Name"]
        series = await adapter.find(entry.split(":", 1)[1].strip(), "series")
        episodes = await adapter.episodes(series)
        excluded = record.get("skipped", [])
        for item in episodes:
            if not item["UserData"]["Played"] and item["Id"] not in excluded:
                return i, item, f"{series['Name']}: {item['Name']}"
    raise SequenceError("No more eligible entries in this playlist.")


async def handle_sequence(text, config, token) -> str | None:
    if not getattr(config, "sequences", None):
        return None
    words = text.strip().rstrip(".?!").casefold()
    lists = {k.casefold(): v for k, v in config.sequences.playlists.items()}
    lists.setdefault("star wars in machete order", MACHETE)
    named = re.fullmatch(
        r"(play|resume|restart|put on|what(?: is|'s) (?:the )?next(?: show| episode| film)? in) (.+)",
        words,
    )
    count = re.fullmatch(
        r"how many episodes (?:do i have (?:to go|left)|are (?:left|remaining)) (?:on|of|in) (.+)",
        words,
    )
    new = re.fullmatch(r"is there a new (.+?)(?: out)?(?: yet)?", words)
    seek = re.fullmatch(
        r"(?:seek|skip) (forward|back|backward) (\d{1,5}) seconds?", words
    )
    skips = {
        "skip this episode",
        "skip this film",
        "next film",
        "next episode",
        "next movie",
        "skip this item",
    }
    controls = skips | {"resume", "restart this", "skip", "start over"}
    name = named[2] if named and named[2] in lists else None
    create = re.fullmatch(
        r"(?:make|create) (?:a )?playlist (?:called |named )?(.+?) (?:with|containing) (.+)",
        text.strip().rstrip(".?!"),
        re.I,
    )
    if not (name or named or create or count or new or seek or words in controls):
        return None
    try:
        async with _lock:
            if not config.jellyfin or not config.jellyfin.user_id:
                return (
                    "Select a Jellyfin viewing profile first."
                    if name or count or new or create
                    else None
                )
            state = _load(config)
            lists.update(state.get("saved", {}))
            if named and not name:
                name = named[2] if named[2] in lists else None
                if not name and words != "restart this":
                    return None
            adapter = SequenceAdapter(config.jellyfin, token)
            if create:
                title = create[1].strip().casefold()
                if title in lists:
                    return "A playlist with that name already exists."
                entries = []
                for entry in re.split(
                    r",\s*(?:then\s+)?|\s+then\s+", create[2], flags=re.I
                ):
                    series = re.fullmatch(
                        r"(?:the )?series[: ]+(.+)", entry.strip(), re.I
                    )
                    item = await adapter.find(
                        series[1] if series else entry.strip(),
                        "series" if series else "movie",
                    )
                    entries.append(("series:" if series else "") + item["Name"])
                state.setdefault("saved", {})[title] = entries
                _save(config, state)
                return f"Saved {title} with {len(entries)} entries."
            if count or new:
                return await _status(
                    adapter, (count or new)[1].strip('"“”‘’'), bool(new)
                )
            name = name or state.get("active")
            if name not in lists:
                return None
            if words in {"skip", "start over"}:
                return "Do you mean this item or the playlist?"
            records = state.setdefault("lists", {})
            record = records.get(name, {}).copy()
            entries = lists[name]
            if named and named[1] == "restart" and words != "restart this":
                record = {}
            if record and record.get("entries") != entries:
                return "The playlist changed. Restart the named playlist to use its new order."
            if seek or words == "restart this":
                if (
                    not record
                    or await adapter.command("get_property", "path") != record["path"]
                ):
                    return "The playlist item is not on the display."
                seconds = (
                    0
                    if not seek
                    else max(
                        0,
                        await adapter.command("get_property", "time-pos")
                        + int(seek[2]) * (1 if seek[1] == "forward" else -1),
                    )
                )
                await adapter.command("seek", seconds, "absolute+exact")
                record["seconds"] = seconds
            else:
                advance = words in skips
                if (
                    advance
                    and record
                    and await adapter.command("get_property", "path")
                    not in (None, record["path"])
                ):
                    return "The display is playing something else."
                if advance and record:
                    record["skipped"] = [*record.get("skipped", []), record["item"]]
                i, item, label = await _choose(adapter, entries, record, advance)
                if named and named[1].startswith("what"):
                    return f"Next in {name}: {label}."
                path = adapter.path(item)
                same = not advance and record.get("item") == item["Id"]
                owner = playback_owner.get()
                current = await adapter.command("get_property", "path")
                if advance and current and current == record.get("path"):
                    owner = owner or URL(current).query.get('ozma_owner')
                if owner:
                    path = str(URL(path).update_query(ozma_owner=owner))
                seconds = (
                    record["seconds"]
                    if same
                    else (
                        item.get("UserData", {}).get("PlaybackPositionTicks", 0)
                        / 10_000_000
                    )
                )
                if same and current and current == record.get('path') and current != path:
                    seconds = await adapter.command('get_property', 'time-pos')
                if same and current == path:
                    await adapter.command("set_property", "pause", False)
                    seconds = await adapter.command("get_property", "time-pos")
                else:
                    previous = records.get(state.get("active"), {})
                    if current and previous.get("path") == current:
                        previous["seconds"] = await adapter.command(
                            "get_property", "time-pos"
                        )
                        _save(config, state)
                    await adapter.start(path)
                    if seconds:
                        await adapter.command("seek", seconds, "absolute+exact")
                record.update(
                    index=i,
                    item=item["Id"],
                    path=path,
                    label=label,
                    entries=entries,
                    seconds=seconds,
                )
                if owner:
                    prior = record.get('intent') or {}
                    record['intent'] = {
                        **(prior if prior.get('occurrence') == owner else {}),
                        'occurrence': owner, 'collection': name, 'receiver': _receiver(config),
                        'item': item['Id'], 'evidence': 'playback-confirmed',
                    }
                else:
                    record.pop('intent', None)
            records[name] = record
            state["active"] = name
            _save(config, state)
            return f"Playing {record['label']} at {int(record['seconds'])} seconds."
    except SequenceError as exc:
        return str(exc)
    except (
        MediaRouterError,
        DisplayError,
        OSError,
        TimeoutError,
        ValueError,
        KeyError,
        TypeError,
    ):
        return "I could not confirm the Jellyfin library, playlist state, or display response."
