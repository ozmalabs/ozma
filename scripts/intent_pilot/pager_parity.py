"""Differential test of the owned pager across a resident Rust process and JS."""

import argparse
import json
import random
import subprocess
from hashlib import sha256
from pathlib import Path
from statistics import median
from time import perf_counter_ns

from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent
RUN = '''commands => {
    const root = document.createElement('div');
    document.body.append(root);
    let calls = [];
    const pager = window.OzmaPager.create(root, page => calls.push(page));
    const nav = root.firstElementChild;
    const [prev, status, next] = nav.children;
    return commands.map(cmd => {
        calls = [];
        if (cmd.action === 'render') pager.render(cmd.page,cmd.total);
        else (cmd.action === 'next' ? next : prev).click();
        if (calls.length > 1) throw Error('duplicate callback');
        return {mode:'native',page:+nav.dataset.page,total:+nav.dataset.total,
            status:status.textContent,prev_disabled:prev.disabled,next_disabled:next.disabled,
            callback:calls[0] ?? null};
    });
}'''


def handoff(page, snapshot):
    """Recreate the last confirmed state, never the input that triggered fallback."""
    result = page.evaluate('''snapshot => {
        const root = document.createElement('div');
        document.body.replaceChildren(root);
        const calls = [];
        const pager = window.OzmaPager.create(root, x => calls.push(x));
        pager.render(snapshot.page, snapshot.total);
        window.handoffCalls = calls;
        return {status:root.querySelector('[role=status]').textContent, calls};
    }''', snapshot)
    if result != {'status': snapshot['status'], 'calls': []}:
        raise AssertionError('handoff replayed input or lost the page')
    page.get_by_role('button', name='Next').press('Enter')
    if page.evaluate('window.handoffCalls') != [snapshot['page'] + 1]:
        raise AssertionError('new input after handoff did not fire exactly once')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--chrome', required=True)
    parser.add_argument('--esbuild', required=True)
    args = parser.parse_args()
    rng = random.Random(811)
    commands = []
    for i in range(512):
        if i % 8 == 0:
            commands.append({'action': 'render', 'page': rng.randint(-3, 15), 'total': rng.randint(0, 12)})
        else:
            commands.append({'action': rng.choice(['next', 'prev'])})
    commands.extend([{'action': 'render', 'page': 1, 'total': 3}, {'action': 'next'}])
    script = HERE / 'components/pager.js'
    built = subprocess.check_output([args.esbuild, script, '--minify', '--bundle', '--format=iife'], text=True)
    binary = HERE / 'view/target/release/pager'
    timings = []
    states = []
    pss = {}
    with subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
        try:
            for cmd in [*commands, {'action': 'disable'}, {'action': 'next'}]:
                request = json.dumps(cmd) + '\n'
                start = perf_counter_ns()
                proc.stdin.write(request)
                proc.stdin.flush()
                line = proc.stdout.readline()
                timings.append((perf_counter_ns() - start) / 1000)
                states.append(json.loads(line))
                if len(states) in (10, len(commands)):
                    rollup = Path(f'/proc/{proc.pid}/smaps_rollup')
                    if rollup.exists():
                        pss[str(len(states))] = next(int(row.split()[1]) for row in
                                                    rollup.read_text().splitlines() if row.startswith('Pss:'))
        finally:
            proc.stdin.close()
            proc.wait(timeout=5)
    if proc.returncode or states[-2:] != [{'mode': 'engine'}] * 2:
        raise AssertionError('fallback failure')
    results = {}
    with sync_playwright() as pw:
        for name, browser in [('firefox', pw.firefox), ('chromium', pw.chromium)]:
            client = browser.launch(**({'executable_path': args.chrome} if name == 'chromium' else {}))
            try:
                for source in (script.read_text(), built):
                    page = client.new_page()
                    page.add_script_tag(content=source)
                    if page.evaluate(RUN, commands) != states[:-2]:
                        raise AssertionError(f'{name}: native mismatch')
                    handoff(page, states[-3])
                    page.close()
                results[name] = client.version
            finally:
                client.close()
    samples = sorted(timings[10:-2])
    print(json.dumps({'engines': results, 'commands_per_build': len(commands), 'builds': 2,
                      'source_sha256': sha256(script.read_bytes()).hexdigest(),
                      'optimized_sha256': sha256(built.encode()).hexdigest(),
                      'binary_sha256': sha256(binary.read_bytes()).hexdigest(),
                      'rust_process_pss_kib_by_command': pss,
                      'callback_count': sum(x['callback'] is not None for x in states[:-2]),
                      'disable_sticky': True, 'handoff_no_replay': True,
                      'rust_stdio_us': {'median': median(samples),
                      'p95': samples[(95*len(samples)-1)//100], 'warmup': 10}}, indent=2))


if __name__ == '__main__':
    main()
