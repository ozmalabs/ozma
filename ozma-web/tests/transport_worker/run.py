"""Run with Playwright Python, OZMA_CHROMIUM and offline Cargo cache."""
import asyncio
import json
import os
from pathlib import Path
import secrets
import subprocess

from playwright.async_api import async_playwright

HERE = Path(__file__).resolve().parent
TARGET = Path('/tmp/opencode/ov-cb-target')
OUTPUT = Path('/tmp/opencode/ov-cb.json')
PAGE = '''args => new Promise((resolve, reject) => {
  const worker = new Worker(URL.createObjectURL(new Blob([args.source], {type:'text/javascript'})));
  const stalls = [];
  function stall(ms) {
    const start = Date.now(), end = performance.now() + ms;
    while (performance.now() < end) {}
    stalls.push([start, Date.now()]);
  }
  worker.onerror = e => reject(Error(e.message));
  worker.onmessage = ({data}) => {
    if (data.error) return reject(Error(data.error));
    if (data.started) {
      setTimeout(() => stall(850), 250);
      setTimeout(() => stall(1000), 1950);
    } else {
      worker.terminate();
      resolve({...data, stalls});
    }
  };
  worker.postMessage({url:args.url, pin:args.pin});
})'''


def verify(result, log):
    lines = log.splitlines()
    assert lines[:2] == ['denied', 'accepted'] and lines[-1] == 'replay_denied', lines[:2]
    result.update(invalid_denied=True, revoked_token_denied=True)
    revoke, = [int(line.split()[1]) for line in lines if line.startswith('revoke ')]
    result['server_revoke'] = revoke
    result['revoke_latency_ms'] = result['stopped'] - revoke
    stalls = result['stalls']
    assert len(stalls) == 2 and stalls[1][0] <= revoke <= result['stopped'] < stalls[1][1]
    for i, lane in enumerate(result['lanes']):
        lane['media'] = ['audio', 'video'][i]
        packets = [line.split() for line in lines if line.startswith(('receipt ', 'discard '))]
        received = [(int(t), int(seq)) for state, t, k, seq in packets
                    if int(k) == i and state == 'receipt']
        discarded = [int(t) for state, t, k, seq in packets if int(k) == i and state == 'discard']
        ids = {seq for _, seq in received}
        assert len(ids) == len(received) and min(ids) > 12 - lane['cap'] and max(ids) <= lane['generated']
        lane['received'] = len(ids)
        lane['server_discarded'] = len(discarded)
        lane['unobserved'] = lane['written'] - len(ids) - len(discarded)
        lane['during_stalls'] = [sum(a <= t < b for t, _ in received) for a, b in stalls]
        assert min(lane['during_stalls']) >= 10 and lane['unobserved'] >= 0
        assert lane['peak'] == lane['cap'] and lane['overflow'] > 0
        assert lane['written'] == lane['submitted'] == result['before'][i] and lane['blocked'] > 0
        assert lane['generated'] == lane['written'] + lane['overflow'] + lane['cancelled']
        assert all(t <= revoke for t, _ in received) and all(t <= result['stopped'] + 50 for t in discarded)
    result.update(passed=True, payload='synthetic audio/video datagrams', transport='dedicated Worker WebTransport')
    text = json.dumps(result, indent=2)
    OUTPUT.write_text(text + '\n')
    print(text)


async def main():
    subprocess.run(['cargo', 'build', '--offline', '--target-dir', TARGET], cwd=HERE, check=True)
    token = secrets.token_hex(32)
    proc = await asyncio.create_subprocess_exec(TARGET / 'debug/worker-loopback',
        env={**os.environ, 'FIXTURE_TOKEN': token}, stdout=asyncio.subprocess.PIPE)
    try:
        address, pin = (await proc.stdout.readline()).decode().split(maxsplit=1)
        async with async_playwright() as pw:
            browser = await pw.chromium.launch(executable_path=os.environ['OZMA_CHROMIUM'], args=['--disable-gpu'])
            page = await browser.new_page()
            await page.context.grant_permissions(['local-network-access'], origin='http://127.0.0.1')
            await page.route('http://127.0.0.1/', lambda route: route.fulfill(
                body='<!doctype html>', content_type='text/html'))
            await page.goto('http://127.0.0.1/')
            result = await asyncio.wait_for(page.evaluate(PAGE, {
                'source': (HERE / 'worker.js').read_text(), 'pin': json.loads(pin),
                'url': f'https://{address}/media/{token}',
            }), 15)
            result['chromium'] = browser.version
            await browser.close()
        log, _ = await asyncio.wait_for(proc.communicate(), 3)
        assert proc.returncode == 0
        verify(result, log.decode())
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.wait()


if __name__ == '__main__':
    asyncio.run(main())
