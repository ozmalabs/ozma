#!/usr/bin/env python3
"""Local receiver matrix: generated clips, disposable loopback SPA and muted Chromium."""

from array import array
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
from urllib.parse import urlsplit

import qualify_media_intent as q


# File format, source encoder, declared direct codec, expected delivery. Each
# case has a different catalog identity to prevent progress or package reuse.
CASES = {
    'direct': ('mp4', 'libx264', 'avc1.42c01e', 'direct'),
    'convert': ('mp4', 'mpeg4', 'mp4v.20.1', 'hls'),
    'alternate': ('mp4', 'libx264', 'avc1.42c01e', 'hls'),
    'unsupported': ('mkv', 'ffv1', 'ffv1', 'hls'),
    'mse-only': ('mp4', 'libx264', 'avc1.42c01e', 'hls'),
    'no-avc': ('mp4', 'mpeg4', 'mp4v.20.1', 'blocked'),
    'no-aac': ('mp4', 'mpeg4', 'mp4v.20.1', 'blocked'),
    'no-transcoder': ('mp4', 'mpeg4', 'mp4v.20.1', 'unavailable'),
    'direct-no-transcoder': ('mp4', 'libx264', 'avc1.42c01e', 'direct'),
}


def title(case):
    return 'Receiver ' + case.replace('-', ' ').title() + ' Sample'


def generate(root):
    for case, (ext, encoder, _, _) in CASES.items():
        args = ['ffmpeg', '-nostdin', '-v', 'error', '-f', 'lavfi', '-i',
                'testsrc2=size=640x360:rate=24', '-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000']
        if case == 'alternate':
            args += ['-f', 'lavfi', '-i', 'sine=frequency=880:sample_rate=48000']
        args += ['-t', '6', '-map', '0:v', '-map', '1:a', '-metadata:s:a:0', 'language=eng']
        if case == 'alternate':
            args += ['-map', '2:a', '-metadata:s:a:1', 'language=jpn']
        args += ['-c:v', encoder, '-threads', '2', '-pix_fmt', 'yuv420p', '-c:a', 'aac']
        if encoder == 'libx264':
            args += ['-preset', 'ultrafast', '-profile:v', 'baseline', '-level:v', '3.0']
        if ext == 'mp4':
            args += ['-movflags', '+faststart']
        path = root / f'{title(case)}.{ext}'
        subprocess.run([*args, str(path)], check=True, timeout=30)
        if encoder == 'libx264':
            # avcC version byte followed by profile, compatibility and level.
            assert b'avcC\x01\x42\xc0\x1e' in path.read_bytes()


def alternate_frequency():
    # Each earlier case has explicitly stopped and removed its private package.
    segments = list(Path(os.environ['OZMA_MEDIA_HLS_ROOT']).rglob('360p/segment_00000.ts'))
    assert len(segments) == 1
    data = subprocess.check_output([
        'ffmpeg', '-nostdin', '-v', 'error', '-i', str(segments[0]), '-map', '0:a:0',
        '-ss', '0.25', '-t', '1', '-ac', '1', '-ar', '48000', '-f', 's16le', '-',
    ], timeout=10)
    pcm = array('h', data)
    hz = sum(left <= 0 < right for left, right in zip(pcm, pcm[1:])) * 48000 / len(pcm)
    assert abs(hz - 880) < 5, hz
    return hz


