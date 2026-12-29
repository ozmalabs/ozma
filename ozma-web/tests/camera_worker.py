# SPDX-License-Identifier: AGPL-3.0-only
"""Run with python3 ozma-web/tests/camera_worker.py (Playwright Chromium)."""

import os
from pathlib import Path

from playwright.sync_api import sync_playwright


def test_camera_worker():
    source = Path(__file__).resolve().parents[1] / 'src' / 'camera_worker.js'
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(executable_path=os.getenv('CHROMIUM_EXECUTABLE'))
        page = browser.new_page()
        page.route('http://localhost/', lambda route: route.fulfill(
            body='<html></html>', content_type='text/html'))
        page.route('http://localhost/camera_worker.js', lambda route: route.fulfill(
            path=source, content_type='text/javascript'))
        page.goto('http://localhost/')
        page.evaluate('''async () => {
            const {startCameraWorker, cameraCadence} = await import('/camera_worker.js');
            const check = (ok, message) => { if (!ok) throw Error(message); };
            const cadence = cameraCadence();
            const ticks = (n, backlog = 0) => Array.from({length:n},
                () => cadence.defer(backlog, false, false)).filter(Boolean).length;
            globalThis.ozmaMediaPressure = 2;
            check(!ticks(30, 2) && globalThis.ozmaCameraCadenceDeferrals === undefined,
                'pressure ignored by default');
            globalThis.ozmaAdaptiveCadence = true;
            check(ticks(30) === 20, 'high pressure');
            check(!cadence.defer(2, false, true), 'keyframe bypass');
            check(!cadence.defer(2, true, false), 'hard drops counted separately');
            check(globalThis.ozmaCameraCadenceDeferrals === 20, 'only deliberate skips');
            globalThis.ozmaMediaPressure = 0;
            check(ticks(27) === 18, 'no immediate recovery');
            ticks(3);
            check(ticks(28) === 14, 'one step recovery');
            ticks(2);
            check(!ticks(30), 'full recovery');
            globalThis.ozmaMediaPressure = '2';
            check(!ticks(6), 'invalid pressure ignored');
            check(ticks(30, 1) === 15, 'local backlog');
            globalThis.ozmaMediaPressure = 1;
            check(ticks(30) === 15, 'moderate pressure');
            globalThis.ozmaAdaptiveCadence = false;
            check(!ticks(6, 2), 'disable immediately');
            const config = {codec:'avc1.42E01E', width:320, height:180, bitrate:500000,
                framerate:30, latencyMode:'realtime', avc:{format:'annexb'}};
            const chunks = [], errors = [];
            const init = {output: c => chunks.push(c), error: e => errors.push(e)};
            check(await startCameraWorker(config, init) === null, 'opt-in required');
            globalThis.ozmaWorkerCamera = true;
            globalThis.VideoEncoder = undefined; // Only the Worker can encode.
            const worker = await startCameraWorker(config, init);
            const canvas = new OffscreenCanvas(320, 180);
            canvas.getContext('2d').fillRect(0, 0, 80, 80);
            function submit(timestamp, key) {
                const frame = new VideoFrame(canvas, {timestamp});
                worker.submit(frame, key);
                check(frame.codedWidth === 0, 'frame ownership transferred');
                frame.close();
            }
            submit(0, true);
            submit(33333, false);
            check(worker.full(), 'two-frame bound');
            await worker.reconfigure({...config, width:160, height:90});
            check(!worker.full() && chunks.length === 2, 'drain before resize');
            globalThis.ozmaAdaptiveCadence = true;
            globalThis.ozmaMediaPressure = 0;
            let now = 0;
            performance.now = () => now;
            submit(66666, true);
            now = 40;
            check(worker.delayLevel() === 1, 'pending worker delay');
            now = 80;
            await worker.reconfigure(config);
            check(ticks(3, worker.delayLevel()) === 2, 'completed worker delay');
            check(worker.delayLevel() === 0, 'delay sample consumed');
            delete performance.now;
            check(chunks.length === 3 && chunks[2].type === 'key', 'restart keyframe');
            for (const [i, chunk] of chunks.entries()) {
                const bytes = new Uint8Array(chunk.byteLength);
                chunk.copyTo(bytes);
                check(chunk.timestamp === i * 33333, 'output order');
                check(bytes[0] === 0 && bytes[1] === 0 &&
                    (bytes[2] === 1 || (bytes[2] === 0 && bytes[3] === 1)), 'Annex B');
            }
            check(globalThis.ozmaWorkerCameraActive, 'activation');
            const pending = worker.reconfigure(config);
            worker.stop();
            worker.stop();
            check(await pending.then(() => false, () => true), 'cancel resize');
            check(!globalThis.ozmaWorkerCameraActive && !errors.length, 'clean shutdown');
        }''')
        browser.close()


if __name__ == '__main__':
    test_camera_worker()
