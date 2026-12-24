"""Compare identical interactive transport on warm processes with continuous state."""

import json
import selectors
import subprocess
from pathlib import Path
from statistics import median
from tempfile import TemporaryDirectory
from time import perf_counter_ns

import pilot as p
from shared import APPS, OUT, ROOT
from specialized import save

HOST = """import readline from 'node:readline';
readline.createInterface({input:process.stdin}).on('line',line=>{
  process.stdout.write(JSON.stringify(step(...JSON.parse(line)))+'\\n');
});
"""


def exchange(proc, data):
    start = perf_counter_ns()
    proc.stdin.write(data)
    proc.stdin.flush()
    output = bytearray()
    count = data.count(b'\n')
    with selectors.DefaultSelector() as selector:
        selector.register(proc.stdout, selectors.EVENT_READ)
        while output.count(b'\n') < count:
            if not selector.select(timeout=5):
                raise TimeoutError('worker')
            chunk = proc.stdout.read1(8192)
            if not chunk:
                raise AssertionError('early exit')
            output.extend(chunk)
    return p.elapsed(start), bytes(output)


def main():
    report = json.loads((OUT / 'report.json').read_text())
    trials = {}
    with TemporaryDirectory(dir=ROOT) as temp:
        for name, item in report['local_catalog'].items():
            binary = ROOT / name
            source = (APPS / f'{name}.js').read_bytes()
            if (p.digest(binary.read_bytes()) != item['pins']['main']
                    or p.digest(source) != report[name]['plain']['source']):
                raise AssertionError('fixture drift')
            host = Path(temp) / 'live.mjs'
            host.write_bytes(source + b'\n' + HOST.encode())
            samples = {'node': [], 'native': []}
            trace = bytearray()
            with (subprocess.Popen(['node', host], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as js,
                  subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as worker):
                try:
                    for index in range(25):
                        payload = ''.join(f'[{(i+index)%5},{i%3}]\n' for i in range(256)).encode()
                        commands = [('node', js), ('native', worker)]
                        outputs = {}
                        for arm, proc in commands[::(-1 if index % 2 else 1)]:
                            ms, outputs[arm] = exchange(proc, payload)
                            if index:
                                samples[arm].append(ms)
                        p.check(name, outputs['native'], outputs['node'])
                        trace.extend(outputs['node'])
                    for proc in (js, worker):
                        if proc.communicate(timeout=5)[0] or proc.returncode:
                            raise AssertionError('unclean exit')
                finally:
                    for proc in (js, worker):
                        if proc.poll() is None:
                            proc.kill()
            times = {arm: median(values) for arm, values in samples.items()}
            trials[name] = {'median_ms': times, 'runs_ms': samples, 'stdout': p.digest(trace)}
            print(name, times)
    save(OUT / 'warm.json', {'operations_per_block': 256, 'warmup_blocks': 1, 'measured_blocks': 24, 'trials': trials})


if __name__ == '__main__':
    main()