def run_case(playwright, binaries, origin, case, offer, directory):
    ext, _, codec, expected = CASES[case]
    obs = q.create_observations()
    secret = {'value': None}
    browser, context, page = q.open_ui_media_page(
        playwright, binaries, origin, obs, secret, dedicated_media=False, label=case,
    )
    try:
        # Only these cases override the browser's capability declarations.
        # No media bytes, controller responses, grants or player events are faked.
        if case in ('mse-only', 'no-avc', 'no-aac'):
            page.evaluate('''profile => {
              const original = HTMLMediaElement.prototype.canPlayType;
              HTMLMediaElement.prototype.canPlayType = function(type) {
                return profile !== 'no-aac' && /avc1/i.test(type) ? '' : original.call(this, type);
              };
              if (profile !== 'mse-only') {
                const supports = MediaSource.isTypeSupported.bind(MediaSource);
                const denied = profile === 'no-avc' ? /avc1/i : /mp4a/i;
                MediaSource.isTypeSupported = type => !denied.test(type) && supports(type);
              }
            }''', case)
        capabilities = page.evaluate('''source => {
          const v = document.createElement('video');
          return {mp4: v.canPlayType('video/mp4'), source: v.canPlayType(source),
            mseAvc: MediaSource.isTypeSupported('video/mp4; codecs="avc1.42E01E"'),
            mseAac: MediaSource.isTypeSupported('audio/mp4; codecs="mp4a.40.2"'),
            mseVp9: MediaSource.isTypeSupported('video/mp4; codecs="vp09.00.50.08"')};
        }''', f'video/{"mp4" if ext == "mp4" else "x-matroska"}; codecs="{codec},mp4a.40.2"')
        if case == 'mse-only':
            assert not capabilities['source'] and capabilities['mseAvc']
        if case == 'no-avc':
            assert not capabilities['mseAvc'] and capabilities['mseVp9']
        if case == 'no-aac':
            assert capabilities['mseAvc'] and not capabilities['mseAac']
        with page.expect_response(lambda r: urlsplit(r.url).path == '/api/v1/media/offers/select') as selected:
            q.search_and_select_fixture(page, title(case))
        selected_offer = selected.value.json()['offer']
        assert selected_offer['offer_id'] == offer.offer_id and selected_offer['video_codec'] == offer.video_codec
        audio = page.get_by_label('Audio track').first
        if case == 'alternate':
            assert audio.input_value() == '1'
            audio.select_option(value='2')
        stream = int(audio.input_value())
        start = q.wait_button(page, '^Start playback$')
        start.evaluate('''button => {
          const video = document.querySelector('video');
          button.addEventListener('click', () => window.startAt = performance.now(), {capture:true, once:true});
          video.requestVideoFrameCallback((_, frame) => {
            window.firstFrame = {ms: Math.round(performance.now() - window.startAt),
              width: frame.width, height: frame.height};
          });
        }''')
        start.click()
        status = page.locator('p[role=status][aria-live=polite]').first
        alert = page.locator('section[aria-labelledby="media-selection"] [role=alert]')
        deadline = time.monotonic() + 24
        frame = None
        while time.monotonic() < deadline:
            frame = page.evaluate('window.firstFrame || null')
            if frame or alert.count() or (obs['hls_sessions'] and obs['hls_sessions'][-1]['status'] >= 400):
                break
            if 'HLS playback stopped' in status.inner_text():
                break
            page.wait_for_timeout(60)
        page.wait_for_timeout(150)
        error = alert.first if alert.count() else status
        visible = error.evaluate('el => el.getBoundingClientRect().top >= 0 && el.getBoundingClientRect().bottom <= innerHeight')
        message = error.inner_text() if not frame else ''
        assert '://' not in message and '/tmp/' not in message and '/proc/' not in message
        q.assert_lease_secret_not_exposed(page, secret)
        hls = [x for x in obs['api'] if x['method'] == 'POST' and x['path'].endswith('/hls')]
        tickets = [x for x in obs['api'] if x['method'] == 'POST' and x['path'].endswith('/content-ticket')]
        actual = 'direct' if tickets else 'hls' if hls else 'none'
        assert not obs['page_errors'] and len(tickets) + len(hls) <= 1
        record = dict(case=case, chromium=browser.version, capabilities=capabilities,
                      expected=expected, offer=offer.video_codec, exact_offer=True,
                      actual=actual, audio=stream, frame=frame, opens=len(obs['open_requests']),
                      hls_status=[s['status'] for s in obs['hls_sessions']],
                      error=message, alert=bool(alert.count()), error_visible=visible if not frame else None)
        if frame:
            state = q.video_state(page)
            q.wait_video_advance(page, state['currentTime'], delta=.45)
            assert len(obs['open_requests']) == 1
            opened = obs['open_requests'][0]
            assert opened['offer_id'] == offer.offer_id
            if actual == 'hls':
                session = obs['hls_sessions'][-1]
                assert session['session_id'] == opened['encoder_id'] and session['audio_stream_index'] == stream
                assert any(item['path'].endswith('.ts') and item['status'] == 200 for item in obs['hls_requests'])
                if case == 'alternate':
                    record['segment_hz'] = alternate_frequency()
            else:
                assert opened['encoder_id'] == 'direct' and obs['content_requests']
            page.locator('video').screenshot(path=directory / f'{case}.png')
            q.click_transport_button(page, 'Stop')
            page.get_by_text('Playback stopped.', exact=True).wait_for()
            assert q.video_state(page)['paused']
            if actual == 'hls':
                assert any(item['method'] == 'DELETE' and item['status'] in (200, 204)
                           and item['path'].startswith('/api/v1/media/hls/') for item in obs['api'])
            record['stopped'] = True
        else:
            page.screenshot(path=directory / f'{case}.png')
        return record
    finally:
        context.close()
        browser.close()


