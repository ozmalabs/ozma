"""ESPHome Native API bridge primitives for bounded observation and actions.

The transport is deliberately injected so the controller can keep enrollment,
credential handling and bounded state independent of a particular Native API
client version. A production transport must implement :class:`NativeApiClient`
using aioesphomeapi and must never expose its credential in status/log output.
"""
from __future__ import annotations

import asyncio
import hashlib
import json
import logging
import math
import os
import stat
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from enum import StrEnum
from typing import Any, Callable, Protocol

try:
    import fcntl
except ImportError:  # pragma: no cover - actions fail closed on non-POSIX hosts
    fcntl = None

logger = logging.getLogger(__name__)
_ACTION_LOCK_SLOTS = 64
_MAX_ENROLLMENT_BYTES = 128 * 1024


class DeviceStatus(StrEnum):
    DISCONNECTED = "disconnected"
    CONNECTED = "connected"
    STALE = "stale"
    UNAVAILABLE = "unavailable"
    AUTHENTICATION_FAILED = "authentication_failed"


@dataclass(frozen=True)
class Entity:
    key: str
    family: str
    name: str
    state: Any = None
    available: bool = True
    min_value: float | None = None
    max_value: float | None = None
    step: float | None = None


class NativeApiClient(Protocol):
    async def connect(self) -> None: ...
    async def discover(self) -> list[Entity]: ...
    async def subscribe(self, callback: Callable[[str, Any], None]) -> None: ...
    async def command(self, entity: Entity, value: Any = None) -> None: ...
    async def close(self) -> None: ...


class AioEsphomeNativeApiClient:
    """Read-only adapter for the maintained ``aioesphomeapi`` client.

    Import is lazy so installations that do not enable the bridge can still
    import the controller. Network operations are bounded by ``timeout``.
    """

    def __init__(self, address: str, credential: str, *, port: int = 6053,
                 timeout: float = 10.0, client_factory: Callable[..., Any] | None = None):
        if not 1 <= port <= 65535 or not 0 < timeout <= 60:
            raise ValueError("port or timeout outside supported bounds")
        self.address, self.credential = address, credential
        self.port, self.timeout = port, timeout
        self._client_factory = client_factory
        self._client: Any = None
        self._entities: dict[str, Entity] = {}

    async def connect(self) -> None:
        if self._client_factory is None:
            try:
                from aioesphomeapi import APIClient
            except ImportError as exc:
                raise RuntimeError("install the controller esphome extra to use this bridge") from exc
            self._client_factory = APIClient
        # aioesphomeapi 30.x captures the running loop during construction and
        # accepts (address, port, password); keep construction inside this
        # coroutine and do not pass an explicit event loop.
        asyncio.get_running_loop()
        self._client = self._client_factory(self.address, self.port, self.credential)
        try:
            await asyncio.wait_for(self._client.connect(login=True), self.timeout)
        except Exception as exc:
            await self.close()
            # Do not propagate client exceptions whose repr can include
            # connection configuration or credentials.
            if "auth" in type(exc).__name__.lower() or "invalidpassword" in type(exc).__name__.lower():
                raise PermissionError("ESPHome Native API authentication failed") from None
            raise ConnectionError("ESPHome Native API connection failed") from None

    async def discover(self) -> list[Entity]:
        if self._client is None:
            raise ConnectionError("ESPHome Native API is not connected")
        try:
            # aioesphomeapi exposes native API entities via
            # list_entities_services(); the first tuple element is the entity
            # metadata (the second contains user services we do not execute).
            raw_entities, _services = await asyncio.wait_for(
                self._client.list_entities_services(), self.timeout
            )
        except Exception:
            raise ConnectionError("ESPHome entity discovery failed") from None
        found: dict[str, Entity] = {}
        for item in raw_entities:
            family = _entity_family(item)
            if family is None:
                continue
            key = f"{family}:{getattr(item, 'key', '')}"
            minimum = _finite_number(getattr(item, "min_value", None))
            maximum = _finite_number(getattr(item, "max_value", None))
            if minimum is not None and maximum is not None and minimum > maximum:
                minimum = maximum = None
            step = _finite_number(getattr(item, "step", None))
            if step is not None and step <= 0:
                step = None
            found[key] = Entity(
                key, family, str(getattr(item, "name", "")),
                min_value=minimum, max_value=maximum, step=step,
            )
        self._entities = found
        return list(found.values())

    async def subscribe(self, callback: Callable[[str, Any], None]) -> None:
        if self._client is None:
            raise ConnectionError("ESPHome Native API is not connected")

        def on_state(state: Any) -> None:
            family = _entity_state_family(state)
            key = f"{family}:{getattr(state, 'key', '')}" if family else ""
            if key in self._entities:
                callback(key, _state_value(state))

        try:
            # aioesphomeapi registers state callbacks synchronously; the
            # subsequent stream is owned by its connection keepalive.
            self._client.subscribe_states(on_state)
        except Exception:
            raise ConnectionError("ESPHome state subscription failed") from None

    async def command(self, entity: Entity, value: Any = None) -> None:
        if self._client is None:
            raise ConnectionError("ESPHome Native API is not connected")
        try:
            native_key = _native_entity_key(entity)
            if entity.family == "switch":
                self._client.switch_command(native_key, value)
            elif entity.family == "number":
                self._client.number_command(native_key, value)
            elif entity.family == "button":
                self._client.button_command(native_key)
            else:
                raise ValueError("ESPHome entity family does not support actions")
        except ValueError:
            raise
        except Exception:
            # These Native API commands have no command acknowledgement. A
            # write failure therefore leaves delivery uncertain.
            raise ConnectionError("ESPHome command delivery is uncertain") from None

    async def close(self) -> None:
        client, self._client = self._client, None
        if client is not None:
            try:
                result = client.disconnect()
                if asyncio.iscoroutine(result):
                    await asyncio.wait_for(result, self.timeout)
            except Exception:
                logger.debug("ESPHome Native API disconnect failed")


