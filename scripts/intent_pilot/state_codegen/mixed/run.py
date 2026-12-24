"""Measure mixed JS UI + retained native step placement offline.

Arms keep the UI/display/Intl/callback ownership in a Node or Bun host:
  js                      source `function step(event)` evaluated in-process
  retained-single         each event crosses to one retained native child
  retained-batch          up to 64 events cross per write/read batch
It records exact display/callback digests, boundary bytes, crossings, time,
single-process-tree PSS (including the child), three concurrent live
independent sessions per arm, and no-fallback/no-replay failure controls.
"""

import argparse
import contextlib
import hashlib
import json
import os
import queue
import select
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from statistics import median
from time import perf_counter

HERE = Path(__file__).resolve().parent
HOST = HERE / 'host.cjs'
SCHEMA = 'ozma.mixed-retained-ui/1'


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    return sha256_bytes(Path(path).read_bytes())


def round3(value):
    return round(float(value), 3)


def load_events(path):
    events = []
    for index, raw in enumerate(Path(path).read_text(encoding='utf-8').splitlines()):
        if not raw.strip():
            continue
        event = json.loads(raw)
        if not isinstance(event, list):
            raise TypeError(f'input line {index + 1} is not an array')
        events.append(event)
    return events


def probe_runtime(command, expected_name):
    if not command:
        return {'available': False, 'reason': 'not provided'}
    has_slash = os.sep in command or (os.altsep and os.altsep in command)
    executable = command if has_slash else shutil.which(command)
    if not executable or not Path(executable).is_file():
        return {'available': False, 'command': command, 'reason': 'executable not found'}
    if not os.access(executable, os.X_OK):
        return {'available': False, 'command': executable, 'reason': 'not executable'}
    try:
        proc = subprocess.run(
            [executable, '--version'], capture_output=True, text=True, timeout=5, check=False,
        )
    except (OSError, subprocess.SubprocessError, UnicodeError) as error:
        return {'available': False, 'command': executable, 'reason': f'version probe failed: {error}'}
    if proc.returncode != 0:
        return {
            'available': False, 'command': executable,
            'reason': f'version probe exited {proc.returncode}',
        }
    version = (proc.stdout or proc.stderr).strip().splitlines()
    return {
        'available': True,
        'command': executable,
        'name': expected_name,
        'version': version[0] if version else '',
    }


def host_command(runtime, source, input_path, mode, worker, batch_size, timeout_ms,
                 extra=()):
    command = [
        runtime, str(HOST),
        '--source', str(source),
        '--events', str(input_path),
        '--mode', mode,
        '--batch-size', str(batch_size),
        '--timeout-ms', str(timeout_ms),
    ]
    if mode != 'js':
        command.extend(['--worker', str(worker)])
    command.extend(extra)
    return command


def parse_json_stdout(stdout):
    lines = [line for line in stdout.splitlines() if line.strip()]
    if not lines:
        return None, 'empty stdout'
    try:
        return json.loads(lines[-1]), None
    except (json.JSONDecodeError, UnicodeError) as error:
        return None, f'invalid JSON stdout: {error}'