def main():
    directory = Path(os.environ['OZMA_MEDIA_EVIDENCE_DIR'])
    binaries = sorted((Path.home() / '.cache/ms-playwright').glob('chromium-*/chrome-linux64/chrome'))
    failures = []
    with tempfile.TemporaryDirectory(prefix='formats-') as temporary:
        work = Path(temporary)
        media, hls = work / 'media', work / 'hls'
        media.mkdir(mode=0o700)
        hls.mkdir(mode=0o700)
        generate(media)
        os.environ.update(OZMA_MEDIA_SOURCE_ROOTS=json.dumps([str(media)]), OZMA_MEDIA_HLS_ROOT=str(hls),
                          OZMA_MEDIA_HLS_VIDEO_ENCODER='libx264')
        for key in ('OZMA_MEDIA_HLS_GPU_INDEX', 'OZMA_SEERR_API_KEY', 'OZMA_FFMPEG', 'OZMA_FFPROBE'):
            os.environ.pop(key, None)
        index = q.MediaIndex(work / 'index.sqlite')
        users = q.UserManager(work / 'users.json')
        viewer = users.create_user(q.USERNAME, 'Qualification Viewer', q.PASSWORD)
        q.register_local_library(index, q.PRINCIPAL_SCOPE, roots=(media,))
        offers = {index.get_catalog_item(q.PRINCIPAL_SCOPE, o.provider, o.provider_item_id)['title']: o
                  for o in index.list_delivery_offers(q.PRINCIPAL_SCOPE)}
        assert len(offers) == len(CASES)
        app = q.build_controller_app(work, index, users, q.IdentityKeyPair.generate(), viewer.id,
                                     media_ticket_keypair=q.IdentityKeyPair.generate())
        listener, server, thread, port = q.start_controller(app)
        try:
            with q.sync_playwright() as playwright:
                for case in CASES:
                    if case.endswith('no-transcoder'):
                        os.environ['OZMA_FFMPEG'] = str(work / 'missing-ffmpeg')
                    result = run_case(playwright, binaries, f'http://127.0.0.1:{port}', case, offers[title(case)], directory)
                    print(json.dumps(result))
                    with (directory / 'matrix.jsonl').open('a') as log:
                        log.write(json.dumps(result) + '\n')
                    expected = result['expected']
                    if expected in ('direct', 'hls'):
                        passed = result['actual'] == expected and result['frame'] and result['stopped']
                    else:
                        passed = (result['actual'] == ('none' if expected == 'blocked' else 'hls')
                                  and result['hls_status'] == ([] if expected == 'blocked' else [503])
                                  and ('browser' if expected == 'blocked' else 'transcoder') in result['error'].lower()
                                  and not result['frame'] and result['opens'] == 0 and result['alert']
                                  and result['error_visible'] and 'try' in result['error'].lower())
                    if not passed:
                        failures.append(case)
        finally:
            q.stop_controller(listener, server, thread)
    if failures:
        raise SystemExit(f'Unexpected receiver results: {failures}')
    print('PASS: local receiver format matrix')


if __name__ == '__main__':
    main()