def _entity_family(item: Any) -> str | None:
    name = type(item).__name__.lower()
    for family in ("binary_sensor", "sensor", "switch", "number", "button"):
        if family in name:
            return family
    return None


def _entity_state_family(state: Any) -> str | None:
    name = type(state).__name__.lower()
    for family in ("binary_sensor", "sensor", "switch", "number"):
        if family in name:
            return family
    return None


def _state_value(state: Any) -> Any:
    for attr in ("state", "state_value", "value"):
        if hasattr(state, attr):
            return getattr(state, attr)
    return None


def _finite_number(value: Any) -> float | None:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    result = float(value)
    return result if math.isfinite(result) else None


def _native_entity_key(entity: Entity) -> int:
    try:
        family, raw_key = entity.key.split(":", 1)
        key = int(raw_key)
    except (ValueError, AttributeError):
        raise ValueError("invalid ESPHome entity key") from None
    if family != entity.family or not 0 <= key <= 0xFFFFFFFF:
        raise ValueError("invalid ESPHome entity key")
    return key


@dataclass
class Enrollment:
    device_id: str
    address: str
    credential: str = field(repr=False)
    port: int = 6053
    status: DeviceStatus = DeviceStatus.DISCONNECTED
    entities: dict[str, Entity] = field(default_factory=dict)

    def public_status(self) -> dict[str, Any]:
        return {"device_id": self.device_id, "address": self.address,
                "port": self.port,
                "status": self.status.value,
                "entities": list(self.entities.values())}


