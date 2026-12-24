"""Compare DOM and callback traces with JS-owned rendering and bounded native batches."""

import json
import selectors
import subprocess
from time import perf_counter_ns

import pilot as p
from collection_check import APPS, OUT, ROOT
from playwright.sync_api import sync_playwright
from specialized import save

RENDER = '''async ({payload, size, mode}) => {
    const events = JSON.parse(payload);
    const list = document.querySelector('ol');
    const count = document.querySelector('output');
    const number = new Intl.NumberFormat('en-US');
    const callbacks = [], views = [];
    function publish(value) {
        callbacks.push(value);
        if (!Array.isArray(value)) { count.value = String(value); return; }
        list.replaceChildren(...value.map(([id, score, tags]) => {
            const item = document.createElement('li');
            item.dataset.id = String(id);
            item.textContent = `${number.format(score)} · ${tags} tags`;
            return item;
        }));
        views.push([count.value, list.innerHTML]);
    }
    for (let at = 0; at < events.length; at += size) {
        const batch = events.slice(at, at+size);
        let replies;
        if (mode === 'packed') {
            const raw = await nativeEvents(batch.map(e=>JSON.stringify(e)).join('\\n')+'\\n');
            replies = raw.trimEnd().split('\\n').map(line=>JSON.parse(line));
        } else {
            replies = mode === 'native' ? await nativeEvents(batch) : batch.map(step);
        }
        if (batch.length !== replies.length) throw new Error('missing reply');
        replies.forEach(publish);
    }
    return JSON.stringify({callbacks, views});
}'''


def run(browser, name, events, mode, size):
    context = browser.new_context(offline=True)
    page = context.new_page()
    page.set_content('<output></output><ol></ol>')
    page.add_script_tag(content=(APPS / f'{name}.js').read_text())
    calls = 0
    process = None

    def send(batch):
        nonlocal calls
        calls += 1
        packed = isinstance(batch, str)
        count = batch.count('\n') if packed else len(batch)
        if not process or not 1 <= count <= 64:
            raise AssertionError('dispatch')
        process.stdin.write(batch.encode() if packed else b''.join(json.dumps(row).encode() + b'\n' for row in batch))
        process.stdin.flush()
        output = bytearray()
        with selectors.DefaultSelector() as selector:
            selector.register(process.stdout, selectors.EVENT_READ)
            while output.count(b'\n') < count:
                if not selector.select(5):
                    raise TimeoutError('native batch')
                chunk = process.stdout.read1(8192)
                if not chunk:
                    raise AssertionError('early exit')
                output.extend(chunk)
        return output.decode() if packed else [json.loads(line) for line in output.splitlines()]

    try:
        page.expose_function('nativeEvents', send)
        start = perf_counter_ns()
        if mode != 'local':
            process = subprocess.Popen([ROOT / name / 'worker'], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        trace = json.loads(page.evaluate(RENDER, {'payload': json.dumps(events), 'mode': mode, 'size': size}))
        elapsed = p.elapsed(start)
        if process and (process.communicate(timeout=5)[0] or process.returncode):
            raise AssertionError('worker exit')
        if len(trace['callbacks']) != len(events) or calls != ((len(events)+size-1)//size if process else 0):
            raise AssertionError('callback or crossing count')
        return {'ms': elapsed, 'crossings': calls, 'views': len(trace['views']), 'callbacks': len(trace['callbacks']),
                'sha256': p.digest(json.dumps(trace, sort_keys=True).encode())}
    finally:
        if process and process.poll() is None:
            process.kill()
            process.wait()
        context.close()


def main():
    results = {}
    report = json.loads((OUT / 'report.json').read_bytes())
    with sync_playwright() as pw:
        for engine in ['firefox', 'chromium']:
            results[engine] = {}
            for name in ['queue', 'products']:
                modes = {}
                for label, mode, size in [('local','local',64),('batch16','native',16),('batch64','native',64),
                                          ('packed64','packed',64)]:
                    raw = (ROOT / name / 'events.jsonl').read_bytes()
                    if (p.digest(raw) != report[name]['traces'][0]['input']
                            or p.digest((ROOT / name / 'worker').read_bytes()) != report[name]['local']['pins']['main']):
                        raise AssertionError('artifact drift')
                    events = [json.loads(line) for line in raw.splitlines()]
                    browser = getattr(pw, engine).launch()
                    try:
                        results[engine]['version'] = browser.version
                        modes[label] = run(browser, name, events, mode, size)
                    finally:
                        browser.close()
                if len({entry['sha256'] for entry in modes.values()}) != 1:
                    raise AssertionError('DOM or callback drift')
                results[engine][name] = modes
    save(OUT / 'browser.json', results)
    print(results)


if __name__ == '__main__':
    main()
