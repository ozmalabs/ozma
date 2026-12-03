# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Device evidence for the read-only graph, from USB/evdev and node sensors."""

import json
import math
import re
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import quote

from .core_plan_refs import directional_port_ref
from .graph import RoutingGraph
from .model import Device, DeviceType, HardwareIdentity, Link, Location, MediaType, Port, PortDirection, PortRef

_USB_PATH = re.compile(r"[0-9]+-[0-9]+(?:\.[0-9]+)*")
_SAMPLE_MAX_AGE = 10  # seconds; C5a qualifies the normal two-second SHT31 sampler


def _evidence(source, scope, now, max_age=2):
    return {
        "source": source, "scope": scope, "status": "complete",
        "observed_at": now.isoformat(), "max_age_seconds": max_age, "revision": None,
    }


def _residual(requirement, reason, recourse):
    return {"requirement": requirement, "reason": reason, "recourse": recourse}


def _device(resource_id, name, kind, scope, **kwargs):
    return Device(resource_id, name, kind, properties={
        "resource": {"scope": scope, "resource_id": resource_id},
        "capabilities": [], "residuals": [],
    }, **kwargs)


def _port(device, port_id, connector_id, direction, media_type):
    port = Port(port_id, device.id, direction, media_type)
    port.properties["directional_port"] = directional_port_ref(
        port, scope=device.properties["resource"]["scope"], connector_id=connector_id,
    )
    device.ports.append(port)
    return port


def _publish(device, capability, provider, binding, evidence):
    device.properties["capabilities"].append({
        "observation": {
            "target": device.properties["resource"], "capability": capability,
            "finding": {"status": "executable", "provider_id": provider},
            "evidence": evidence,
        },
        "binding": binding,
    })


def _usb_attribute(path, attr):
    try:
        return (path / attr).read_text().strip() or None
    except OSError:
        return None


def _usb_id(value):
    value = value.lower().removeprefix("0x") if isinstance(value, str) else ""
    return value if re.fullmatch(r"[0-9a-f]{4}", value) else None


def load_device_catalog(path: str | None) -> list[dict]:
    """Read the optional operator-supplied array of draft Device Specification entries."""
    if not path:
        return []
    entries = json.loads(Path(path).read_text())
    if not isinstance(entries, list) or any(
        not isinstance(entry, dict)
        or any(not isinstance(entry.get(key), str) or not entry[key].strip()
               for key in ("id", "name", "type"))
        or not isinstance(entry.get("usb", []), list)
        or any(not isinstance(pair, dict) for pair in entry.get("usb", []))
        for entry in entries
    ):
        raise ValueError("expected an array of Device Specification entries")
    if len({entry["id"] for entry in entries}) != len(entries):
        raise ValueError("duplicate catalog model IDs")
    return entries


