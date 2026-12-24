"""L5 offline measurement helper for the persistent generated worker.

The generated worker speaks one JSON object per line on stdin/stdout.  In its
default mode it emits one ready frame and exits after the shutdown reply.  With
``--persistent`` it resets state after shutdown and emits the next ready frame
immediately, exiting on stdin EOF.

This module is an experiment harness only.  It launches bounded, timed sessions
and compares exact stdout bytes (including the ready frame) for repeated
persistent cycles against fresh processes over alternating saved and unseen
workloads.
"""

from __future__ import annotations

import hashlib
import itertools
import json
import os
import queue
import re
import select
import signal
import statistics
import subprocess
import threading
import time
from pathlib import Path
from time import monotonic, perf_counter_ns

SCHEMA = 'ozma.intent_pilot.state_codegen.persistence.v1'
SAMPLES = 9
RESET_ROUNDS = 3
IDLE_PSS_SAMPLES = 5
PSS_INTERVAL_S = 0.01
MAX_SESSIONS = 64
TIMEOUT_S = 5.0
CLEANUP_TIMEOUT_S = 2.0

_PSS_RE = re.compile(r'^Pss:\s+(\d+)\s+kB\s*$', re.MULTILINE)
_KEY_RE = re.compile(r'^[A-Za-z0-9_.-]{1,32}$')
_EOF = object()


class _Budget:
    def __init__(self, limit=MAX_SESSIONS):
        self.limit = limit
        self.count = 0
        self.maximum = limit

    def take(self):
        if self.count >= self.limit:
            raise RuntimeError(f'session limit exceeded ({self.limit})')
        self.count += 1


def _sha256(data):
    return hashlib.sha256(data).hexdigest()


def _round(value):
    return round(float(value), 3)


def _median_or_none(values):
    if not values:
        return None
    value = statistics.median(values)
    return int(value) if isinstance(value, int) else _round(value)


def _tree_pss_kib(pid):
    """Sum PSS over a process and its descendants; None if /proc is absent."""
    total = 0
    found = False
    seen = set()
    stack = [int(pid)]
    while stack:
        current = stack.pop()
        if current in seen:
            continue
        seen.add(current)
        try:
            text = Path(f'/proc/{current}/smaps_rollup').read_text(encoding='ascii')
        except OSError:
            text = None
        if text is not None:
            match = _PSS_RE.search(text)
            if match is not None:
                total += int(match.group(1))
                found = True
        try:
            children = Path(f'/proc/{current}/task/{current}/children').read_text(
                encoding='ascii').split()
        except OSError:
            children = []
        for child in children:
            try:
                stack.append(int(child))
            except ValueError:
                continue
    return total if found else None


def _sample_idle_pss(session, count=IDLE_PSS_SAMPLES, interval=PSS_INTERVAL_S):
    values = []
    for index in range(count):
        value = _tree_pss_kib(session.pid)
        if value is None:
            return []
        values.append(value)
        if index + 1 < count:
            time.sleep(interval)
    return values


