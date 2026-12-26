#!/usr/bin/env python3
"""Narrow shell regression: real loopback UI, synthetic local file, muted Chromium."""

import json
import os
from pathlib import Path
import subprocess
import tempfile

import qualify_media_intent as q


OUT = Path(os.environ['OZMA_MEDIA_EVIDENCE_DIR'])
SIZES = [(320, 568), (390, 844), (1440, 1024)]


def settle(page):
    page.evaluate('() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done(true))))')


def touch_sidebar(page):
    """Use coordinates only: locator actions can scroll clipped links into view."""
    session = page.context.new_cdp_session(page)
    session.send('Emulation.setTouchEmulationEnabled', {'enabled': True})

    def swipe(start, end):
        for i in range(13):
            point = {axis: round(a + (b-a)*i/12) for axis, a, b in zip(('x', 'y'), start, end)}
            session.send('Input.dispatchTouchEvent', {
                'type': 'touchMove' if i else 'touchStart', 'touchPoints': [point]})
        session.send('Input.dispatchTouchEvent', {'type': 'touchEnd', 'touchPoints': []})
        page.evaluate('''async () => {
          const nav = document.querySelector('nav');
          let last, stable = 0;
          for (let i=0; i<120; i++) {
            await new Promise(requestAnimationFrame);
            const pos = `${nav.scrollLeft}:${nav.scrollTop}:${scrollY}`;
            stable = pos === last ? stable + 1 : 0;
            if (stable >= 8) return;
            last = pos;
          }
          throw Error('Navigation scroll did not settle');
        }''')

    def target(title):
        return page.evaluate('''title => {
          const a = [...document.querySelectorAll('nav a')].find(a => a.textContent === title);
          const r = a.getBoundingClientRect(), x = r.x+r.width/2, y = r.y+r.height/2;
          return r.left >= 0 && r.right <= innerWidth && r.top >= 0 && r.bottom <= innerHeight &&
            a.contains(document.elementFromPoint(x,y)) ? {x, y} : null;
        }''', title)

    def tap(title, route):
        point = target(title)
        assert point, f'{page.viewport_size}: {title} not reachable by touch'
        for event in ('touchStart', 'touchEnd'):
            session.send('Input.dispatchTouchEvent', {
                'type': event, 'touchPoints': [point] if event == 'touchStart' else []})
        page.wait_for_url('**/ui/' + route)
        settle(page)
        assert target(title), f'{title} clipped after navigation'

    try:
        for width, height in [(800, 360), (360, 800), (1440, 1024)]:
            page.set_viewport_size({'width': width, 'height': height})
            settle(page)
            assert target('Media'), f'{width}: active route clipped on resize'
            if width != 1440:
                start, end = ((100, 315), (100, 45)) if width == 800 else ((300, 25), (30, 25))
                for _ in range(3):
                    swipe(start, end)
                    assert page.evaluate('scrollY === 0 && document.querySelector("main").scrollTop === 0'), width
            tap('Settings', 'settings')
            page.get_by_role('heading', name='Settings', exact=True).first.wait_for()
            if width == 360:
                for _ in range(5):
                    if target('Media'):
                        break
                    swipe((40, 25), (190, 25))
            tap('Media', 'media')
            page.locator('#media-query').wait_for()
    finally:
        session.send('Emulation.setTouchEmulationEnabled', {'enabled': False})
        session.detach()


