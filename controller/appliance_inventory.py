# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""In-memory appliance evidence for deterministic, hardware-free replay.

Use one inventory per policy scope. A trusted adapter supplies a stable local
key, increasing connection generation and timestamps in one monotonic clock.
Discovery never grants access. Eligibility is a snapshot, not a route lease;
recheck at use time and apply the normal aperture and routing checks.
"""

from dataclasses import dataclass, field
from math import isfinite

from routing.model import Device, DeviceType


MODES = ('foreground', 'background', 'standby')
FINDINGS = {'available', 'unknown', 'unavailable', 'unsupported'}
OPERATIONS = {'display', 'speaker', 'input', 'capture', 'playback', 'inference'}
LEVELS = {'draft', 'fixture', 'isolated live', 'named target', 'release-qualified'}


def _time(value):
    if type(value) not in (float, int) or not isfinite(value) or value < 0:
        raise ValueError('expected finite non-negative seconds')
    return value


@dataclass
class _Operation:
    operation: str
    provider: str
    observation: dict | None = None
    permission: str = 'unknown'
    expires_at: float | None = None

    def project(self, now, mode, connected):
        obs = self.observation or {}
        availability = dict(obs.get('availability', dict.fromkeys(MODES, 'unknown')))
        age = now - obs['observed_at'] if obs else None
        permission = self.permission
        if self.expires_at is not None and now >= self.expires_at:
            permission = 'expired'
        status = availability[mode]
        if not connected:
            status = 'unavailable'
        elif permission == 'denied':
            status = 'denied'
        elif obs and not 0 <= age < obs['max_age_seconds']:
            status = 'stale'
        elif status == 'available' and (permission != 'granted' or obs['level'] == 'draft'):
            status = 'unknown'
        return {
            **obs, 'operation': self.operation, 'provider': self.provider,
            'availability': availability, 'age_seconds': age, 'mode': mode,
            'permission': permission, 'expires_at': self.expires_at,
            'status': status, 'eligible': status == 'available',
        }


@dataclass
class _Appliance:
    generation: int
    model: str
    firmware: str
    adapter_revision: str
    kind: DeviceType
    providers: dict[str, _Operation] = field(default_factory=dict)
    connected: bool = True


class ApplianceInventory:
    def __init__(self):
        self._devices = {}
        self._latest = {}  # retain generation after removal to reject late discovery

    def replay_fixture(self, key, generation, profile, *, now, grant_seconds=60):
        """Synthetic policy and evidence only. Modes follow MODES in order."""
        _time(now)
        _time(grant_seconds)
        if not self.discover(key, generation, profile):
            return False
        for entry in profile['providers']:
            provider = entry['provider']
            self.observe(key, generation, provider, observed_at=now,
                         max_age_seconds=entry['ttl'], source=entry['source'],
                         level='fixture', availability=dict(zip(MODES, entry['modes'], strict=True)))
            self.set_permission(key, generation, provider, entry['permission'],
                                expires_at=now + grant_seconds)
        return True

    def discover(self, key, generation, profile):
        """Start a new connection or firmware/adapter revision, initially ungranted."""
        if type(generation) is not int or generation < 0:
            raise ValueError('invalid generation')
        if generation <= self._latest.get(key, -1):
            current = self._devices.get(key)
            if current and generation == current.generation and any(
                profile.get(name) != getattr(current, name)
                for name in ('model', 'firmware', 'adapter_revision', 'kind')
            ):
                # Conflicting identity within a connection requires fresh admission.
                self.withdraw(key, generation)
            return False
        device = _Appliance(generation, profile['model'], profile['firmware'],
                            profile['adapter_revision'], DeviceType(profile['kind']))
        for entry in profile['providers']:
            provider, operation = entry['provider'], entry['operation']
            if provider in device.providers or operation not in OPERATIONS:
                raise ValueError('duplicate provider or invalid operation')
            device.providers[provider] = _Operation(operation, provider)
        self._latest[key] = generation
        self._devices[key] = device
        return True

    def withdraw(self, key, generation, *, remove=False):
        device = self._devices.get(key)
        if device is None or device.generation != generation:
            return False
        device.connected = False
        if remove:
            del self._devices[key]
        return True

    def _provider(self, key, generation, provider):
        device = self._devices.get(key)
        if device and device.connected and generation == device.generation:
            return device.providers.get(provider)

    def observe(self, key, generation, provider, *, observed_at, max_age_seconds,
                source, level, availability):
        op = self._provider(key, generation, provider)
        if op is None:
            return False
        _time(observed_at)
        if op.observation and observed_at <= op.observation['observed_at']:
            return False
        if (not _time(max_age_seconds) or level not in LEVELS or not source
                or set(availability) != set(MODES) or not set(availability.values()) <= FINDINGS):
            raise ValueError('invalid appliance observation')
        op.observation = dict(observed_at=observed_at, max_age_seconds=max_age_seconds,
                              source=source, level=level, availability=dict(availability))
        return True

    def set_permission(self, key, generation, provider, permission, *, expires_at=None):
        """Apply an ordered policy decision; a positive grant requires a deadline."""
        op = self._provider(key, generation, provider)
        if op is None:
            return False
        if permission not in ('granted', 'unknown', 'denied'):
            raise ValueError('invalid permission')
        op.expires_at = _time(expires_at) if permission == 'granted' else None
        op.permission = permission
        return True

    def project(self, *, now, mode):
        """Return fresh local graph devices. Never export these private identifiers."""
        _time(now)
        if mode not in MODES:
            raise ValueError('invalid mode')
        result = []
        for key, device in self._devices.items():
            resource = {'scope': 'appliance', 'resource_id': key}
            rows = [dict(op.project(now, mode, device.connected), model=device.model,
                         firmware=device.firmware, adapter_revision=device.adapter_revision)
                    for op in device.providers.values()]
            result.append(Device(key, device.model, device.kind, properties={
                'resource': resource, 'generation': device.generation,
                'connected': device.connected, 'appliance_operations': rows,
            }))
        return result

    def trace(self, *, now, mode):
        """Public replay output: only controlled vocabulary and relative ages."""
        fields = ('operation', 'mode', 'age_seconds', 'level', 'permission', 'status', 'eligible')
        return [[{name: row.get(name) for name in fields}
                 for row in device.properties['appliance_operations']]
                for device in self.project(now=now, mode=mode)]