class Session:
    """One worker process with draining reader threads and bounded I/O."""

    def __init__(self, binary, persistent, budget, timeout=TIMEOUT_S):
        budget.take()
        self.binary = Path(binary)
        self.persistent = bool(persistent)
        self.timeout = float(timeout)
        self.closed = False
        self._stderr = bytearray()
        self._reader_error = None
        self._stderr_error = None
        command = [str(self.binary)]
        if self.persistent:
            command.append('--persistent')
        self.proc = subprocess.Popen(
            command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
            start_new_session=(os.name == 'posix'),
        )
        self.pid = self.proc.pid
        self.lines = queue.Queue()
        self._eof = threading.Event()
        try:
            os.set_blocking(self.proc.stdin.fileno(), False)
        except OSError:
            pass
        self._stdout_thread = threading.Thread(
            target=self._read_stdout, name=f'stdout-{self.pid}', daemon=True)
        self._stderr_thread = threading.Thread(
            target=self._read_stderr, name=f'stderr-{self.pid}', daemon=True)
        self._stdout_thread.start()
        self._stderr_thread.start()

    def _read_stdout(self):
        buffer = bytearray()
        try:
            fd = self.proc.stdout.fileno()
            while True:
                chunk = os.read(fd, 65536)
                if not chunk:
                    break
                buffer.extend(chunk)
                while True:
                    index = buffer.find(b'\n')
                    if index < 0:
                        break
                    line = bytes(buffer[:index + 1])
                    del buffer[:index + 1]
                    self.lines.put(line)
            if buffer:
                self.lines.put(bytes(buffer))
        except (OSError, ValueError) as exc:
            self._reader_error = repr(exc)
        finally:
            self._eof.set()
            self.lines.put(_EOF)

    def _read_stderr(self):
        try:
            fd = self.proc.stderr.fileno()
            while True:
                chunk = os.read(fd, 65536)
                if not chunk:
                    break
                if len(self._stderr) < 65536:
                    self._stderr.extend(chunk[:65536 - len(self._stderr)])
        except (OSError, ValueError) as exc:
            self._stderr_error = repr(exc)

    @property
    def stderr_bytes(self):
        return bytes(self._stderr)

    def _description(self, message):
        stderr = self.stderr_bytes[:300].decode('utf-8', 'replace')
        detail = f'{message} (pid={self.pid}, persistent={self.persistent}, '
        detail += f'rc={self.proc.poll()}, stderr={stderr!r})'
        if self._reader_error:
            detail += f' reader_error={self._reader_error}'
        return detail

    def send(self, data, timeout=None):
        timeout = self.timeout if timeout is None else float(timeout)
        deadline = monotonic() + timeout
        fd = self.proc.stdin.fileno()
        view = memoryview(bytes(data))
        while len(view):
            if self.closed:
                raise RuntimeError(self._description('stdin write on closed session'))
            if self.proc.poll() is not None:
                raise RuntimeError(self._description('stdin write after process exit'))
            remaining = deadline - monotonic()
            if remaining <= 0:
                raise TimeoutError(self._description(
                    f'timed out writing stdin after {timeout:g}s'))
            try:
                _, writable, _ = select.select([], [fd], [], min(remaining, 0.05))
            except (OSError, ValueError) as exc:
                raise RuntimeError(self._description('stdin select failed')) from exc
            if not writable:
                continue
            try:
                written = os.write(fd, view)
            except BlockingIOError:
                continue
            except InterruptedError:
                continue
            except BrokenPipeError as exc:
                raise RuntimeError(self._description('stdin pipe closed')) from exc
            except OSError as exc:
                raise RuntimeError(self._description('stdin write failed')) from exc
            if written <= 0:
                raise RuntimeError(self._description('short stdin write'))
            view = view[written:]

    def readline(self, timeout=None):
        timeout = self.timeout if timeout is None else float(timeout)
        deadline = monotonic() + timeout
        while True:
            remaining = deadline - monotonic()
            if remaining <= 0:
                raise TimeoutError(self._description(
                    f'timed out waiting for stdout line after {timeout:g}s'))
            if self._eof.is_set() and self.lines.empty():
                raise EOFError(self._description('stdout closed before expected line'))
            try:
                item = self.lines.get(timeout=min(remaining, 0.05))
            except queue.Empty:
                continue
            if item is _EOF:
                raise EOFError(self._description('stdout closed before expected line'))
            return item

    def wait_exit(self, timeout=None):
        timeout = self.timeout if timeout is None else float(timeout)
        if self.proc.poll() is not None:
            return self.proc.returncode
        try:
            return self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired as exc:
            self.abort()
            raise TimeoutError(self._description(
                f'timed out waiting for process exit after {timeout:g}s')) from exc

    def extra_lines(self):
        extras = []
        while True:
            try:
                item = self.lines.get_nowait()
            except queue.Empty:
                break
            if item is not _EOF:
                extras.append(item)
        return extras

    def _kill(self):
        if self.proc.poll() is not None:
            return
        if os.name == 'posix':
            try:
                os.killpg(self.proc.pid, signal.SIGKILL)
            except OSError:
                pass
        try:
            self.proc.kill()
        except OSError:
            pass

    def _join_threads(self, timeout=CLEANUP_TIMEOUT_S):
        for thread in (self._stdout_thread, self._stderr_thread):
            if thread.is_alive():
                thread.join(timeout=timeout)

    def _close_fds(self):
        for stream in (self.proc.stdin, self.proc.stdout, self.proc.stderr):
            if stream is not None:
                try:
                    stream.close()
                except OSError:
                    pass

    def close(self, timeout=CLEANUP_TIMEOUT_S):
        if self.closed:
            return self.proc.returncode
        try:
            if self.proc.stdin is not None and not self.proc.stdin.closed:
                try:
                    self.proc.stdin.close()
                except OSError:
                    pass
            if self.proc.poll() is None:
                try:
                    self.proc.wait(timeout=timeout)
                except subprocess.TimeoutExpired:
                    self._kill()
                    try:
                        self.proc.wait(timeout=CLEANUP_TIMEOUT_S)
                    except subprocess.TimeoutExpired:
                        pass
        finally:
            self._join_threads()
            self._close_fds()
            self.closed = True
        return self.proc.returncode

    def abort(self):
        if self.closed:
            return
        try:
            self._kill()
            try:
                self.proc.wait(timeout=CLEANUP_TIMEOUT_S)
            except subprocess.TimeoutExpired:
                pass
        finally:
            self._join_threads()
            self._close_fds()
            self.closed = True