class ReadOnlyBridge:
    """Bounded entity cache, durable enrollment, reconnect, and actions."""
    def __init__(self, client_factory: Callable[[str, str, int], NativeApiClient],
                 *, max_devices: int = 64, max_entities_per_device: int = 1024,
                 action_ledger_path: str | Path | None = None,
                 enrollment_store_path: str | Path | None = None):
        self._factory = client_factory
        self._max_devices = max_devices
        self._max_entities = max_entities_per_device
        self._enrollments: dict[str, Enrollment] = {}
        self._clients: dict[str, NativeApiClient] = {}
        self._action_records: dict[tuple[str, str, str, str], tuple[str, dict[str, Any]]] = {}
        self._state_revisions: dict[tuple[str, str], int] = {}
        self._state_waiters: dict[tuple[str, str], list[asyncio.Future[Any]]] = {}
        self._enrollment_store_path = Path(enrollment_store_path) if enrollment_store_path else None
        self._enrollment_store_lock = threading.RLock()
        self._action_ledger_path = Path(action_ledger_path) if action_ledger_path else None
        self._load_enrollment_store()
        self._load_action_ledger()

    def enroll(self, device_id: str, address: str, credential: str, port: int = 6053) -> None:
        if not device_id or not address or not credential:
            raise ValueError("device ID, address, and per-device credential are required")
        if (len(device_id) > 128 or len(address) > 253 or len(credential) > 256
                or not 1 <= port <= 65535):
            raise ValueError("ESPHome enrollment fields exceed supported bounds")
        with self._enrollment_store_lock:
            if self._enrollment_store_path is None:
                if device_id not in self._enrollments and len(self._enrollments) >= self._max_devices:
                    raise ValueError("enrollment limit reached")
                self._enrollments[device_id] = Enrollment(device_id, address, credential, port)
                return
            lock_fd = self._acquire_enrollment_store_lock_sync()
            try:
                records = self._read_enrollment_store()
                if device_id not in records and len(records) >= self._max_devices:
                    raise ValueError("enrollment limit reached")
                records[device_id] = Enrollment(device_id, address, credential, port)
                self._persist_enrollment_store(records)
                # Keep live entity/status caches for unchanged enrollments in
                # this process; storage refreshes can include other devices.
                current = self._enrollments
                self._enrollments = {
                    key: current[key]
                    if key in current
                    and (current[key].address, current[key].credential, current[key].port)
                    == (saved.address, saved.credential, saved.port)
                    else saved
                    for key, saved in records.items()
                }
            finally:
                self._release_action_lock_sync(lock_fd)

    async def connect(self, device_id: str) -> dict[str, Any]:
        enrollment = self._enrollments[device_id]
        old = self._clients.pop(device_id, None)
        if old is not None:
            await old.close()
        client = self._factory(enrollment.address, enrollment.credential, enrollment.port)
        self._clients[device_id] = client
        try:
            await client.connect()
            entities = await client.discover()
            if len(entities) > self._max_entities:
                raise ValueError("entity limit exceeded")
            # Preserve stable entity IDs and discard duplicates from a malformed
            # peer response before publishing a refreshed discovery snapshot.
            enrollment.entities = {entity.key: entity for entity in entities}
            enrollment.status = DeviceStatus.CONNECTED
            await client.subscribe(lambda key, value: self.update(device_id, key, value))
        except PermissionError:
            enrollment.status = DeviceStatus.AUTHENTICATION_FAILED
            raise
        except Exception:
            enrollment.status = DeviceStatus.UNAVAILABLE
            raise
        return enrollment.public_status()

    def update(self, device_id: str, key: str, value: Any) -> None:
        enrollment = self._enrollments[device_id]
        entity = enrollment.entities.get(key)
        if entity is not None:
            enrollment.entities[key] = Entity(
                entity.key, entity.family, entity.name, value, True,
                entity.min_value, entity.max_value, entity.step,
            )
            state_key = (device_id, key)
            self._state_revisions[state_key] = self._state_revisions.get(state_key, 0) + 1
            for waiter in self._state_waiters.pop(state_key, []):
                if not waiter.done():
                    waiter.set_result(value)

    async def action(self, device_id: str, entity_key: str, value: Any, *,
                     caller_id: str, request_id: str, state_timeout: float = 1.0) -> dict[str, Any]:
        """Send one explicitly authorized action and report observed state separately.

        The caller must enforce an entity-specific grant before calling this
        method. Repeated IDs replay the same result; uncertain delivery is never
        retried automatically.
        """
        if not request_id or len(request_id) > 128 or not request_id.isascii() or not request_id.isprintable():
            raise ValueError("valid Idempotency-Key required")
        # Reject invalid calls before touching the filesystem. The enrollment
        # may change while waiting for its lock, so the action path checks it
        # again after acquiring the lock.
        enrollment = self._enrollments.get(device_id)
        if enrollment is None:
            raise KeyError(device_id)
        entity = enrollment.entities.get(entity_key)
        if entity is None:
            raise KeyError(entity_key)
        _validate_action(entity, value)
        record_key = (caller_id, device_id, entity_key, request_id)
        key_lock = await self._acquire_action_lock(record_key)
        try:
            return await self._action_with_key_lock(
                device_id, entity_key, value, caller_id=caller_id,
                request_id=request_id, state_timeout=state_timeout,
                record_key=record_key,
            )
        finally:
            await self._release_action_lock(key_lock)

    async def _action_with_key_lock(
        self, device_id: str, entity_key: str, value: Any, *, caller_id: str,
        request_id: str, state_timeout: float,
        record_key: tuple[str, str, str, str],
    ) -> dict[str, Any]:
        enrollment = self._enrollments.get(device_id)
        if enrollment is None:
            raise KeyError(device_id)
        entity = enrollment.entities.get(entity_key)
        if entity is None:
            raise KeyError(entity_key)
        normalized = _validate_action(entity, value)
        params = repr((entity.family, normalized))
        client = self._clients.get(device_id)
        state_key = (device_id, entity_key)
        revision = self._state_revisions.get(state_key, 0)
        # Record before dispatch. If the process or connection fails after this
        # point, this key is not sent a second time by this bridge instance.
        result: dict[str, Any] = {
            "device_id": device_id, "entity_key": entity_key,
            "command_status": "unknown", "state_confirmed": False,
            "observed_state": entity.state,
        }
        global_lock = await self._acquire_ledger_lock()
        try:
            self._refresh_action_ledger()
            prior = self._action_records.get(record_key)
            if prior is not None:
                if prior[0] != params:
                    raise ActionConflict("Idempotency-Key reused with different parameters")
                return dict(prior[1])
            if client is None or enrollment.status != DeviceStatus.CONNECTED:
                raise ConnectionError("ESPHome device is not connected")
            self._action_records[record_key] = (params, result)
            self._persist_action_ledger()
        except OSError:
            raise ConnectionError("ESPHome action ledger is unavailable") from None
        finally:
            await self._release_action_lock(global_lock)
        try:
            await client.command(entity, normalized)
        except Exception:
            enrollment.status = DeviceStatus.STALE
            result["command_status"] = "unknown"
            logger.info(
                "ESPHome action outcome caller=%s device=%s entity=%s request_id=%s result=unknown",
                caller_id, device_id, entity_key, request_id,
            )
            try:
                await self._persist_action_outcome(record_key, params, result)
            except OSError:
                pass
            return dict(result)
        result["command_status"] = "sent"
        if entity.family in ("switch", "number"):
            try:
                observed = await self._wait_for_state(state_key, revision, state_timeout)
            except asyncio.TimeoutError:
                observed = None
            if observed is not None:
                result["observed_state"] = observed
                result["state_confirmed"] = observed == normalized
        logger.info(
            "ESPHome action outcome caller=%s device=%s entity=%s request_id=%s result=%s confirmed=%s",
            caller_id, device_id, entity_key, request_id,
            result["command_status"], result["state_confirmed"],
        )
        try:
            await self._persist_action_outcome(record_key, params, result)
        except OSError:
            # The durable pre-dispatch record remains unknown, so a restart
            # cannot turn a failed acknowledgement into an automatic retry.
            result["command_status"] = "unknown"
        return dict(result)

    async def _persist_action_outcome(
        self, key: tuple[str, str, str, str], params: str,
        result: dict[str, Any],
    ) -> None:
        global_lock = await self._acquire_ledger_lock()
        try:
            self._refresh_action_ledger()
            self._action_records[key] = (params, dict(result))
            self._persist_action_ledger()
        finally:
            await self._release_action_lock(global_lock)

    def _enrollment_lock_path(self) -> Path | None:
        path = self._enrollment_store_path
        return path.with_name(f"{path.name}.lock") if path is not None else None

    def _prepare_enrollment_directory(self) -> None:
        path = self._enrollment_store_path
        if path is None:
            return
        parent = path.parent
        parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        try:
            metadata = parent.lstat()
        except OSError:
            raise OSError("ESPHome enrollment directory is unavailable") from None
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            raise OSError("ESPHome enrollment directory is unsafe")
        os.chmod(parent, 0o700)

    def _acquire_enrollment_store_lock_sync(self) -> int | None:
        path = self._enrollment_lock_path()
        if path is None:
            return None
        if fcntl is None:
            raise OSError("ESPHome enrollment persistence requires POSIX flock")
        self._prepare_enrollment_directory()
        flags = os.O_CREAT | os.O_RDWR | getattr(os, "O_CLOEXEC", 0)
        flags |= getattr(os, "O_NOFOLLOW", 0)
        try:
            descriptor = os.open(path, flags, 0o600)
        except OSError:
            raise OSError("ESPHome enrollment lock is unavailable") from None
        try:
            metadata = os.fstat(descriptor)
            if not stat.S_ISREG(metadata.st_mode):
                raise OSError("ESPHome enrollment lock is unsafe")
            os.fchmod(descriptor, 0o600)
            fcntl.flock(descriptor, fcntl.LOCK_EX)
            return descriptor
        except BaseException:
            os.close(descriptor)
            raise

    def _load_enrollment_store(self) -> None:
        if self._enrollment_store_path is None:
            return
        with self._enrollment_store_lock:
            lock_fd = self._acquire_enrollment_store_lock_sync()
            try:
                self._enrollments = self._read_enrollment_store()
            finally:
                self._release_action_lock_sync(lock_fd)

    def _read_enrollment_store(self) -> dict[str, Enrollment]:
        path = self._enrollment_store_path
        if path is None:
            return {}
        self._prepare_enrollment_directory()
        try:
            metadata = path.lstat()
        except FileNotFoundError:
            return {}
        except OSError:
            raise ValueError("ESPHome enrollment store is unavailable") from None
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
            raise ValueError("ESPHome enrollment store is unsafe")
        if metadata.st_size > _MAX_ENROLLMENT_BYTES:
            raise ValueError("ESPHome enrollment store exceeds its size limit")
        flags = os.O_RDONLY | getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
        try:
            descriptor = os.open(path, flags)
        except OSError:
            raise ValueError("ESPHome enrollment store cannot be opened safely") from None
        try:
            opened = os.fstat(descriptor)
            if not stat.S_ISREG(opened.st_mode) or opened.st_size > _MAX_ENROLLMENT_BYTES:
                raise ValueError("ESPHome enrollment store is invalid")
            os.fchmod(descriptor, 0o600)
            with os.fdopen(descriptor, "rb", closefd=False) as source:
                raw = source.read(_MAX_ENROLLMENT_BYTES + 1)
            if len(raw) > _MAX_ENROLLMENT_BYTES:
                raise ValueError("ESPHome enrollment store exceeds its size limit")
        finally:
            os.close(descriptor)
        try:
            document = json.loads(raw)
            if (not isinstance(document, dict) or set(document) != {"version", "devices"}
                    or document["version"] != 1 or not isinstance(document["devices"], list)
                    or len(document["devices"]) > self._max_devices):
                raise ValueError("invalid enrollment store structure")
            records: dict[str, Enrollment] = {}
            for row in document["devices"]:
                if not isinstance(row, dict) or set(row) != {"device_id", "address", "credential", "port"}:
                    raise ValueError("invalid enrollment record")
                device_id, address, credential, port = (
                    row["device_id"], row["address"], row["credential"], row["port"]
                )
                if (not isinstance(device_id, str) or not device_id or len(device_id) > 128
                        or not isinstance(address, str) or not address or len(address) > 253
                        or not isinstance(credential, str) or not credential or len(credential) > 256
                        or isinstance(port, bool) or not isinstance(port, int) or not 1 <= port <= 65535
                        or device_id in records):
                    raise ValueError("invalid enrollment record fields")
                records[device_id] = Enrollment(device_id, address, credential, port)
            return records
        except Exception:
            raise ValueError("ESPHome enrollment store is corrupt; refusing enrollment") from None

    def _persist_enrollment_store(self, records: dict[str, Enrollment]) -> None:
        path = self._enrollment_store_path
        if path is None:
            return
        if len(records) > self._max_devices:
            raise OSError("ESPHome enrollment store is full")
        self._prepare_enrollment_directory()
        document = {
            "version": 1,
            "devices": [
                {"device_id": enrollment.device_id, "address": enrollment.address,
                 "credential": enrollment.credential, "port": enrollment.port}
                for _, enrollment in sorted(records.items())
            ],
        }
        raw = json.dumps(document, separators=(",", ":"), sort_keys=True).encode("utf-8")
        if len(raw) > _MAX_ENROLLMENT_BYTES:
            raise OSError("ESPHome enrollment store exceeds its size limit")
        temp = path.with_name(f"{path.name}.tmp-{os.getpid()}-{time.time_ns()}")
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_CLOEXEC", 0)
        flags |= getattr(os, "O_NOFOLLOW", 0)
        try:
            descriptor = os.open(temp, flags, 0o600)
            try:
                os.fchmod(descriptor, 0o600)
                with os.fdopen(descriptor, "wb", closefd=False) as output:
                    output.write(raw)
                    output.flush()
                    os.fsync(descriptor)
            finally:
                os.close(descriptor)
            os.replace(temp, path)
            os.chmod(path, 0o600)
            directory_fd = os.open(path.parent, os.O_RDONLY | getattr(os, "O_CLOEXEC", 0))
            try:
                os.fsync(directory_fd)
            finally:
                os.close(directory_fd)
        except OSError:
            raise OSError("ESPHome enrollment store could not be persisted") from None
        finally:
            try:
                temp.unlink()
            except FileNotFoundError:
                pass

    def _lock_path(self, key: tuple[str, str, str, str] | None) -> Path | None:
        ledger = self._action_ledger_path
        if ledger is None:
            return None
        if key is None:
            return ledger.with_name(f"{ledger.name}.lock")
        # A fixed lock pool bounds persistent inode use independently of the
        # number of caller/request IDs. All actions for a device map to the
        # same slot, preserving cross-process idempotency serialization.
        digest = hashlib.sha256(key[1].encode("utf-8")).digest()
        slot = int.from_bytes(digest[:4], "big") % _ACTION_LOCK_SLOTS
        return ledger.parent / f"{ledger.name}.action-lock-{slot:02d}"

    @staticmethod
    def _acquire_action_lock_sync(path: Path | None) -> int | None:
        if path is None:
            return None
        if fcntl is None:
            raise OSError("ESPHome action locking requires POSIX flock")
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        flags = os.O_CREAT | os.O_RDWR | getattr(os, "O_CLOEXEC", 0)
        flags |= getattr(os, "O_NOFOLLOW", 0)
        descriptor = os.open(path, flags, 0o600)
        try:
            os.fchmod(descriptor, 0o600)
            fcntl.flock(descriptor, fcntl.LOCK_EX)
            return descriptor
        except BaseException:
            os.close(descriptor)
            raise

    async def _acquire_action_lock(
        self, key: tuple[str, str, str, str]
    ) -> int | None:
        try:
            return await asyncio.to_thread(self._acquire_action_lock_sync, self._lock_path(key))
        except OSError:
            raise ConnectionError("ESPHome action lock is unavailable") from None

    async def _acquire_ledger_lock(self) -> int | None:
        try:
            return await asyncio.to_thread(self._acquire_action_lock_sync, self._lock_path(None))
        except OSError:
            raise ConnectionError("ESPHome action ledger lock is unavailable") from None

    @staticmethod
    def _release_action_lock_sync(descriptor: int | None) -> None:
        if descriptor is None:
            return
        try:
            if fcntl is not None:
                fcntl.flock(descriptor, fcntl.LOCK_UN)
        finally:
            os.close(descriptor)

    async def _release_action_lock(self, descriptor: int | None) -> None:
        await asyncio.to_thread(self._release_action_lock_sync, descriptor)

    def _load_action_ledger(self) -> None:
        self._refresh_action_ledger()

    def _refresh_action_ledger(self) -> None:
        path = self._action_ledger_path
        if path is None or not path.exists():
            if path is not None:
                self._action_records = {}
            return
        try:
            rows = json.loads(path.read_text(encoding="utf-8"))
            if not isinstance(rows, list) or len(rows) > 8192:
                raise ValueError("invalid ESPHome action ledger")
            records: dict[tuple[str, str, str, str], tuple[str, dict[str, Any]]] = {}
            for row in rows:
                key = (row["caller_id"], row["device_id"], row["entity_key"], row["request_id"])
                if not all(isinstance(part, str) for part in key):
                    raise ValueError("invalid ESPHome action ledger key")
                params, result = row["params"], row["result"]
                if not isinstance(params, str) or not isinstance(result, dict):
                    raise ValueError("invalid ESPHome action ledger entry")
                records[key] = (params, result)
            self._action_records = records
        except Exception as exc:
            raise ValueError("ESPHome action ledger is corrupt; refusing actions") from exc

    def _persist_action_ledger(self) -> None:
        path = self._action_ledger_path
        if path is None:
            return
        if len(self._action_records) > 8192:
            raise OSError("ESPHome action ledger full")
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        rows = [
            {"caller_id": key[0], "device_id": key[1], "entity_key": key[2],
             "request_id": key[3], "params": params, "result": result}
            for key, (params, result) in sorted(self._action_records.items())
        ]
        temp = path.with_name(f"{path.name}.tmp-{os.getpid()}-{time.time_ns()}")
        try:
            with temp.open("x", encoding="utf-8") as ledger:
                os.chmod(temp, 0o600)
                json.dump(rows, ledger, separators=(",", ":"), sort_keys=True)
                ledger.flush()
                os.fsync(ledger.fileno())
            os.replace(temp, path)
            os.chmod(path, 0o600)
            descriptor = os.open(path.parent, os.O_RDONLY)
            try:
                os.fsync(descriptor)
            finally:
                os.close(descriptor)
        finally:
            try:
                temp.unlink()
            except FileNotFoundError:
                pass

    async def _wait_for_state(self, key: tuple[str, str], revision: int,
                              timeout: float) -> Any:
        if not 0 < timeout <= 10:
            raise ValueError("state confirmation timeout outside supported bounds")
        if self._state_revisions.get(key, 0) > revision:
            entity = self._enrollments[key[0]].entities[key[1]]
            return entity.state
        future = asyncio.get_running_loop().create_future()
        self._state_waiters.setdefault(key, []).append(future)
        try:
            return await asyncio.wait_for(future, timeout)
        finally:
            waiters = self._state_waiters.get(key, [])
            if future in waiters:
                waiters.remove(future)
            if not waiters:
                self._state_waiters.pop(key, None)

    def mark_stale(self, device_id: str) -> None:
        """Mark cached values stale when a subscription drops unexpectedly."""
        enrollment = self._enrollments[device_id]
        enrollment.status = DeviceStatus.STALE if enrollment.entities else DeviceStatus.DISCONNECTED

    async def reconnect(self, device_id: str, *, attempts: int = 3) -> dict[str, Any]:
        """Bounded reconnect entry point; callers schedule retries/backoff."""
        if not 1 <= attempts <= 5:
            raise ValueError("attempts must be between 1 and 5")
        last_error: Exception | None = None
        for _ in range(attempts):
            try:
                return await self.connect(device_id)
            except Exception as exc:
                last_error = exc
        assert last_error is not None
        raise last_error

    async def disconnect(self, device_id: str) -> None:
        client = self._clients.pop(device_id, None)
        enrollment = self._enrollments[device_id]
        enrollment.status = DeviceStatus.STALE if enrollment.entities else DeviceStatus.DISCONNECTED
        if client is not None:
            await client.close()

    def status(self, device_id: str) -> dict[str, Any]:
        enrollment = self._enrollments.get(device_id)
        if enrollment is None:
            raise KeyError(device_id)
        return enrollment.public_status()


