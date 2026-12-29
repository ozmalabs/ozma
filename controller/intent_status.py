"""Project stored observations and handle explicit desktop application checks."""

import json
import math
import statistics
import time

ACTIVITY_APPS = frozenset({"blender", "krita", "gimp", "inkscape", "freecad"})


async def desktop_apps(url, node_id, token, requested):
    """Allow only positive evidence for explicitly requested, fixed desktop apps."""
    import httpx

    try:
        async with httpx.AsyncClient(
            timeout=2, follow_redirects=False, trust_env=False
        ) as client, client.stream(
            "GET",
            url,
            params={"apps": ",".join(sorted(requested))},
            headers={"Authorization": f"Bearer {token}"},
        ) as response:
            if response.status_code != 200:
                return None
            raw = bytearray()
            async for chunk in response.aiter_bytes():
                if len(raw) + len(chunk) > 4096:
                    return None
                raw.extend(chunk)
    except (httpx.HTTPError, ValueError):
        return None
    return _desktop_evidence(raw, node_id, requested)


async def core_desktop_apps(request, node_id, requested):
    """The paired Rust gateway owns the per-node credential and HTTP transport."""
    path = '/activity/apps?apps=' + ','.join(sorted(requested))
    try:
        response = await request(node_id, 'GET', path, timeout=2.0)
    except Exception:  # noqa: BLE001 - optional gateway faults leave the check unknown
        return None
    if response.status_code != 200:
        return None
    return _desktop_evidence(response.content, node_id, requested)


def _desktop_evidence(raw, node_id, requested):
    if len(raw) > 4096:
        return None
    try:
        data = json.loads(raw)
    except (ValueError, RecursionError):
        return None
    if (
        not isinstance(data, dict)
        or data.get("node_id") != node_id
        or data.get("evidence") != "desktop.system_executable"
    ):
        return None
    found = data.get("found")
    if not isinstance(found, list) or not all(
        isinstance(app, str) and app in requested for app in found
    ):
        return None
    return {"evidence": "desktop.system_executable", "found": sorted(set(found))}


def connection_summary(samples, now):
    """Compare adjacent one-minute windows of successful TCP connects."""
    windows = [[], []]
    failures = [0, 0]
    newest = None
    newest_success = None
    for stamp, latency in samples:
        if (
            not math.isfinite(stamp)
            or not math.isfinite(latency)
            or latency < 0
            and latency != -1
        ):
            continue
        age = now - stamp
        if not 0 <= age < 120:
            continue
        index = int(age >= 60)
        newest = age if newest is None else min(newest, age)
        if latency == -1:
            failures[index] += 1
        else:
            windows[index].append(latency)
            newest_success = age if newest_success is None else min(newest_success, age)
    if newest is None or newest > 20:
        return None

    def window(index):
        values = windows[index]
        return {
            "successes": len(values),
            "failures": failures[index],
            "median_ms": round(statistics.median(values), 2)
            if len(values) >= 3
            else None,
        }

    return {
        "latest_age_s": int(newest),
        "latest_success_age_s": int(newest_success)
        if newest_success is not None
        else None,
        "current": window(0),
        "previous": window(1),
    }


def usage_summary(samples, now):
    result = {}
    for key, warning in (("cpu_usage", 85), ("ram_usage", 90), ("gpu_usage", 90)):
        recent = [
            (now - stamp, data[key])
            for stamp, data in samples
            if key in data and 0 <= now - stamp < 120
        ]
        if not recent or recent[-1][0] > 20:
            continue
        current = [value for age, value in recent if age < 60]
        previous = [value for age, value in recent if age >= 60]
        result[key] = {
            "latest_age_s": int(recent[-1][0]),
            "latest_pct": round(recent[-1][1], 1),
            "samples": len(current),
            "median_pct": round(statistics.median(current), 1)
            if len(current) >= 3
            else None,
            "previous_pct": round(statistics.median(previous), 1)
            if len(previous) >= 3
            else None,
            "warning_pct": warning,
            "elevated": len(current) >= 3 and statistics.median(current) >= warning,
        }
    return result


def node_status(node, monitor, metrics=None):
    age = time.monotonic() - node.last_seen
    observed = (
        int(age) if math.isfinite(age) and age >= 0 and node.last_seen > 0 else None
    )
    connection = None
    if monitor is not None:
        health = monitor.get_health(node.id)
        if (
            health
            and health.get("node_id") == node.id
            and health.get("host") == node.host
        ):
            connection = connection_summary(monitor.get_history(node.id), time.time())
    samples = metrics.node_usage(node) if metrics else []
    now = time.monotonic()
    usage = usage_summary(samples, now)
    remaining = [
        (now - stamp, data["ram_remaining_bytes"])
        for stamp, data in samples
        if "ram_remaining_bytes" in data and 0 <= now - stamp < 60
    ]
    memory = None
    if len(remaining) >= 3 and remaining[-1][0] < 20:
        memory = {
            "latest_age_s": int(remaining[-1][0]),
            "samples": len(remaining),
            "median_bytes": int(statistics.median(v for _, v in remaining)),
        }
    return {
        "node_id": node.id,
        "last_seen_age_s": observed,
        "tcp_connect": connection,
        "node_usage": usage,
        "remaining_memory": memory,
    }