def _split_lines(data):
    return data.splitlines(keepends=True)


def _line_count(payload):
    if not payload:
        return 0
    parts = payload.split(b'\n')
    if parts and parts[-1] == b'':
        parts.pop()
    return len(parts)


def _check_output(label, actual, expected):
    if actual == expected:
        return
    actual_lines = _split_lines(actual)
    expected_lines = _split_lines(expected)
    for index, (left, right) in enumerate(
            itertools.zip_longest(actual_lines, expected_lines)):
        if left != right:
            raise AssertionError(
                f'{label}: stdout mismatch at line {index + 1}: '
                f'actual={left!r} expected={right!r} '
                f'(bytes {len(actual)} vs {len(expected)})')
    raise AssertionError(
        f'{label}: stdout mismatch (bytes {len(actual)} vs {len(expected)})')


def _run_fresh(binary, payload, expected, ready_expected, input_lines, budget,
               label, timeout=TIMEOUT_S):
    """Run one fresh default session and return exact output plus timings."""
    started = perf_counter_ns()
    session = Session(binary, False, budget, timeout)
    try:
        ready = session.readline(timeout)
        at_ready = perf_counter_ns()
        if ready_expected is not None and ready != ready_expected:
            raise AssertionError(
                f'{label}: ready frame mismatch: actual={ready!r} '
                f'expected={ready_expected!r}')
        work_started = perf_counter_ns()
        session.send(payload, timeout)
        replies = [session.readline(timeout) for _ in range(input_lines)]
        at_replies = perf_counter_ns()
        actual = ready + b''.join(replies)
        if expected is not None:
            _check_output(label, actual, expected)
        returncode = session.wait_exit(timeout)
        at_exit = perf_counter_ns()
        session.close()
        if returncode != 0:
            raise RuntimeError(
                f'{label}: fresh session exit code {returncode}: '
                f'stderr={session.stderr_bytes[:300].decode("utf-8", "replace")!r}')
        extras = session.extra_lines()
        if extras:
            raise AssertionError(
                f'{label}: unexpected extra stdout lines: {extras[:2]!r}')
        return {
            'output': actual,
            'returncode': returncode,
            'timings': {
                'ready_ms': _round((at_ready - started) / 1e6),
                'workload_ms': _round((at_replies - work_started) / 1e6),
                'exit_ms': _round((at_exit - at_replies) / 1e6),
                'total_ms': _round((at_exit - started) / 1e6),
            },
        }
    finally:
        if not session.closed:
            session.abort()


def _persistent_cycle(session, ready, payload, expected, ready_expected,
                      input_lines, label, timeout=TIMEOUT_S):
    """Run one workload/reset cycle on an already-ready persistent session."""
    started = perf_counter_ns()
    session.send(payload, timeout)
    replies = [session.readline(timeout) for _ in range(input_lines)]
    at_replies = perf_counter_ns()
    actual = ready + b''.join(replies)
    _check_output(label, actual, expected)
    next_ready = session.readline(timeout)
    at_next_ready = perf_counter_ns()
    if next_ready != ready_expected:
        raise AssertionError(
            f'{label}: post-shutdown ready frame mismatch: '
            f'actual={next_ready!r} expected={ready_expected!r}')
    timings = {
        'workload_ms': _round((at_replies - started) / 1e6),
        'reset_ms': _round((at_next_ready - at_replies) / 1e6),
        'cycle_ms': _round((at_next_ready - started) / 1e6),
        'total_ms': _round((at_next_ready - started) / 1e6),
    }
    return next_ready, actual, timings