class ActionConflict(ValueError):
    pass


def _validate_action(entity: Entity, value: Any) -> Any:
    if not entity.available:
        raise ValueError("ESPHome entity is unavailable")
    if entity.family == "switch":
        if type(value) is not bool:
            raise ValueError("switch action requires a boolean state")
        return value
    if entity.family == "number":
        if isinstance(value, bool) or not isinstance(value, (int, float)):
            raise ValueError("number action requires a numeric value")
        result = float(value)
        if not math.isfinite(result):
            raise ValueError("number action must be finite")
        if entity.min_value is not None and result < entity.min_value:
            raise ValueError("number action is below the entity minimum")
        if entity.max_value is not None and result > entity.max_value:
            raise ValueError("number action is above the entity maximum")
        if entity.step is not None and entity.step > 0:
            base = entity.min_value if entity.min_value is not None else 0.0
            increments = (result - base) / entity.step
            nearest = round(increments)
            tolerance = max(1e-9, 1e-7 * max(1.0, abs(increments)))
            if abs(increments - nearest) > tolerance:
                raise ValueError("number action does not match the entity step")
        return result
    if entity.family == "button":
        if value is not None:
            raise ValueError("button action does not accept parameters")
        return None
    raise ValueError("ESPHome entity family does not support actions")