def run_host_normal(runtime, source, input_path, mode, worker, batch_size,
                    timeout_ms, python_timeout=None, extra=()):
    command = host_command(
        runtime, source, input_path, mode, worker, batch_size, timeout_ms, extra,
    )
    if python_timeout is None:
        python_timeout = max(15.0, (timeout_ms / 1000.0) * 4.0 + 10.0)
    start = perf_counter()
    proc = subprocess.Popen(
        command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, text=True,
    )
    timed_out = False
    try:
        stdout, stderr = proc.communicate(timeout=python_timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        proc.kill()
        stdout, stderr = proc.communicate()
    wall_ms = round3((perf_counter() - start) * 1000.0)
    parsed, parse_error = parse_json_stdout(stdout)
    return {
        'returncode': proc.returncode,
        'wall_ms': wall_ms,
        'timed_out': timed_out,
        'stdout': stdout,
        'stderr': stderr[:4096],
        'json': parsed,
        'parse_error': parse_error,
    }


class FdLineReader:
    def __init__(self, stream):
        self.stream = stream
        self.fd = stream.fileno()
        self.buffer = b''

    def read_line(self, timeout):
        deadline = time.monotonic() + timeout
        while b'\n' not in self.buffer:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError('timed out waiting for host line')
            ready, _, _ = select.select([self.fd], [], [], remaining)
            if not ready:
                raise TimeoutError('timed out waiting for host line')
            chunk = os.read(self.fd, 65536)
            if not chunk:
                if not self.buffer:
                    raise EOFError('host closed stdout')
                break
            self.buffer += chunk
        index = self.buffer.find(b'\n')
        if index < 0:
            line, self.buffer = self.buffer, b''
        else:
            line, self.buffer = self.buffer[:index], self.buffer[index + 1:]
        return line


def drain_stream(stream, sink):
    with contextlib.suppress(OSError, ValueError):
        sink.append(stream.read())


class HostSampleSession:
    def __init__(self, runtime, source, input_path, mode, worker, batch_size,
                 timeout_ms, sample_after):
        command = host_command(
            runtime, source, input_path, mode, worker, batch_size, timeout_ms,
            extra=('--sample-after', str(sample_after), '--sample-hold'),
        )
        self.proc = subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, bufsize=0,
        )
        self.reader = FdLineReader(self.proc.stdout)
        self.stderr_chunks = []
        self.stderr_thread = threading.Thread(
            target=drain_stream, args=(self.proc.stderr, self.stderr_chunks), daemon=True,
        )
        self.stderr_thread.start()
        self.released = False

    def wait_sample_ready(self, timeout):
        line = self.reader.read_line(timeout)
        try:
            message = json.loads(line.decode('utf-8'))
        except Exception as error:
            raise RuntimeError(f'bad sample_ready line: {error}') from error
        if not message.get('sample_ready'):
            raise RuntimeError(f'host exited or did not emit sample_ready: {message}')
        return message

    def release(self, timeout):
        self.proc.stdin.write(b'go\n')
        self.proc.stdin.flush()
        self.released = True
        line = self.reader.read_line(timeout)
        self.proc.wait(timeout=timeout)
        try:
            message = json.loads(line.decode('utf-8'))
        finally:
            with contextlib.suppress(OSError):
                self.proc.stdin.close()
        return message, self.proc.returncode

    def kill(self):
        if self.proc.poll() is None:
            with contextlib.suppress(ProcessLookupError):
                self.proc.kill()
        with contextlib.suppress(subprocess.TimeoutExpired):
            self.proc.wait(timeout=2)
        with contextlib.suppress(OSError):
            self.proc.stdin.close()


def read_pss_kib(pid):
    text = Path(f'/proc/{pid}/smaps_rollup').read_text(encoding='utf-8')
    for line in text.splitlines():
        if line.startswith('Pss:'):
            return int(line.split()[1])
    raise RuntimeError(f'Pss missing for pid {pid}')


def process_tree(pid):
    seen = set()
    stack = [pid]
    ordered = []
    while stack:
        current = stack.pop()
        if current in seen:
            continue
        seen.add(current)
        ordered.append(current)
        task_dir = Path(f'/proc/{current}/task')
        try:
            tasks = list(task_dir.iterdir())
        except OSError:
            continue
        for task in tasks:
            try:
                children = (task / 'children').read_text(encoding='utf-8').split()
            except OSError:
                continue
            for child in children:
                child_pid = int(child)
                if child_pid not in seen:
                    stack.append(child_pid)
    return ordered


def sample_tree_pss(pid):
    pids = process_tree(pid)
    total = 0
    breakdown = {}
    for current in pids:
        try:
            value = read_pss_kib(current)
        except FileNotFoundError:
            if current == pid:
                raise
            continue
        total += value
        breakdown[str(current)] = value
    return total, breakdown


