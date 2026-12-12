"""Foreground effect graph with provider-independent workflow nodes."""

from __future__ import annotations

import asyncio
from collections.abc import Awaitable, Callable, Mapping
from dataclasses import asdict, dataclass
from graphlib import TopologicalSorter
import json
from pathlib import Path
import sqlite3
from typing import Literal, Protocol
from uuid import uuid4


class Interaction(Protocol):
    async def notify(self, text: str) -> None: ...

    async def confirm(self, prompt: str) -> bool: ...


@dataclass(frozen=True)
class Update:
    occurrence: str
    sequence: int
    node: str
    kind: Literal["progress", "final"]
    message: str


class UpdateJournal:
    """Local receipts for workflow updates; never replays provider effects."""

    def __init__(self, path: Path) -> None:
        self.path = path

    async def record(self, update: Update) -> None:
        def write() -> None:
            self.path.touch(mode=0o600, exist_ok=True)
            if self.path.stat().st_mode & 0o077:
                raise ValueError("Workflow journal must be private to the local operator.")
            with sqlite3.connect(self.path) as db:
                db.execute("CREATE TABLE IF NOT EXISTS updates (occurrence TEXT, sequence INTEGER, data TEXT, PRIMARY KEY (occurrence, sequence))")
                db.execute("INSERT INTO updates VALUES (?, ?, ?)", (update.occurrence, update.sequence, json.dumps(asdict(update))))

        await asyncio.to_thread(write)


@dataclass(frozen=True)
class Node:
    kind: Literal["invoke", "wait", "notify", "confirm", "finish"]
    value: str
    then: str = ""
    otherwise: str = ""


@dataclass(frozen=True)
class Watch:
    check: Callable[[], Awaitable[bool]]
    interval: float
    timeout: float

    progress: Callable[[], Awaitable[tuple[str, str] | None]] | None = None

    async def wait(self, update: Callable[[str], Awaitable[None]] | None = None) -> bool:
        last = None
        try:
            async with asyncio.timeout(self.timeout):
                while not await self.check():
                    if self.progress and update and (observation := await self.progress()) and observation[0] != last:
                        last = observation[0]
                        await update(observation[1])
                    await asyncio.sleep(self.interval)
                return True
        except TimeoutError:
            return False


async def run_effect_graph(
    graph: Mapping[str, Node],
    entry: str,
    *,
    interaction: Interaction,
    actions: Mapping[str, Callable[[], Awaitable[str]]],
    watches: Mapping[str, Watch],
    on_update: Callable[[Update], Awaitable[None]] | None = None,
) -> str:
    """Run a one-shot graph against scoped operation and presentation bindings."""
    if entry not in graph:
        raise ValueError(f"Missing entry: {entry}")
    ordering = TopologicalSorter()
    for name, node in graph.items():
        ordering.add(name)
        if node.kind != "finish" and node.then not in graph:
            raise ValueError(f"Missing continuation: {node.then}")
        if node.kind in ("confirm", "wait") and node.otherwise not in graph:
            raise ValueError(f"Missing alternate continuation: {node.otherwise}")
        if node.kind == "invoke" and node.value not in actions:
            raise ValueError(f"Unbound action: {node.value}")
        if node.kind == "wait" and node.value not in watches:
            raise ValueError(f"Unbound condition: {node.value}")
        if node.kind != "finish":
            ordering.add(node.then, name)
        if node.kind in ("confirm", "wait"):
            ordering.add(node.otherwise, name)
    ordering.prepare()

    result = ""
    occurrence = uuid4().hex
    sequence = 0

    async def notify(message: str) -> None:
        nonlocal sequence
        sequence += 1
        if on_update:
            await on_update(Update(occurrence, sequence, entry, "progress", message))
        await interaction.notify(message)

    while True:
        node = graph[entry]
        next_node = node.then
        match node.kind:
            case "invoke":
                result = await actions[node.value]()
            case "wait":
                if not await watches[node.value].wait(notify):
                    next_node = node.otherwise
            case "notify":
                await notify(node.value or result)
            case "confirm":
                if not await interaction.confirm(node.value):
                    next_node = node.otherwise
            case "finish":
                message = node.value or result
                if on_update:
                    await on_update(Update(occurrence, sequence + 1, entry, "final", message))
                return message
        entry = next_node
