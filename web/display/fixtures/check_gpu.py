"""Offline WebGL2 PQ code checks using Playwright Chromium's SwiftShader."""
import os
from pathlib import Path
import sys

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
        URL.revokeObjectURL(url);
    }''', (DISPLAY / 'picture-gpu.js').read_text())
    for name, layers, white, peak in cases():
        options = dict(sdr_white_nits=white, peak_nits=peak)
        expected = compose(layers, output='hdr10', **options)
        if len(layers) > 1:
            route = plan({'dynamic_range':'hdr10'}, dict(options, owns_pixels=True, tone_mapped=False,
                         linear_compositor=True, layer_formats=['sdr'], bits_per_channel=10,
                         pq_output=True, bt2020=True, hdr_signalling=True))
            actual = page.evaluate('args => composePicturePlan(...args)', [route, layers])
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
            check(browser.new_page(offline=True, service_workers='block'))
        finally:
            browser.close()