def measure_host_pss(runtime, source, input_path, mode, worker, batch_size,
                     timeout_ms, sample_after, instances):
    sessions = []
    try:
        for _ in range(instances):
            sessions.append(HostSampleSession(
                runtime, source, input_path, mode, worker, batch_size,
                timeout_ms, sample_after,
            ))
        wait_timeout = max(5.0, timeout_ms / 1000.0 + 5.0)
        for session in sessions:
            session.wait_sample_ready(wait_timeout)
        total = 0
        process_counts = []
        for session in sessions:
            pss, breakdown = sample_tree_pss(session.proc.pid)
            total += pss
            process_counts.append(len(breakdown))
        results = []
        for session in sessions:
            message, returncode = session.release(wait_timeout)
            if returncode != 0 or not message.get('ok'):
                raise RuntimeError(
                    f'host sample failed rc={returncode} message={message} '
                    f'stderr={"".join(session.stderr_chunks)[:500]}'
                )
            results.append(message)
        return {
            'total_kib': total,
            'per_instance_kib': total / instances,
            'process_counts': process_counts,
            'instances': instances,
            'completed_events': [item.get('completed_events') for item in results],
        }
    finally:
        for session in sessions:
            session.kill()


class NativeSession:
    """Threaded reader avoids pipe deadlock; all waits are bounded."""

    def __init__(self, worker, timeout_ms):
        self.timeout = max(0.05, timeout_ms / 1000.0)
        self.proc = subprocess.Popen(
            [str(worker)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, bufsize=0,
        )
        self.queue = queue.Queue()
        self.reader = threading.Thread(target=self._reader, daemon=True)
        self.reader.start()

    def _reader(self):
        try:
            while True:
                line = self.proc.stdout.readline()
                if not line:
                    break
                self.queue.put(line)
        finally:
            self.queue.put(None)

    def write_bytes(self, payload):
        errors = []

        def write():
            try:
                self.proc.stdin.write(payload)
                self.proc.stdin.flush()
            except Exception as error:  # noqa: BLE001 - propagated below
                errors.append(error)

        thread = threading.Thread(target=write, daemon=True)
        thread.start()
        thread.join(self.timeout)
        if thread.is_alive():
            raise TimeoutError(f'native write timeout after {self.timeout * 1000} ms')
        if errors:
            raise errors[0]

    def read_line(self, timeout=None):
        try:
            item = self.queue.get(timeout=self.timeout if timeout is None else timeout)
        except queue.Empty as error:
            raise TimeoutError('native response timeout') from error
        if item is None:
            raise EOFError('native worker closed stdout')
        return item

    def close(self, timeout=None):
        with contextlib.suppress(OSError):
            self.proc.stdin.close()
        wait_timeout = self.timeout if timeout is None else timeout
        try:
            self.proc.wait(timeout=wait_timeout)
        except subprocess.TimeoutExpired as error:
            self.kill()
            raise TimeoutError('native worker exit timeout') from error
        self.reader.join(wait_timeout)
        return self.proc.returncode

    def kill(self):
        if self.proc.poll() is None:
            with contextlib.suppress(ProcessLookupError):
                self.proc.kill()
        with contextlib.suppress(subprocess.TimeoutExpired):
            self.proc.wait(timeout=2)


def canonical_event_bytes(event):
    return json.dumps(event, separators=(',', ':'), ensure_ascii=False).encode('utf-8')


def validate_native_result(value):
    if isinstance(value, int) and not isinstance(value, bool):
        return value
    if isinstance(value, list):
        return value
    raise RuntimeError(f'native value is neither integer nor array: {value!r}')


def native_direct_once(worker, events, timeout_ms):
    payload = b''.join(canonical_event_bytes(event) + b'\n' for event in events)
    start = perf_counter()
    session = NativeSession(worker, timeout_ms)
    try:
        session.write_bytes(payload)
        response_bytes = 0
        for _ in events:
            line = session.read_line()
            response_bytes += len(line)
            validate_native_result(json.loads(line.decode('utf-8')))
        returncode = session.close()
        if returncode != 0:
            raise RuntimeError(f'native worker exited {returncode}')
    finally:
        session.kill()
    wall_ms = round3((perf_counter() - start) * 1000.0)
    return {
        'wall_ms': wall_ms,
        'returncode': returncode,
        'wire': {
            'request_bytes': len(payload),
            'response_bytes': response_bytes,
            'total_bytes': len(payload) + response_bytes,
            'crossings': len(events),
            'write_chunks': 1,
            'response_lines': len(events),
            'events': len(events),
        },
    }


def measure_native_pss(worker, events, timeout_ms, instances):
    sessions = []
    try:
        payload = b''.join(canonical_event_bytes(event) + b'\n' for event in events)
        total_lines = len(events)
        for _ in range(instances):
            session = NativeSession(worker, timeout_ms)
            sessions.append(session)
            session.write_bytes(payload)
            for _ in range(total_lines):
                line = session.read_line()
                validate_native_result(json.loads(line.decode('utf-8')))
        total = 0
        process_counts = []
        for session in sessions:
            pss, breakdown = sample_tree_pss(session.proc.pid)
            total += pss
            process_counts.append(len(breakdown))
        for session in sessions:
            returncode = session.close()
            if returncode != 0:
                raise RuntimeError(f'native worker exited {returncode}')
        return {
            'total_kib': total,
            'per_instance_kib': total / instances,
            'process_counts': process_counts,
            'instances': instances,
            'completed_events': [total_lines] * instances,
        }
    finally:
        for session in sessions:
            session.kill()


def control_script(directory, name, body):
    path = Path(directory) / name
    path.write_text(f'#!{sys.executable}\n' + body, encoding='utf-8')
    path.chmod(0o755)
    return path


def run_control_suite(runtime_name, runtime_command, source, input_path, events,
                      tempdir, timeout_ms):
    missing = Path(tempdir) / 'missing-worker'
    crash_after = min(2, len(events) - 1) if len(events) > 1 else 0
    crash_worker = control_script(tempdir, 'crash_worker.py', f'''
import json
import sys
limit = {crash_after}
count = 0
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    if count >= limit:
        sys.exit(7)
    try:
        event = json.loads(raw)
    except Exception:
        event = None
    value = [] if isinstance(event, list) and event and event[0] == 2 else 0
    sys.stdout.write(json.dumps(value) + "\\n")
    sys.stdout.flush()
    count += 1
''')
    timeout_worker = control_script(tempdir, 'timeout_worker.py', '''
import sys
import time
for raw in sys.stdin:
    if raw.strip():
        time.sleep(60)
''')
    malformed_worker = control_script(tempdir, 'malformed_worker.py', '''
import sys
for raw in sys.stdin:
    if raw.strip():
        sys.stdout.write("not-json\\n")
        sys.stdout.flush()
''')
    short_timeout = min(timeout_ms, 400)
    cases = {}

    def record(name, result, expect_rc_nonzero=True):
        parsed = result['json']
        if parsed is None:
            return {
                'passed': False, 'reason': result['parse_error'] or 'no JSON',
                'stdout': result['stdout'][:500], 'stderr': result['stderr'][:500],
            }
        passed = True
        reasons = []
        if expect_rc_nonzero and result['returncode'] == 0:
            passed = False
            reasons.append('returncode was zero')
        if result['timed_out']:
            passed = False
            reasons.append('outer timeout')
        for key, expected in [
            ('ok', False), ('fallback', False), ('replay', False),
            ('replayed_events', 0),
        ]:
            if parsed.get(key) != expected:
                passed = False
                reasons.append(f'{key}={parsed.get(key)!r}, expected {expected!r}')
        return {
            'passed': passed,
            'reasons': reasons,
            'returncode': result['returncode'],
            'wall_ms': result['wall_ms'],
            'error': parsed.get('error'),
            'fallback': parsed.get('fallback'),
            'replay': parsed.get('replay'),
            'replayed_events': parsed.get('replayed_events'),
            'dispatched_events': parsed.get('dispatched_events'),
            'completed_events': parsed.get('completed_events'),
        }

    # Failure before any dispatch: no worker launch must never fall back to JS.
    result = run_host_normal(
        runtime_command, source, input_path, 'single', missing, 64, short_timeout,
        python_timeout=8.0,
    )
    item = record('missing_worker_before_dispatch', result)
    if result['json']:
        error = result['json'].get('error') or {}
        if error.get('kind') != 'spawn':
            item['passed'] = False
            item.setdefault('reasons', []).append(f"error kind {error.get('kind')!r} != 'spawn'")
        if result['json'].get('dispatched_events') != 0:
            item['passed'] = False
            item.setdefault('reasons', []).append('dispatched before spawn failure')
        if result['json'].get('completed_events') != 0:
            item['passed'] = False
            item.setdefault('reasons', []).append('completed without a worker')
    cases['fallback_before_dispatch'] = item

    # Crash after N responses: abort, do not replay the failed event, no fallback.
    for mode_name, mode in [('single', 'single'), ('batch', 'batch')]:
        result = run_host_normal(
            runtime_command, source, input_path, mode, crash_worker, 64, timeout_ms,
            python_timeout=10.0,
        )
        item = record(f'crash_{mode_name}', result)
        if result['json']:
            completed = result['json'].get('completed_events')
            dispatched = result['json'].get('dispatched_events')
            expected_completed = min(crash_after, len(events))
            if completed != expected_completed:
                item['passed'] = False
                item.setdefault('reasons', []).append(
                    f'completed_events={completed!r}, expected {expected_completed}'
                )
            if dispatched is not None and dispatched <= expected_completed:
                item['passed'] = False
                item.setdefault('reasons', []).append('failed event was not dispatched')
            error = result['json'].get('error') or {}
            if error.get('kind') not in ('worker_exit', 'worker_io', 'protocol'):
                item['passed'] = False
                item.setdefault('reasons', []).append(
                    f"unexpected crash error kind {error.get('kind')!r}"
                )
        cases[f'crash_no_replay_{mode_name}'] = item

    # Hanging worker: bounded timeout must abort and kill the child.
    result = run_host_normal(
        runtime_command, source, input_path, 'single', timeout_worker, 64,
        short_timeout, python_timeout=6.0,
    )
    item = record('timeout_worker', result)
    if result['json']:
        error = result['json'].get('error') or {}
        if error.get('kind') != 'timeout':
            item['passed'] = False
            item.setdefault('reasons', []).append(f"error kind {error.get('kind')!r} != 'timeout'")
        if result['json'].get('completed_events') != 0:
            item['passed'] = False
            item.setdefault('reasons', []).append('completed work from a hanging worker')
    if result['wall_ms'] > 6000:
        item['passed'] = False
        item.setdefault('reasons', []).append(f"wall time {result['wall_ms']} ms exceeded bound")
    cases['timeout_no_replay'] = item

    # Malformed response: protocol failure aborts without replay or fallback.
    result = run_host_normal(
        runtime_command, source, input_path, 'single', malformed_worker, 64,
        short_timeout, python_timeout=8.0,
    )
    item = record('malformed_worker', result)
    if result['json']:
        error = result['json'].get('error') or {}
        if error.get('kind') != 'protocol':
            item['passed'] = False
            item.setdefault('reasons', []).append(f"error kind {error.get('kind')!r} != 'protocol'")
        if result['json'].get('completed_events') != 0:
            item['passed'] = False
            item.setdefault('reasons', []).append('accepted malformed response')
    cases['malformed_no_replay'] = item

    return cases


def trace_equal(trace_a, trace_b):
    keys = ('display_sha256', 'callback_sha256', 'displays', 'callbacks')
    return all(trace_a.get(key) == trace_b.get(key) for key in keys)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--worker', required=True, type=Path)
    parser.add_argument('--source', required=True, type=Path)
    parser.add_argument('--input', required=True, type=Path)
    parser.add_argument('--bun', default='bun')
    parser.add_argument('--output', required=True, type=Path)
    parser.add_argument('--batch-size', type=int, default=64)
    parser.add_argument('--repeats', type=int, default=3)
    parser.add_argument('--pss-samples', type=int, default=3)
    parser.add_argument('--sample-after', type=int, default=128)
    parser.add_argument('--instances', type=int, default=3)
    parser.add_argument('--timeout-ms', type=int, default=5000)
    args = parser.parse_args()

    failures = []
    report = {
        'schema': SCHEMA,
        'config': {
            'batch_size': args.batch_size,
            'repeats': args.repeats,
            'pss_samples': args.pss_samples,
            'sample_after': args.sample_after,
            'instances': args.instances,
            'timeout_ms': args.timeout_ms,
        },
        'runtimes': {},
        'inputs': {},
        'arms': {},
        'comparisons': {},
        'pss_kib': {},
        'native_reference': {},
        'controls': {},
        'checks': {'all_passed': True, 'failures': failures},
    }
    output_path = args.output
    try:
        for path, label in [
            (args.worker, 'worker'), (args.source, 'source'), (args.input, 'input'),
        ]:
            if not path.is_file():
                raise FileNotFoundError(f'{label} not found: {path}')
        events = load_events(args.input)
        report['inputs'] = {
            'worker': str(args.worker),
            'worker_sha256': sha256_file(args.worker),
            'source': str(args.source),
            'source_sha256': sha256_file(args.source),
            'input': str(args.input),
            'input_sha256': sha256_file(args.input),
            'input_events': len(events),
        }
        node_info = probe_runtime('node', 'node')
        bun_info = probe_runtime(args.bun, 'bun')
        report['runtimes'] = {'node': node_info, 'bun': bun_info}
        if not node_info.get('available'):
            raise RuntimeError(f'node runtime unavailable: {node_info}')
        node_cmd = node_info['command']
        bun_cmd = bun_info['command'] if bun_info.get('available') else None

        runtimes = [('node', node_cmd)]
        warnings = []
        if bun_cmd:
            runtimes.append(('bun', bun_cmd))
        else:
            warnings.append(f'bun runtime unavailable: {bun_info.get("reason")}')
            report['warnings'] = warnings

        arm_specs = []
        for runtime_name, runtime_cmd in runtimes:
            arm_specs.extend([
                (f'{runtime_name}-js', runtime_name, runtime_cmd, 'js'),
                (f'{runtime_name}-retained-single', runtime_name, runtime_cmd, 'single'),
                (f'{runtime_name}-retained-batch', runtime_name, runtime_cmd, 'batch'),
            ])

        # Timing/wire/trace repeats in rotated arm order.
        arm_runs = {name: [] for name, _, _, _ in arm_specs}
        for repeat in range(args.repeats):
            shift = repeat % len(arm_specs)
            order = arm_specs[shift:] + arm_specs[:shift]
            for name, runtime_name, runtime_cmd, mode in order:
                result = run_host_normal(
                    runtime_cmd, args.source, args.input, mode, args.worker,
                    args.batch_size, args.timeout_ms,
                )
                parsed = result['json']
                if result['timed_out'] or result['returncode'] != 0 or not parsed or not parsed.get('ok'):
                    raise RuntimeError(
                        f'arm {name} failed rc={result["returncode"]} '
                        f'timeout={result["timed_out"]} json={parsed} '
                        f'parse={result["parse_error"]} stderr={result["stderr"][:500]}'
                    )
                parsed['host_wall_ms'] = result['wall_ms']
                arm_runs[name].append(parsed)

        for name, runtime_name, runtime_cmd, mode in arm_specs:
            runs = arm_runs[name]
            first = runs[0]
            for other in runs[1:]:
                if other['wire'] != first['wire']:
                    failures.append(f'{name}: non-deterministic boundary byte count')
                if not trace_equal(other['trace'], first['trace']):
                    failures.append(f'{name}: non-deterministic display/callback trace')
            timing_keys = ('load', 'init', 'process', 'shutdown', 'total')
            time_summary = {}
            for key in timing_keys:
                values = [run['timing_ms'][key] for run in runs]
                time_summary[key] = {
                    'samples': values,
                    'median': round3(median(values)),
                }
            walls = [run['host_wall_ms'] for run in runs]
            time_summary['host_wall'] = {
                'samples': walls,
                'median': round3(median(walls)),
            }
            report['arms'][name] = {
                'runtime': runtime_name,
                'mode': mode,
                'events': first['events'],
                'batch_size': first['batch_size'],
                'wire': first['wire'],
                'timing_ms': time_summary,
                'trace': first['trace'],
                'fallback': first['fallback'],
                'replay': first['replay'],
            }

        # Exact display/callback equality pairs.
        pairs = {}
        for runtime_name, _ in runtimes:
            base = f'{runtime_name}-js'
            single = f'{runtime_name}-retained-single'
            batch = f'{runtime_name}-retained-batch'
            for label, left, right in [
                (f'{base}=={single}', base, single),
                (f'{base}=={batch}', base, batch),
                (f'{single}=={batch}', single, batch),
            ]:
                left_trace = report['arms'][left]['trace']
                right_trace = report['arms'][right]['trace']
                equal = trace_equal(left_trace, right_trace)
                pairs[label] = {
                    'equal': equal,
                    'display_equal': left_trace['display_sha256'] == right_trace['display_sha256'],
                    'callback_equal': left_trace['callback_sha256'] == right_trace['callback_sha256'],
                    'display_sha256': left_trace['display_sha256'],
                    'callback_sha256': left_trace['callback_sha256'],
                }
                if not equal:
                    failures.append(f'trace mismatch: {label}')
        if 'bun' in report['runtimes'] and report['runtimes']['bun'].get('available'):
            for suffix in ('js', 'retained-single', 'retained-batch'):
                left = f'node-{suffix}'
                right = f'bun-{suffix}'
                equal = trace_equal(report['arms'][left]['trace'], report['arms'][right]['trace'])
                pairs[f'{left}=={right}'] = {
                    'equal': equal,
                    'display_equal': report['arms'][left]['trace']['display_sha256'] == report['arms'][right]['trace']['display_sha256'],
                    'callback_equal': report['arms'][left]['trace']['callback_sha256'] == report['arms'][right]['trace']['callback_sha256'],
                }
                if not equal:
                    failures.append(f'cross-runtime trace mismatch: {left}=={right}')
        report['comparisons']['display_callback'] = pairs

        # Boundary/crossing comparisons.
        crossing_report = {}
        for runtime_name, _ in runtimes:
            single = report['arms'][f'{runtime_name}-retained-single']['wire']
            batch = report['arms'][f'{runtime_name}-retained-batch']['wire']
            expected_batch_crossings = (
                (len(events) + args.batch_size - 1) // args.batch_size if events else 0
            )
            item = {
                'single_crossings': single['crossings'],
                'batch_crossings': batch['crossings'],
                'expected_single_crossings': len(events),
                'expected_batch_crossings': expected_batch_crossings,
                'crossing_reduction': (
                    round(single['crossings'] / batch['crossings'], 3)
                    if batch['crossings'] else None
                ),
                'single_total_bytes': single['total_bytes'],
                'batch_total_bytes': batch['total_bytes'],
                'bytes_equal': single['total_bytes'] == batch['total_bytes'],
                'single_bytes_per_event': single['bytes_per_event'],
                'batch_bytes_per_event': batch['bytes_per_event'],
            }
            if single['crossings'] != len(events):
                failures.append(f'{runtime_name}: single crossings mismatch')
            if batch['crossings'] != expected_batch_crossings:
                failures.append(f'{runtime_name}: batch crossings mismatch')
            crossing_report[runtime_name] = item
        report['comparisons']['crossings'] = crossing_report

        # Native direct reference timing/wire.
        native_runs = []
        for _ in range(args.repeats):
            native_runs.append(native_direct_once(args.worker, events, args.timeout_ms))
        native_walls = [item['wall_ms'] for item in native_runs]
        native_wire = native_runs[0]['wire']
        report['native_reference'] = {
            'events': len(events),
            'wall_ms': {'samples': native_walls, 'median': round3(median(native_walls))},
            'wire': {
                **native_wire,
                'bytes_per_event': (
                    round3(native_wire['total_bytes'] / len(events)) if events else 0
                ),
            },
        }

        # PSS: aggregate process tree (child included) for one and three live sessions.
        sample_count = min(args.sample_after, len(events))
        sample_events = events[:sample_count]
        pss_report = {}
        pss_arm_defs = []
        for runtime_name, runtime_cmd in runtimes:
            for suffix, mode in [('js', 'js'), ('retained-single', 'single'), ('retained-batch', 'batch')]:
                pss_arm_defs.append((
                    f'{runtime_name}-{suffix}', runtime_name, runtime_cmd, mode,
                ))
        for name, runtime_name, runtime_cmd, mode in pss_arm_defs:
            single_samples = []
            triple_samples = []
            single_process_counts = []
            triple_process_counts = []
            for _ in range(args.pss_samples):
                item = measure_host_pss(
                    runtime_cmd, args.source, args.input, mode, args.worker,
                    args.batch_size, args.timeout_ms, sample_count, 1,
                )
                single_samples.append(item['total_kib'])
                single_process_counts.append(item['process_counts'][0])
                item3 = measure_host_pss(
                    runtime_cmd, args.source, args.input, mode, args.worker,
                    args.batch_size, args.timeout_ms, sample_count, args.instances,
                )
                triple_samples.append(item3['total_kib'])
                triple_process_counts.append(sum(item3['process_counts']))
            pss_report[name] = {
                'completed_events_per_instance': sample_count,
                'single': {
                    'samples': single_samples,
                    'median': round3(median(single_samples)),
                    'process_count': single_process_counts[-1],
                    'includes_child': single_process_counts[-1] >= 2 if mode != 'js' else None,
                },
                'multi_instance': {
                    'instances': args.instances,
                    'samples': triple_samples,
                    'median_total': round3(median(triple_samples)),
                    'median_per_instance': round3(median(triple_samples) / args.instances),
                    'process_count': triple_process_counts[-1],
                    'includes_child': triple_process_counts[-1] >= 2 * args.instances if mode != 'js' else None,
                },
            }
            if mode != 'js' and single_process_counts[-1] < 2:
                failures.append(f'{name}: PSS tree did not include native child')
            if mode != 'js' and triple_process_counts[-1] < 2 * args.instances:
                failures.append(f'{name}: multi-instance PSS tree did not include children')
        native_single = []
        native_triple = []
        native_single_proc_counts = []
        native_triple_proc_counts = []
        for _ in range(args.pss_samples):
            item = measure_native_pss(
                args.worker, sample_events, args.timeout_ms, 1,
            )
            native_single.append(item['total_kib'])
            native_single_proc_counts.append(item['process_counts'][0])
            item3 = measure_native_pss(
                args.worker, sample_events, args.timeout_ms, args.instances,
            )
            native_triple.append(item3['total_kib'])
            native_triple_proc_counts.append(sum(item3['process_counts']))
        pss_report['native-direct'] = {
            'completed_events_per_instance': sample_count,
            'single': {
                'samples': native_single,
                'median': round3(median(native_single)),
                'process_count': native_single_proc_counts[-1],
                'includes_child': None,
            },
            'multi_instance': {
                'instances': args.instances,
                'samples': native_triple,
                'median_total': round3(median(native_triple)),
                'median_per_instance': round3(median(native_triple) / args.instances),
                'process_count': native_triple_proc_counts[-1],
                'includes_child': None,
            },
        }
        report['pss_kib'] = pss_report

        # Failure controls: no fallback before dispatch, abort without replay.
        controls = {}
        temp_root = '/tmp/opencode' if Path('/tmp/opencode').is_dir() else None
        with tempfile.TemporaryDirectory(prefix='mixed-controls-', dir=temp_root) as tempdir:
            for runtime_name, runtime_cmd in runtimes:
                controls[runtime_name] = run_control_suite(
                    runtime_name, runtime_cmd, args.source, args.input, events,
                    tempdir, args.timeout_ms,
                )
                for case_name, case_result in controls[runtime_name].items():
                    if not case_result.get('passed'):
                        failures.append(f'{runtime_name} control failed: {case_name}')
        report['controls'] = controls
        report['checks']['all_passed'] = not failures
        report['checks']['failures'] = failures
        report['summary'] = {
            'exact_display_callback_equal': all(
                item['equal'] for item in report['comparisons']['display_callback'].values()
            ),
            'fallback_before_dispatch_disabled': all(
                controls[rt]['fallback_before_dispatch']['passed']
                for rt in controls
            ),
            'abort_no_replay_after_failure': all(
                controls[rt][case]['passed']
                for rt in controls
                for case in controls[rt]
                if case.startswith(('crash_', 'timeout_', 'malformed_'))
            ),
            'pss_includes_child_for_retained': all(
                item['single']['includes_child'] is not False
                and item['multi_instance']['includes_child'] is not False
                for name, item in pss_report.items() if 'retained' in name
            ),
            'multi_instance_count': args.instances,
        }
    except (OSError, ValueError, TypeError, RuntimeError, EOFError, AssertionError, subprocess.SubprocessError) as error:
        failures.append(f'fatal: {type(error).__name__}: {error}')
        report['checks']['all_passed'] = False
        report['checks']['failures'] = failures
        report['summary'] = {'fatal': f'{type(error).__name__}: {error}'}

    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(json.dumps(report, indent=2, sort_keys=True) + '\n', encoding='utf-8')
    print(json.dumps({
        'output': str(output_path),
        'all_passed': report['checks']['all_passed'],
        'failures': failures,
    }, indent=2))
    return 0 if report['checks']['all_passed'] else 1


if __name__ == '__main__':
    sys.exit(main())