def project_local_usb(graph: RoutingGraph, catalog: list[dict], *,
                      usb_root=Path("/sys/bus/usb/devices"),
                      input_root=Path("/sys/class/input"),
                      evdev_root=Path("/dev/input")) -> list[dict]:
    """Attach only observed USB edges and usable kernel input bindings."""
    import evdev
    from hid import input_device_kinds

    scope = "controller"
    now = datetime.now(timezone.utc)
    devices = {}
    try:
        paths = sorted(usb_root.iterdir())
    except OSError:
        return [_residual("usb_inventory", "USB inventory is unavailable.",
                          "Run the controller on Linux with readable USB sysfs.")]
    for path in paths:
        if not _USB_PATH.fullmatch(path.name):
            continue
        vid = _usb_id(_usb_attribute(path, "idVendor"))
        pid = _usb_id(_usb_attribute(path, "idProduct"))
        if not vid or not pid:
            continue
        kind = DeviceType.usb_hub if _usb_attribute(path, "bDeviceClass") == "09" else DeviceType.peripheral
        device = _device(f"usb:{path.name}", _usb_attribute(path, "product") or path.name, kind, scope,
                         location=Location(machine_id=scope, bus="usb", bus_path=path.name),
                         identity=HardwareIdentity(usb_vid_pid=f"{vid}:{pid}",
                                                   usb_serial=_usb_attribute(path, "serial")))
        matches = [entry for entry in catalog if any(
            (_usb_id(pair.get("vid")), _usb_id(pair.get("pid"))) == (vid, pid)
            for pair in entry.get("usb", [])
        )]
        device.properties.update({
            "model_observation": {
                "resource": device.properties["resource"],
                "candidates": sorted(entry["id"] for entry in matches),
                "evidence": _evidence("linux.usb.vid_pid", scope, now),
            },
            "catalog_models": matches,
            "model_resolution": "usb_vid_pid",
            "internal_topology": "unknown",
        })
        if len(matches) != 1:
            device.properties["residuals"].append(_residual(
                "model_identity", "Model match is missing or ambiguous.",
                "Obtain evidence that distinguishes the applicable models.",
            ))
        if any(entry.get("rgb") or entry.get("control") or entry.get("dock")
               or (isinstance(entry.get("keyboard"), dict) and entry["keyboard"].get("via_compatible"))
               for entry in matches):
            device.properties["residuals"].append(_residual(
                "catalog_functionality", "Catalog functionality has no verified provider binding.",
                "Verify the operation through a provider bound to this instance.",
            ))
        graph.add_device(device)
        devices[path.name] = device

    for path, device in devices.items():
        parent, separator, number = path.rpartition(".")
        if not separator or parent not in devices:
            continue
        hub = devices[parent]
        connector = f"usb-port:{number}"
        source = _port(hub, connector, connector, PortDirection.source, MediaType.data)
        sink = _port(device, "usb-upstream", "usb-upstream", PortDirection.sink, MediaType.data)
        graph.add_link(Link(
            id=f"usb-connection:{path}", source=PortRef(hub.id, source.id),
            sink=PortRef(device.id, sink.id), transport="usb",
            bidirectional=True, properties={"evidence": _evidence("linux.usb.topology", scope, now)},
        ))

    denied = set()
    unsupported = set()
    for entry in sorted(input_root.glob("event*")):
        path = evdev_root / entry.name
        try:
            ancestry = (entry / "device").resolve(strict=True).parts
        except (OSError, RuntimeError):
            continue  # hot-unplugged or no sysfs identity
        usb_path = next((part for part in reversed(ancestry) if _USB_PATH.fullmatch(part)), None)
        device = devices.get(usb_path)
        if device is None:
            continue
        try:
            provider = evdev.InputDevice(str(path))
            try:
                kinds = list(input_device_kinds(provider.capabilities()))
            finally:
                provider.close()
        except PermissionError:
            denied.add(device.id)
            continue
        except OSError:
            continue
        if not kinds:
            unsupported.add(device.id)
        interface = next((part for part in reversed(ancestry) if part.startswith(f"{usb_path}:")), None)
        for kind in kinds:
            output = _port(device, f"{kind}:{entry.name}", "usb-upstream", PortDirection.source, MediaType.hid)
            _publish(device, f"input.{kind}.read", "linux.evdev", {
                "path": str(path), "usb_interface": interface, "port_id": output.id,
            }, _evidence("linux.evdev.capabilities", scope, datetime.now(timezone.utc)))

    for device in devices.values():
        if device.id in denied:
            device.properties["residuals"].append(_residual(
                "input.read", "Permission denied for an evdev binding.", "Grant access to the evdev node.",
            ))
        elif not device.properties["capabilities"]:
            reason = ("The evdev binding does not expose keyboard or mouse input."
                      if device.id in unsupported else "No supported provider was verified for this device.")
            device.properties["residuals"].append(_residual(
                "provider", reason, "Check the device's local provider and binding.",
            ))
    return []


