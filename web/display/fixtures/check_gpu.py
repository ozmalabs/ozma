"""Offline WebGL2 PQ code checks using Playwright Chromium's SwiftShader."""
import os
from pathlib import Path
import sys
import struct
import subprocess
import io
import wave

from playwright.sync_api import sync_playwright

DISPLAY = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(DISPLAY.parents[1]))
from controller.picture_mix import compose
from controller.picture_policy import plan


def cases():
    ramp = [[(i, 1023 - i, i // 4) for i in range(1024)]]
    yield 'PQ ramp', [{'format': 'hdr10', 'pixels': ramp}], 203, 10000
    ui = {'format': 'sdr', 'pixels': [[(255, 255, 255), (255, 0, 0), (0, 255, 0),
                                      (0, 0, 255), (10, 11, 128), (0, 0, 0)]]}
    yield 'SDR primaries', [ui], 203, 1000
    video = {'format': 'hdr10', 'pixels': [
        [(0, 0, 0), (520, 520, 520), (900, 150, 600), (1023, 1023, 1023)],
        [(5, 8, 19), (810, 200, 0), (350, 440, 120, 512), (600, 700, 800)],
        [(1023, 0, 0), (0, 0, 0), (1023, 1023, 1023), (256, 257, 258)],
    ]}
    overlay = {'format': 'sdr', 'x': 1, 'y': 1, 'opacity': 0.8, 'pixels': [
        [(255, 128, 20, 128), (255, 255, 255, 0), (0, 255, 255)],
        [(255, 255, 255), (0, 0, 0), (1, 10, 11, 64)],
    ]}
    yield 'offset overlay', [video, overlay], 203, 1000
    yield 'alternate white and peak', [video, overlay], 80, 400
    yield 'clip after blending', [video, overlay, {
        'format': 'hdr10', 'opacity': 0.95, 'x': 2, 'y': 2, 'pixels': [[(0, 0, 0)]]
    }], 100, 600


def check(page):
    renderer = page.evaluate('''() => {
        const gl = new OffscreenCanvas(1, 1).getContext('webgl2');
        const ext = gl.getExtension('WEBGL_debug_renderer_info');
        return gl.getParameter(ext.UNMASKED_RENDERER_WEBGL);
    }''')
    if 'SwiftShader' not in renderer:
        raise RuntimeError(f'Expected software GL, got {renderer}')
    print(renderer)
    page.evaluate('''async source => {
        const url = URL.createObjectURL(new Blob([source], {type: 'text/javascript'}));
        const module = await import(url);
        window.composePQ = module.composePQ;
        window.composePicturePlan = module.composePicturePlan;
        window.createPicturePipeline = module.createPicturePipeline;
        window.createPQPipeline = module.createPQPipeline;
        window.schedulePictureFrames = module.schedulePictureFrames;
        window.scheduleVideoFrames = module.scheduleVideoFrames;
        URL.revokeObjectURL(url);
    }''', (DISPLAY / 'picture-gpu.js').read_text())
    check_decoder(page)
    for name, layers, white, peak in cases():
        options = dict(sdr_white_nits=white, peak_nits=peak)
        expected = compose(layers, output='hdr10', **options)
        if len(layers) > 1:
            route = plan({'dynamic_range':'hdr10'}, dict(options, owns_pixels=True, tone_mapped=False,
                         linear_compositor=True, layer_formats=['sdr'], bits_per_channel=10,
                         pq_output=True, bt2020=True, hdr_signalling=True))
            actual = page.evaluate('args => composePicturePlan(...args)', [route, layers])
            if name == 'offset overlay':
                check_stream(page, route, layers, options)
            route['output']['composition']['output'] = 'sdr'
            assert page.evaluate('''args => {
                try { composePicturePlan(...args); return false; }
                catch (error) { return error instanceof RangeError; }
            }''', [route, layers])
        else:
            actual = page.evaluate('args => composePQ(...args)', [layers, options])
        worst = 0
        for y, (row, reference) in enumerate(zip(actual, expected, strict=True)):
            for x, (rgb, target) in enumerate(zip(row, reference, strict=True)):
                for code, wanted in zip(rgb, target, strict=True):
                    # Shader highp pow and Python doubles may round differently.
                    if type(code) is not int or not 0 <= code <= 1023 or abs(code - wanted) > 1:
                        raise AssertionError(f'{name} at {x},{y}: {rgb} vs {target}')
                    worst = max(worst, abs(code - wanted))
        print(f'{name}: max PQ code error {worst}')
        preview = page.evaluate('''([layers, options]) => {
            const canvas = document.createElement('canvas');
            const pipeline = createPQPipeline(layers, options, canvas);
            const {gl, width, height} = pipeline.render();
            const data = new Uint8Array(width * height * 4);
            gl.readPixels(0, 0, width, height, gl.RGBA, gl.UNSIGNED_BYTE, data);
            pipeline.dispose();
            return Array.from({length:height}, (_, y) => Array.from({length:width}, (_, x) => {
                const i = 4 * ((height - y - 1) * width + x);
                return Array.from(data.subarray(i, i + 3));
            }));
        }''', [layers, options])
        reference = compose(layers, output='sdr', tone_map='shoulder', **options)
        error = max(abs(a-b) for row, ref in zip(preview, reference, strict=True)
                    for rgb, target in zip(row, ref, strict=True) for a, b in zip(rgb, target, strict=True))
        assert error <= 1, (name, error)
        print(f'{name}: max SDR preview code error {error}')


def check_decoder(page):
    width, height = 64, 32
    size = width * height
    patches = [(573, 512, 512), (724, 512, 512), (500, 600, 400)]
    raw = b''.join(struct.pack('<H', value) * count for patch in patches
                   for value, count in zip(patch, (size, size//4, size//4)))
    ivf = subprocess.check_output([
        'ffmpeg', '-v', 'error', '-f', 'rawvideo', '-pix_fmt', 'yuv420p10le', '-s', '64x32',
        '-i', 'pipe:0', '-color_primaries', 'bt2020', '-color_trc', 'smpte2084', '-colorspace', 'bt2020nc',
        '-color_range', 'tv', '-c:v', 'libaom-av1', '-threads', '1', '-cpu-used', '8', '-g', '1',
        '-crf', '0', '-f', 'ivf', 'pipe:1'], input=raw)
    packets = []
    offset = 32
    while offset < len(ivf):
        length = struct.unpack_from('<I', ivf, offset)[0]
        packets.append(list(ivf[offset+12:offset+12+length]))
        offset += length + 12
    assert len(packets) == len(patches)
    route = plan({'dynamic_range':'hdr10'}, dict(owns_pixels=True, tone_mapped=False,
                 linear_compositor=True, layer_formats=['sdr'], bits_per_channel=10,
                 pq_output=True, bt2020=True, hdr_signalling=True))
    result = page.evaluate('''async ([plan, packets]) => {
        const pipeline = createPicturePipeline(plan, [
            {format:'hdr10', video:'I420P10', width:64, height:32},
            {format:'sdr', pixels:[[[255,255,255]]]}
        ]);
        let failure;
        const frames = [];
        const decoder = new VideoDecoder({output: frame => frames.push(frame), error: e => failure=e});
        const rows = [];
        let resolveFrame, rejectFrame;
        const stream = scheduleVideoFrames(pipeline, (_, timestamp) => resolveFrame(timestamp),
            error => rejectFrame(error));
        try {
            decoder.configure({codec:'av01.0.00M.10', hardwareAcceleration:'prefer-software'});
            for (const [i, packet] of packets.entries()) {
                decoder.decode(new EncodedVideoChunk({type:'key', timestamp:i*40000, data:new Uint8Array(packet)}));
                await decoder.flush();
                if (failure) throw failure;
                const frame = frames[0];
                if (frame.timestamp !== i*40000) throw Error('timestamp mismatch');
                if (!i) {
                    const invalid = new VideoFrame(new Uint16Array(64*32*3/2), {
                        format:'I420P10', codedWidth:64, codedHeight:32, timestamp:0,
                        colorSpace:{primaries:'bt2020', transfer:'hlg', matrix:'bt2020-ncl', fullRange:false}
                    });
                    try { await pipeline.updateVideo(invalid); throw Error('accepted HLG as PQ'); }
                    catch (e) { if (!(e instanceof RangeError)) throw e; }
                    finally { invalid.close(); }
                }
                const shown = new Promise((resolve,reject) => {resolveFrame=resolve; rejectFrame=reject;});
                stream.submit(frames.shift());
                if (await shown !== i*40000 || frame.format !== null) throw Error('frame lifecycle');
                rows.push(pipeline.readCodes()[0].slice(0,2));
            }
            return {rows, stats:pipeline.stats()};
        } finally {
            frames.forEach(frame => frame.close());
            if (decoder.state !== 'closed') decoder.close();
            stream.stop();
        }
    }''', [route, packets])
    for (y, u, v), (overlay, rgb) in zip(patches, result['rows'], strict=True):
        assert overlay == [594]*3
        y, u, v = (y-64)/876, (u-512)/896, (v-512)/896
        # Output is capped at the plan's 1000-nit peak (PQ code 769).
        expected = [min(769, round(1023*c)) for c in (y+1.4746*v, y-.164553*u-.571353*v, y+1.8814*u)]
        assert rgb == expected, (rgb, expected)
    assert result['stats'] == dict(draws=3, uploads=4, readbacks=3)
    print('AV1 decoder:', result)
    # Test browser demux and playback over multiple refill cycles, with a
    # controlled audio playhead so CI scheduling cannot change frame order.
    movie = bytearray(ivf[:32])
    count = 24
    struct.pack_into('<I', movie, 24, count)
    for i in range(count):
        packet = bytes(packets[i % len(packets)])
        movie.extend(struct.pack('<IQ', len(packet), i) + packet)
    stats = page.evaluate('''async ([source, plan, bytes]) => {
        const url = URL.createObjectURL(new Blob([source], {type:'text/javascript'}));
        const {openIvf, playIvf, audioClock} = await import(url);
        URL.revokeObjectURL(url);
        const file = await openIvf(new File([new Uint8Array(bytes)], 'test.ivf'));
        const pipeline = createPicturePipeline(plan, [
            {format:'hdr10', video:'I420P10', width:file.width, height:file.height},
            {format:'sdr', pixels:[[[255,255,255]]]}
        ]);
        const audio = {currentTime:0, paused:false};
        let seen = 0;
        const player = playIvf(file, pipeline, {codec:'av01.0.00M.10', hardwareAcceleration:'prefer-software',
            clock:audioClock(audio), present(out, timestamp) {
                if (timestamp !== seen * 40000) throw Error('unexpected IVF presentation timestamp');
                audio.currentTime = ++seen / 25;
            }});
        return await Promise.race([player.done, new Promise((_, reject) => setTimeout(() => {
            reject(Error('IVF timeout: '+JSON.stringify(player.stats()))); player.stop();
        }, 8000))]);
    }''', [(DISPLAY / 'picture-playback.js').read_text(), route, list(movie)])
    assert stats['presented'] == stats['submitted'] == count and not stats['readbacks']
    print('IVF playback:', stats)
    silence = io.BytesIO()
    with wave.open(silence, 'wb') as wav:
        wav.setparams((1, 1, 8000, 0, 'NONE', 'not compressed'))
        wav.writeframes(bytes([128]) * 16000)
    report = page.evaluate('''async ([source, plan, movie, silence]) => {
        const mod = URL.createObjectURL(new Blob([source], {type:'text/javascript'}));
        const {openIvf, playIvf, audioClock} = await import(mod);
        URL.revokeObjectURL(mod);
        const file = await openIvf(new Blob([new Uint8Array(movie)]));
        const audio = new Audio(URL.createObjectURL(new Blob([new Uint8Array(silence)], {type:'audio/wav'})));
        audio.muted = true;
        const pipeline = createPicturePipeline(plan, [
            {format:'hdr10', video:'I420P10', width:file.width, height:file.height},
            {format:'sdr', pixels:[[[255,255,255]]]}
        ]);
        const clock = audioClock(audio);
        let last = -1, paused = false, timeout;
        const player = playIvf(file, pipeline, {codec:'av01.0.00M.10', hardwareAcceleration:'prefer-software',
            clock, present(out, pts) {
                if (pts <= last || pts > clock.time() || clock.paused()) throw Error('clock violation');
                last = pts;
                if (!paused && pts >= 200000) {
                    paused = true;
                    audio.pause();
                    setTimeout(() => audio.play(), 100);
                }
            }});
        try {
            await audio.play();
            const stats = await Promise.race([player.done, new Promise((_, reject) => {
                timeout = setTimeout(() => reject(Error('Audio clock timeout')), 6000);
            })]);
            return {stats, last, paused};
        } finally {
            clearTimeout(timeout);
            player.stop(); audio.pause(); URL.revokeObjectURL(audio.src);
        }
    }''', [(DISPLAY / 'picture-playback.js').read_text(), route, list(movie), list(silence.getvalue())])
    assert report['paused'] and report['last'] == 920000 and report['stats']['presented'] > 1
    print('Silent audio clock:', report)


def check_stream(page, route, layers, options):
    result = page.evaluate('''([plan, layers]) => {
        const pipeline = createPicturePipeline(plan, layers);
        const first = pipeline.render();
        if (pipeline.render() !== first) throw Error('target changed');
        let tick = null, frames = 0;
        const clock = {
            requestAnimationFrame(fn) { if (tick) throw Error('double scheduling'); tick = fn; return 0; },
            cancelAnimationFrame() { tick = null; },
        };
        const stream = schedulePictureFrames(pipeline, (out, t) => {
            if (out !== first || t !== frames || !out.gl.isTexture(out.texture)) throw Error('bad frame');
            frames++;
        }, clock);
        const pixels = new Uint16Array(first.width * first.height * 4);
        for (let i = 0; i < 60; i++) {
            stream.submit(0, pixels);
            stream.submit(0, new Uint16Array(pixels.length).fill(500 + i));
            const fire = tick;
            tick = null;
            fire(i);
        }
        const stats = stream.stats();
        const codes = pipeline.readCodes();
        for (const data of [new Uint16Array(1), new Uint16Array(pixels.length).fill(1024)]) {
            try { pipeline.update(0, data); throw Error('invalid data accepted'); }
            catch (e) { if (!(e instanceof RangeError)) throw e; }
        }
        stream.submit(0, pixels);
        stream.stop();
        stream.stop();
        if (tick || frames !== 60) throw Error('incorrect lifecycle');
        try { pipeline.render(); throw Error('rendered after dispose'); }
        catch (e) { if (!e.message.includes('Inactive')) throw e; }
        return {stats, codes};
    }''', [route, layers])
    assert result['stats'] == dict(draws=61, uploads=62, readbacks=0, replaced=60, pending=0)
    video = dict(layers[0], pixels=[[(559,)*4]*4 for _ in range(3)])
    expected = compose([video, layers[1]], output='hdr10', **options)
    assert result['codes'] == [[list(pixel) for pixel in row] for row in expected]
    print('Persistent stream:', result['stats'])


if __name__ == '__main__':
    with sync_playwright() as pw:
        # Older bundled shells can crash during GPU initialization on Linux.
        cache = Path(os.environ.get('PLAYWRIGHT_BROWSERS_PATH', Path.home() / '.cache/ms-playwright'))
        shells = cache.glob('chromium_headless_shell-[0-9]*/*/chrome-headless-shell')
        newest = max(shells, key=lambda p: int(p.parents[1].name.split('-')[-1]), default=None)
        browser = pw.chromium.launch(
            executable_path=os.environ.get('CHROMIUM_EXECUTABLE', newest),
            args=['--use-angle=swiftshader', '--enable-unsafe-swiftshader', '--disable-background-networking'])
        try:
            page = browser.new_page(offline=True, service_workers='block')
            page.route('**/*', lambda route: route.fulfill(content_type='text/html', body='<!doctype html>'))
            page.goto('https://fixture.invalid/')  # WebCodecs requires a secure context.
            check(page)
        finally:
            browser.close()