def inspect(page, counts):
    issues = []
    rows = []
    nav = page.locator('nav').first
    links = nav.get_by_role('link')
    original = links.evaluate_all('els => els.map(el => [el.textContent, el.pathname])')
    print('Routes:', original)
    assert len(original) >= 13 and len(set(path for _, path in original)) == len(original)
    for title, route in [('Media', 'media'), ('Set up Ozma', 'setup'), ('Help', 'help'), ('Settings', 'settings')]:
        assert [title, '/ui/' + route] in original

    def check(passed, description):
        if not passed:
            issues.append(description)

    def geometry(width, label):
        settle(page)
        info = page.evaluate('''() => {
          const main = document.querySelector('main'), nav = document.querySelector('nav');
          const active = nav.querySelector('[aria-current=page]');
          const r = active.getBoundingClientRect(), n = nav.getBoundingClientRect();
          return {viewport:innerWidth, main:main.clientWidth, content:main.scrollWidth,
            navWidth:nav.clientWidth, navHeight:nav.clientHeight, active:active.textContent,
            visible:r.left >= n.left && r.right <= n.right && r.top >= n.top && r.bottom <= n.bottom};
        }''')
        print(label, info)
        rows.append({'label': label, **info})
        check(info['main'] == (width if width < 768 else width - 224), f'{width} {label} pane width')
        check(info['visible'], f'{width} {label} active route clipped')
        if label.startswith('media') or label == 'help':
            check(info['content'] <= info['main'], f'{width} {label} overflow')
        assert links.evaluate_all('els => els.map(el => [el.textContent, el.pathname])') == original

    def keyboard(width):
        links.first.focus()
        for i, (title, _) in enumerate(original):
            if i:
                page.keyboard.press('Tab')
            settle(page)
            ok = links.nth(i).evaluate('''el => {
              const n = el.closest('nav').getBoundingClientRect(), r = el.getBoundingClientRect();
              const range = document.createRange(); range.selectNodeContents(el);
              const text = range.getBoundingClientRect();
              return el === document.activeElement && el.matches(':focus-visible') &&
                getComputedStyle(el).outlineStyle === 'solid' && text.left >= n.left && text.right <= n.right &&
                r.left >= n.left + 5 && r.right <= n.right - 5 && r.top >= 5 && r.bottom <= innerHeight - 5;
            }''')
            check(ok, f'{width} focus: {title}')
            if title == 'Streams & Cameras':
                page.screenshot(path=OUT / f'{width}-focused.png')
        for i in reversed(range(len(original)-1)):
            page.keyboard.press('Shift+Tab')
            settle(page)
            ok = links.nth(i).evaluate('''el => {
              const r = el.getBoundingClientRect();
              return el === document.activeElement && r.left >= 5 && r.right <= innerWidth-5
                && r.top >= 5 && r.bottom <= innerHeight-5;
            }''')
            check(ok, f'{width} reverse focus: {original[i][0]}')

    touch_sidebar(page)
    for width, height in SIZES:
        page.set_viewport_size({'width': width, 'height': height})
        page.keyboard.press('Tab')
        page.locator('#media-query').focus()
        geometry(width, 'media')
        page.screenshot(path=OUT / f'{width}-media.png')
        keyboard(width)
        for title, route in [('Help', 'help'), ('Set up Ozma', 'setup'), ('Media', 'media')]:
            nav.get_by_role('link', name=title, exact=True).focus()
            page.keyboard.press('Enter')
            page.wait_for_url('**/ui/' + route)
            page.locator('main h1').first.wait_for()
            if route == 'media':
                page.locator('#media-query').wait_for()
            else:
                if route == 'help' or os.getenv('CHECK_SETUP'):
                    geometry(width, route)
                page.screenshot(path=OUT / f'{width}-{route}.png')
    assert counts['opens'] == 0
    q.search_and_select_fixture(page, q.FIXTURE_TITLE)
    page.set_viewport_size({'width': 320, 'height': 568})
    selection = page.get_by_role('heading', name=q.FIXTURE_TITLE, exact=True)
    selection.wait_for()
    selection.scroll_into_view_if_needed()
    geometry(320, 'media-selection')
    check(selection.evaluate('''el => {
      const r=el.getBoundingClientRect(), m=document.querySelector('main').getBoundingClientRect();
      return r.left>=m.left && r.right<=m.right && r.top>=m.top && r.bottom<=m.bottom;
    }'''), 'selected title clipped')
    page.screenshot(path=OUT / '320-selection.png')
    page.get_by_role('button', name='Start playback', exact=True).click()
    state = q.wait_playing_video(page)
    page.evaluate('window.testOriginalPlayer = document.querySelector("video")')
    for width, height in SIZES + SIZES[:1]:
        page.set_viewport_size({'width': width, 'height': height})
        page.locator('video').scroll_into_view_if_needed()
        geometry(width, 'media-playing')
        check(page.locator('video').evaluate('''el => {
          const r=el.getBoundingClientRect(), m=document.querySelector('main').getBoundingClientRect();
          return r.left>=m.left && r.right<=m.right && r.top>=m.top-1 && r.bottom<=m.bottom+1;
        }'''), f'{width} video clipped')
        page.screenshot(path=OUT / f'{width}-playing.png', mask=[page.get_by_text('Owner ', exact=False).filter(has_text='binding generation')])
        state = q.wait_video_advance(page, state['currentTime'], delta=.35)
        assert page.evaluate('window.testOriginalPlayer === document.querySelector("video")')
        assert counts['opens'] == 1
        print('video', width, 'time', round(state['currentTime'], 3), 'opens', counts['opens'])
    stop = q.wait_transport_button(page, 'Stop')
    page.keyboard.press('Tab')
    stop.focus()
    settle(page)
    check(stop.evaluate('''el => {
      const r=el.getBoundingClientRect(), m=document.querySelector('main').getBoundingClientRect();
      return el.matches(':focus-visible') && r.left>=m.left+5 && r.right<=m.right-5 && r.top>=m.top && r.bottom<=m.bottom;
    }'''), 'Stop unavailable by keyboard')
    page.keyboard.press('Enter')
    page.get_by_text('Playback stopped.', exact=True).wait_for()
    assert q.video_state(page)['paused'] and counts['opens'] == 1
    (OUT / 'geometry.json').write_text(json.dumps({'sizes':rows, 'links':original, 'issues':issues}, indent=2))
    if issues:
        raise SystemExit(f'Layout failures: {issues}')
    print('PASS: navigation, keyboard, selected title, single continuous player and Stop')