def _probe_known_key(streams):
    for payload in streams.values():
        for raw in payload.splitlines():
            try:
                command = json.loads(raw)
            except json.JSONDecodeError:
                command = None
            if not isinstance(command, dict):
                continue
            if command.get('op') not in ('add', 'set', 'del', 'get'):
                continue
            key = command.get('key')
            if isinstance(key, str) and _KEY_RE.fullmatch(key):
                return key
    return 'persistence_known'


def _reset_probe(known_key):
    absent_key = '__reset_absent__'
    added_key = 'persistence_reset_probe'
    if known_key == absent_key:
        absent_key = '__reset_absent_2__'
    if known_key == added_key:
        known_key = 'persistence_known'
    if absent_key == added_key:
        absent_key = '__reset_absent_2__'
    commands = [
        {'op': 'snapshot'},
        {'op': 'get', 'key': known_key},
        {'op': 'get', 'key': absent_key},
        {'op': 'add', 'key': added_key, 'seq': 1, 'value': 7},
        {'op': 'get', 'key': added_key},
        {'op': 'snapshot'},
        {'op': 'shutdown'},
    ]
    payload = b''.join(
        json.dumps(command, separators=(',', ':')).encode('utf-8') + b'\n'
        for command in commands)
    return payload, known_key, absent_key, added_key


def _validate_probe_output(output, payload, label):
    lines = _split_lines(output)
    if len(lines) != 1 + _line_count(payload):
        raise AssertionError(
            f'{label}: probe line count {len(lines)} != '
            f'{1 + _line_count(payload)}')
    try:
        ready = json.loads(lines[0])
        replies = [json.loads(line) for line in lines[1:]]
    except Exception as exc:
        raise AssertionError(f'{label}: probe emitted invalid JSON') from exc
    if isinstance(ready, dict) and 'type' in ready and ready.get('type') != 'ready':
        raise AssertionError(f'{label}: probe ready frame {ready!r}')
    if len(replies) != 7:
        raise AssertionError(f'{label}: expected 7 probe replies, got {len(replies)}')
    snapshot_before, get_known, get_absent, add, get_added, snapshot_after, shutdown = replies
    observations = {}
    for name, reply in [('snapshot_before', snapshot_before), ('get_known', get_known),
                        ('get_absent', get_absent), ('add', add),
                        ('get_added', get_added), ('snapshot_after', snapshot_after),
                        ('shutdown', shutdown)]:
        if not isinstance(reply, dict):
            raise TypeError(f'{label}: {name} reply is not an object: {reply!r}')
        if 'ok' in reply and reply.get('ok') is not True:
            raise AssertionError(f'{label}: {name} failed: {reply!r}')
    previous_sequence = snapshot_before.get('seq', 0)
    previous_count = snapshot_before.get('count', 0)
    previous_items = snapshot_before.get('items', [])
    if previous_sequence != 0:
        raise AssertionError(f'{label}: state seq not reset: {snapshot_before!r}')
    if previous_count != 0 or previous_items != []:
        raise AssertionError(f'{label}: state not empty after reset: {snapshot_before!r}')
    if get_known.get('exists', False) is not False:
        raise AssertionError(f'{label}: previously present key survived reset: {get_known!r}')
    if get_absent.get('exists', False) is not False:
        raise AssertionError(f'{label}: absent key unexpectedly present: {get_absent!r}')
    if add.get('ok', True) is not True:
        raise AssertionError(f'{label}: add after reset failed: {add!r}')
    if get_added.get('exists') is False:
        raise AssertionError(f'{label}: add was not visible: {get_added!r}')
    observations.update({
        'snapshot_seq': previous_sequence,
        'snapshot_count': previous_count,
        'snapshot_items': len(previous_items) if isinstance(previous_items, list) else None,
        'known_key_exists': get_known.get('exists', False),
        'absent_key_exists': get_absent.get('exists', False),
        'add_ok': add.get('ok', True),
        'added_key_exists': get_added.get('exists'),
        'post_snapshot_seq': snapshot_after.get('seq'),
        'post_snapshot_count': snapshot_after.get('count'),
        'shutdown_type': shutdown.get('type'),
    })
    if observations['shutdown_type'] is not None and observations['shutdown_type'] != 'shutdown':
        raise AssertionError(f'{label}: shutdown reply type {shutdown!r}')
    return observations


