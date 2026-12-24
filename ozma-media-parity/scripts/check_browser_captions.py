# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Optional Chromium cue checks on the authenticated loopback test's downloads."""
import base64
from pathlib import Path
import subprocess

from playwright.sync_api import sync_playwright


def check():
    # Chromium builds differ in H.264 support. Keep the four-second timeline
    # while converting the two fixed synthetic segments to VP8 and Opus.
    data = b''.join(Path(f'720p/segment_{i:05}.ts').read_bytes() for i in range(2))
    video = subprocess.run([
        'ffmpeg', '-v', 'error', '-protocol_whitelist', 'pipe', '-f', 'mpegts', '-i', 'pipe:0',
        '-t', '4', '-vf', 'scale=320:180', '-c:v', 'libvpx', '-deadline', 'realtime',
        '-threads', '2', '-c:a', 'libopus', '-f', 'webm', 'pipe:1',
    ], input=data, stdout=subprocess.PIPE, check=True, timeout=10).stdout
    tracks = {lang: Path(f'subtitles/{lang}/captions.vtt').read_text(encoding='utf8')
              for lang in ('eng', 'fra')}
    with sync_playwright() as pw:
        browser = pw.chromium.launch(args=['--disable-gpu', '--disable-software-rasterizer',
                                           '--disable-accelerated-video-decode', '--disable-background-networking'])
        page = browser.new_page(offline=True)
        page.set_content('<video muted controls width="640" height="360"></video>')
        page.evaluate('''async ({video, tracks}) => {
            const v = document.querySelector('video');
            const url = (bytes, type) => URL.createObjectURL(new Blob([bytes], {type}));
            v.src = url(Uint8Array.from(atob(video), c => c.charCodeAt(0)), 'video/webm');
            await Promise.all(Object.entries(tracks).map(([lang, text]) => new Promise((ok, fail) => {
                const t = document.createElement('track');
                t.kind = 'subtitles'; t.srclang = lang; t.src = url(text, 'text/vtt');
                t.onload = ok; t.onerror = fail; v.append(t); t.track.mode = 'hidden';
            })));
            await v.play(); v.pause();
        }''', dict(video=base64.b64encode(video).decode('ascii'), tracks=tracks))
        for lang, first, last in [('eng', 'Good morning', 'Line one\nLine two'),
                                  ('fra', 'Bonjour', 'Café à Paris')]:
            for time, expected in [(0.1, []), (0.7, [first]), (1.6, []), (3, [last]), (3.9, [])]:
                actual = page.evaluate('''async ([lang, time]) => {
                    const v = document.querySelector('video');
                    for (const t of v.textTracks) t.mode = t.language === lang ? 'showing' : 'disabled';
                    await new Promise(ok => { v.onseeked = ok; v.currentTime = time; });
                    return [...v.textTracks].filter(t => t.mode === 'showing')
                        .flatMap(t => [...t.activeCues].map(c => c.text));
                }''', [lang, time])
                assert actual == expected, (lang, time, actual)
        browser.close()


if __name__ == '__main__':
    check()