def main():
    with tempfile.TemporaryDirectory(prefix='narrow-') as tmp:
        work = Path(tmp)
        media = work / 'media'
        media.mkdir(mode=0o700)
        os.environ['OZMA_MEDIA_SOURCE_ROOTS'] = json.dumps([str(media)])
        os.environ.pop('OZMA_SEERR_API_KEY', None)
        subprocess.run(['ffmpeg','-v','error','-nostdin','-f','lavfi','-i','testsrc2=size=640x360:rate=24',
                        '-f','lavfi','-i','sine=frequency=440:sample_rate=48000','-t','24','-c:v','libx264',
                        '-preset','ultrafast','-threads','2','-pix_fmt','yuv420p','-c:a','aac','-movflags','+faststart',
                        str(media / f'{q.FIXTURE_TITLE}.mp4')], check=True, timeout=35)
        index = q.MediaIndex(work / 'index.sqlite')
        users = q.UserManager(work / 'users.json')
        viewer = users.create_user(q.USERNAME, 'Qualification Viewer', q.PASSWORD)
        q.register_local_library(index, q.PRINCIPAL_SCOPE, roots=(media,))
        app = q.build_controller_app(work,index,users,q.IdentityKeyPair.generate(),viewer.id,
                                     media_ticket_keypair=q.IdentityKeyPair.generate())
        listener,server,thread,port = q.start_controller(app)
        try:
            with q.sync_playwright() as pw:
                binaries = sorted((Path.home()/'.cache/ms-playwright').glob('chromium-*/chrome-linux64/chrome'))
                counts = {'reads':0, 'opens':0}
                browser,context,page = q.open_ui_media_page(pw,binaries,f'http://127.0.0.1:{port}',counts,{},
                                                            dedicated_media=False,ui_only=True)
                try:
                    inspect(page, counts)
                finally:
                    context.close()
                    browser.close()
        finally:
            q.stop_controller(listener,server,thread)


if __name__ == '__main__':
    main()