def project_node_sensor(graph: RoutingGraph, scope: str, status: int, payload: object) -> list[dict]:
    """Project an actual sample from the existing node /sensors provider."""
    requirement = "sensor.read"
    if status in (401, 403):
        return [_residual(requirement, "Node denied provider access.", "Check node API credentials and access.")]
    if status == 501 or (isinstance(payload, dict) and payload.get("supported") is False):
        return [_residual(requirement, "Node sensor provider is unsupported.", "Select a supported node provider.")]
    if status != 200:
        return [_residual(requirement, "Node sensor provider is unavailable.", "Check provider configuration and reachability.")]
    sensors = payload.get("sensors") if isinstance(payload, dict) else None
    if not isinstance(sensors, list) or len(sensors) != 1 or not isinstance(sensors[0], dict):
        return [_residual(requirement, "No unambiguous sensor provider was reported.", "Check the node sensor status.")]
    sensor = sensors[0]
    provider = sensor.get("provider")
    if not isinstance(provider, dict) or provider.get("id") != "device_ir":
        return [_residual(requirement, "Sensor lacks supported provider evidence.", "Check the node's Device IR binding.")]
    bindings = provider.get("bindings")
    artifact_id = provider.get("artifact_id")
    digest = provider.get("spec_digest")
    if (not isinstance(artifact_id, str) or not artifact_id or artifact_id != sensor.get("type")
            or not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest)
            or not isinstance(provider.get("provenance"), dict)
            or not isinstance(bindings, list) or not bindings
            or any(not isinstance(binding, dict) or binding.get("kind") != "i2c"
                   or type(binding.get("bus")) is not int or not 0 <= binding["bus"] <= 65535
                   or type(binding.get("ten_bit")) is not bool
                   or type(binding.get("address")) is not int
                   or not 0 <= binding["address"] <= (1023 if binding["ten_bit"] else 127)
                   or not isinstance(binding.get("id"), str) or not binding["id"].strip()
                   for binding in bindings)):
        return [_residual(requirement, "Provider binding or artifact evidence is incomplete.", "Check the node's Device IR binding.")]

    # Scope and the resolved physical addresses distinguish identical artifacts.
    targets = sorted({(b["bus"], b["address"], b["ten_bit"]) for b in bindings})
    target_id = ",".join(f"{bus}:{address:x}:{int(ten_bit)}" for bus, address, ten_bit in targets)
    resource_id = f"sensor:{quote(scope, safe='')}:{target_id}"
    device = _device(resource_id, artifact_id, DeviceType.sensor, scope,
                     location=Location(machine_id=scope, bus="i2c", bus_path=target_id))
    now = datetime.now(timezone.utc)
    model_evidence = _evidence("node./sensors.provider", scope, now)
    model_evidence["status"] = "partial"  # configured artifact, no hardware model attestation
    device.properties.update({
        "provider": provider,
        "model_observation": {
            "resource": device.properties["resource"], "candidates": [artifact_id],
            "evidence": model_evidence,
        },
        "model_resolution": "configured_artifact",
        "internal_topology": "unknown",
    })
    graph.add_device(device)
    try:
        timestamp = sensor.get("timestamp")
        if type(timestamp) not in (int, float):
            raise ValueError("missing sample timestamp")
        observed_at = datetime.fromtimestamp(timestamp, timezone.utc)
    except (ValueError, OverflowError, OSError):
        observed_at = None
    values = sensor.get("values")
    if (sensor.get("sample_current") is not True or observed_at is None
            or not 0 <= (now - observed_at).total_seconds() <= _SAMPLE_MAX_AGE
            or not isinstance(values, dict) or not values
            or any(not name or type(value) not in (bool, int, float)
                   or (isinstance(value, float) and not math.isfinite(value))
                   for name, value in values.items())):
        device.properties["residuals"].append(_residual(
            requirement, "No fresh successful sample from the bound runtime.",
            "Check sensor access, clock alignment, and sampling status on the node.",
        ))
        return []

    evidence = _evidence("node./sensors", scope, observed_at, _SAMPLE_MAX_AGE)
    for name in sorted(values):
        port = _port(device, f"sample:{name}", "i2c", PortDirection.source, MediaType.data)
        _publish(device, f"sensor.read.{name}", "device_ir", {
            "output": name, "port_id": port.id, "buses": bindings,
        }, evidence)
    return []