def _select_keys(streams):
    keys = list(streams)
    if not keys:
        raise ValueError('streams must contain saved and unseen workloads')
    saved_key = 'saved' if 'saved' in streams else keys[0]
    if 'unseen' in streams and 'unseen' != saved_key:
        unseen_key = 'unseen'
    else:
        unseen_key = next((key for key in keys if key != saved_key),
                          saved_key)
    return saved_key, unseen_key


def _validate_inputs(binary, streams, expected):
    binary = Path(binary)
    if not binary.is_file():
        raise FileNotFoundError(f'worker binary not found: {binary}')
    if not isinstance(streams, dict) or not streams:
        raise ValueError('streams must be a non-empty dict')
    if not isinstance(expected, dict):
        raise TypeError('expected must be a dict')
    saved_key, unseen_key = _select_keys(streams)
    for key in {saved_key, unseen_key}:
        if key not in expected:
            raise ValueError(f'missing expected output for stream {key!r}')
        if not isinstance(streams[key], (bytes, bytearray)):
            raise TypeError(f'stream {key!r} must be bytes')
        if not isinstance(expected[key], (bytes, bytearray)):
            raise TypeError(f'expected[{key!r}] must be bytes')
    return binary, saved_key, unseen_key


def measure(binary: Path, streams: dict[str, bytes],
            expected: dict[str, bytes]) -> dict:
    """Measure repeated --persistent cycles against fresh default sessions.

    Returns a JSON-serializable report containing exact-output validation,
    alternating saved/unseen timing samples and medians, repeated reset probes
    compared with a fresh worker, and idle PSS samples.
    """
    binary, saved_key, unseen_key = _validate_inputs(binary, streams, expected)
    budget = _Budget(MAX_SESSIONS)
    workloads = {}
    for role, key in [('saved', saved_key), ('unseen', unseen_key)]:
        payload = bytes(streams[key])
        expected_bytes = bytes(expected[key])
        input_lines = _line_count(payload)
        expected_lines = _split_lines(expected_bytes)
        if input_lines < 1:
            raise ValueError(f'stream {key!r} has no input lines')
        if len(expected_lines) != 1 + input_lines:
            raise ValueError(
                f'expected[{key!r}] has {len(expected_lines)} lines; '
                f'expected {1 + input_lines} (ready plus one reply per input)')
        workloads[role] = {
            'key': key,
            'payload': payload,
            'expected': expected_bytes,
            'input_lines': input_lines,
            'expected_lines': len(expected_lines),
            'ready': expected_lines[0],
        }
    ready_line = workloads['saved']['ready']
    if workloads['unseen']['ready'] != ready_line:
        raise ValueError('saved and unseen streams do not share a ready frame')
    if ready_line != _split_lines(bytes(expected[saved_key]))[0]:
        raise ValueError('inconsistent ready frame')

    probe_key = _probe_known_key(streams)
    probe_payload, probe_known_key, probe_absent_key, probe_added_key = \
        _reset_probe(probe_key)
    probe_lines = _line_count(probe_payload)

    fresh_validation = {}
    fresh_probe_output = None
    fresh_idle_samples = []
    persistent = None
    try:
        # 1. Default fresh worker: exact expected output and clean shutdown exit.
        for role in ('saved', 'unseen'):
            item = workloads[role]
            result = _run_fresh(
                binary, item['payload'], item['expected'], ready_line,
                item['input_lines'], budget, f'fresh validation {role}')
            fresh_validation[role] = {
                'stream': item['key'],
                'exact': True,
                'expected_lines': item['expected_lines'],
                'stdout_sha256': _sha256(result['output']),
                'returncode': result['returncode'],
            }

        # 2. Fresh reference for the reset probe (snapshot/get empty check).
        result = _run_fresh(
            binary, probe_payload, None, ready_line, probe_lines, budget,
            'fresh reset probe')
        fresh_probe_output = result['output']
        fresh_probe_observations = _validate_probe_output(
            fresh_probe_output, probe_payload, 'fresh reset probe')

        # 3. Idle PSS from a fresh default worker paused at its ready frame.
        fresh_idle = Session(binary, False, budget, TIMEOUT_S)
        try:
            ready = fresh_idle.readline(TIMEOUT_S)
            if ready != ready_line:
                raise AssertionError(
                    f'fresh idle: ready frame mismatch: {ready!r} != {ready_line!r}')
            time.sleep(PSS_INTERVAL_S)
            fresh_idle_samples = _sample_idle_pss(fresh_idle)
            fresh_idle.send(b'{"op":"shutdown"}\n', TIMEOUT_S)
            fresh_idle.readline(TIMEOUT_S)
            code = fresh_idle.wait_exit(TIMEOUT_S)
            fresh_idle.close()
            if code != 0:
                raise RuntimeError(f'fresh idle: exit code {code}')
            if fresh_idle.extra_lines():
                raise AssertionError('fresh idle: unexpected extra stdout lines')
        finally:
            if not fresh_idle.closed:
                fresh_idle.abort()

        # 4. Persistent worker: startup ready, repeated reset checks, benchmarks.
        persistent = Session(binary, True, budget, TIMEOUT_S)
        persistent_ready = persistent.readline(TIMEOUT_S)
        if persistent_ready != ready_line:
            raise AssertionError(
                f'persistent startup ready mismatch: '
                f'actual={persistent_ready!r} expected={ready_line!r}')

        reset_rounds = []
        for round_index in range(RESET_ROUNDS):
            role = 'saved' if round_index % 2 == 0 else 'unseen'
            item = workloads[role]
            persistent_ready, _, _ = _persistent_cycle(
                persistent, persistent_ready, item['payload'], item['expected'],
                ready_line, item['input_lines'],
                f'persistent reset workload round {round_index + 1} ({role})')
            persistent_ready, probe_actual, _ = _persistent_cycle(
                persistent, persistent_ready, probe_payload, fresh_probe_output,
                ready_line, probe_lines,
                f'persistent reset probe round {round_index + 1}')
            observations = _validate_probe_output(
                probe_actual, probe_payload,
                f'persistent reset probe round {round_index + 1}')
            reset_rounds.append({
                'round': round_index + 1,
                'workload': role,
                'stream': item['key'],
                'workload_exact': True,
                'probe_matches_fresh': probe_actual == fresh_probe_output,
                'observations': observations,
            })

        time.sleep(PSS_INTERVAL_S)
        persistent_pss_before = _sample_idle_pss(persistent)

        per_role_samples = {
            role: {'persistent': [], 'fresh': []}
            for role in ('saved', 'unseen')
        }
        sample_rows = []
        for sample_index in range(SAMPLES):
            order = ['saved', 'unseen'] if sample_index % 2 == 0 else ['unseen', 'saved']
            row = {
                'sample': sample_index + 1,
                'workload_order': order,
                'workloads': {},
            }
            for position, role in enumerate(order):
                item = workloads[role]
                arm_order = (['persistent', 'fresh']
                             if (sample_index + position) % 2 == 0
                             else ['fresh', 'persistent'])
                measured = {'arm_order': arm_order}
                for arm in arm_order:
                    if arm == 'persistent':
                        persistent_ready, _, timings = _persistent_cycle(
                            persistent, persistent_ready, item['payload'],
                            item['expected'], ready_line, item['input_lines'],
                            f'persistent sample {sample_index + 1} {role}')
                    else:
                        result = _run_fresh(
                            binary, item['payload'], item['expected'], ready_line,
                            item['input_lines'], budget,
                            f'fresh sample {sample_index + 1} {role}')
                        timings = result['timings']
                    measured[arm] = timings
                    per_role_samples[role][arm].append(timings)
                row['workloads'][role] = measured
            sample_rows.append(row)

        time.sleep(PSS_INTERVAL_S)
        persistent_pss_after = _sample_idle_pss(persistent)

        # EOF on a persistent worker must exit cleanly without extra output.
        if persistent.proc.poll() is not None:
            raise RuntimeError(
                f'persistent worker exited before EOF (code {persistent.proc.returncode})')
        persistent.proc.stdin.close()
        code = persistent.wait_exit(TIMEOUT_S)
        persistent.close()
        if code != 0:
            raise RuntimeError(
                f'persistent worker exit code {code} on EOF: '
                f'stderr={persistent.stderr_bytes[:300].decode("utf-8", "replace")!r}')
        extras = persistent.extra_lines()
        if extras:
            raise AssertionError(
                f'persistent worker emitted extra stdout after final ready: {extras[:2]!r}')

    finally:
        if persistent is not None and not persistent.closed:
            persistent.abort()

    role_records = {}
    for role in ('saved', 'unseen'):
        item = workloads[role]
        persistent_entries = per_role_samples[role]['persistent']
        fresh_entries = per_role_samples[role]['fresh']
        persistent_cycle_ms = [entry['cycle_ms'] for entry in persistent_entries]
        fresh_total_ms = [entry['total_ms'] for entry in fresh_entries]

        def metric_median(entries, metric):
            return _round(statistics.median(entry[metric] for entry in entries))

        medians = {
            'persistent_cycle': metric_median(persistent_entries, 'cycle_ms'),
            'persistent_workload': metric_median(persistent_entries, 'workload_ms'),
            'persistent_reset': metric_median(persistent_entries, 'reset_ms'),
            'fresh_total': metric_median(fresh_entries, 'total_ms'),
            'fresh_workload': metric_median(fresh_entries, 'workload_ms'),
            'fresh_ready': metric_median(fresh_entries, 'ready_ms'),
            'fresh_exit': metric_median(fresh_entries, 'exit_ms'),
        }
        persistent_median = medians['persistent_cycle']
        fresh_median = medians['fresh_total']
        role_records[role] = {
            'role': role,
            'stream': item['key'],
            'input_bytes': len(item['payload']),
            'input_lines': item['input_lines'],
            'input_sha256': _sha256(item['payload']),
            'expected_bytes': len(item['expected']),
            'expected_lines': item['expected_lines'],
            'expected_sha256': _sha256(item['expected']),
            'samples': {
                'persistent': persistent_entries,
                'fresh': fresh_entries,
            },
            'persistent_samples_ms': persistent_cycle_ms,
            'fresh_samples_ms': fresh_total_ms,
            'persistent_median_ms': persistent_median,
            'fresh_median_ms': fresh_median,
            'median_ms': medians,
            'comparison': {
                'fresh_minus_persistent_ms': _round(fresh_median - persistent_median),
                'workload_fresh_minus_persistent_ms': _round(
                    medians['fresh_workload'] - medians['persistent_workload']),
                'fresh_over_persistent': (
                    _round(fresh_median / persistent_median)
                    if persistent_median > 0 else None),
            },
        }

    persistent_pss = persistent_pss_before + persistent_pss_after
    persistent_pss_median = _median_or_none(persistent_pss)
    fresh_pss_median = _median_or_none(fresh_idle_samples)
    streams_report = {}
    for role in ('saved', 'unseen'):
        key = role_records[role]['stream']
        streams_report[key] = role_records[role]

    report = {
        'schema': SCHEMA,
        'binary': str(binary),
        'samples_per_arm': SAMPLES,
        'max_sessions': MAX_SESSIONS,
        'session_count': budget.count,
        'stream_order': ['saved', 'unseen'],
        'workloads': role_records,
        'streams': streams_report,
        'samples': sample_rows,
        'medians_ms': {
            role: {
                'persistent': role_records[role]['persistent_median_ms'],
                'fresh': role_records[role]['fresh_median_ms'],
            }
            for role in ('saved', 'unseen')
        },
        'persistent_median_ms': {
            role_records[role]['stream']: role_records[role]['persistent_median_ms']
            for role in ('saved', 'unseen')
        },
        'fresh_median_ms': {
            role_records[role]['stream']: role_records[role]['fresh_median_ms']
            for role in ('saved', 'unseen')
        },
        'persistent_idle_pss_kib': persistent_pss_median,
        'fresh_idle_pss_kib': fresh_pss_median,
        'idle_pss_kib': {
            'persistent': {
                'samples': persistent_pss,
                'median': persistent_pss_median,
                'before_workload_samples': persistent_pss_before,
                'after_workload_samples': persistent_pss_after,
            },
            'fresh': {
                'samples': fresh_idle_samples,
                'median': fresh_pss_median,
            },
        },
        'reset_checks': {
            'passed': True,
            'rounds': reset_rounds,
            'count': len(reset_rounds),
            'resets_verified': len(reset_rounds) * 2,
            'probe_stream_sha256': _sha256(probe_payload),
            'probe_expected_sha256': _sha256(fresh_probe_output),
            'probe_known_key': probe_known_key,
            'probe_absent_key': probe_absent_key,
            'probe_added_key': probe_added_key,
            'fresh_reference_observations': fresh_probe_observations,
            'empty_snapshot_checked': True,
            'get_absent_checked': True,
        },
        'validation': {
            'fresh': fresh_validation,
            'persistent_startup_ready': True,
            'persistent_exact_cycles': True,
            'persistent_eof_exit_code': 0,
        },
    }
    # Fail early if any future edit accidentally introduces a non-JSON value.
    json.dumps(report)
    return report
