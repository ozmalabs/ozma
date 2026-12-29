"""Offline Firefox accessibility semantics and two-switch keyboard checks."""
from pathlib import Path
import sys

from playwright.sync_api import expect, sync_playwright

DISPLAY = Path(__file__).resolve().parents[1]
ORIGIN = 'https://access.invalid/'
FILES = {ORIGIN + name: DISPLAY / name for name in (
    'tv-home/home.js', 'tv-home/home.css', 'tv-home/manipulation.js',
    'activity-art.js', 'interaction-motion.js', 'interaction-appearance.js',
)}
HTML = '''<!doctype html><html lang="en"><meta charset="utf-8">
<link rel="stylesheet" href="tv-home/home.css"><main id="home"></main>
<script type="module">
import {mountHome} from './tv-home/home.js';
window.sent = [];
const request = n => {sent.push(n);return {status:'acknowledged'}};
const activities = [
  {id:'lights',label:'Desk lights',detail:'Warm · 35%',adjust:{value:35,min:0,max:100,step:5,unit:'%',request}},
  {id:'film',label:'Position',detail:'First chapter',adjust:{value:8,min:0,max:100,step:1,unit:'s',request,
    chapters:[{title:'First',start_ms:0,end_ms:10000},{title:'Second',start_ms:10000,end_ms:100000}]}},
  {id:'weather',label:'Weather',detail:'Unavailable'},
  {id:'desk',label:'Workspace',detail:'Open tools',run:()=>new Promise(resolve=>window.finish=resolve)},
];
window.view = mountHome(home,{activities,catalog:{read:()=>({entries:[]})},motion:false,
  layout:{room:'Studio',theme:'cool',rows:[{title:'Controls',items:['lights','film']},
    {title:'Information and tools',items:['weather','desk']}]}});
</script></html>'''


def check(out):
    out.mkdir(parents=True, exist_ok=True)
    errors = []

    def serve(route):
        url = route.request.url
        if url.partition('?')[0] == ORIGIN:
            route.fulfill(body=HTML, content_type='text/html')
        elif url in FILES:
            route.fulfill(path=FILES[url])
        else:
            errors.append(url)
            route.abort()

    with sync_playwright() as pw:
        browser = pw.firefox.launch()
        context = browser.new_context(service_workers='block', reduced_motion='reduce',
                                      viewport={'width': 1280, 'height': 800})
        context.route('**/*', serve)
        page = context.new_page()
        page.on('pageerror', lambda error: errors.append(str(error)))
        press = page.keyboard.press
        role = page.get_by_role
        lights = role('button', name='Desk lights Warm · 35%')
        position = role('button', name='Position First chapter')
        dialog = role('dialog')
        reading = dialog.get_by_role('status')

        def advance(name):
            target = role('button', name=name, exact=True)
            for _ in range(16):
                if target.evaluate('el=>el===document.activeElement'):
                    return
                press('Tab')
            raise AssertionError(f'Cannot reach {name} via Tab')

        def fits():
            overflow = page.evaluate('''() => [document.documentElement,home,...document.querySelectorAll(
                'dialog[open],button,output')].filter(el=>el.scrollWidth>el.clientWidth+1)
                .map(el=>[el.tagName,el.id,el.clientWidth,el.scrollWidth])''')
            assert not overflow, overflow

        for query in ('', '?access=switch&access=switch', '?access=true'):
            page.goto(ORIGIN + query)
            expect(lights).to_be_focused()
            expect(position).to_have_attribute('tabindex', '-1')
            expect(role('button', name='Find activity')).to_have_count(0)
        page.goto(ORIGIN + '?access=switch')
        expect(lights).to_be_focused()
        expect(lights).to_have_attribute('aria-haspopup', 'dialog')
        expect(role('group', name='Controls')).to_be_visible()
        press('Enter')
        expect(dialog).to_have_accessible_name('Desk lights')
        expect(role('button', name='Decrease 5 %')).to_be_focused()
        press('Tab')
        press('Space')
        expect(reading).to_have_text('Preview: 40 % · Live: 35 %')
        fits()
        page.screenshot(path=out / 'accessible.png', animations='disabled')
        advance('Cancel')
        press('Enter')
        expect(lights).to_be_focused()
        assert page.evaluate('sent') == []
        press('Space')
        expect(reading).to_contain_text('Preview: 35 %')
        press('Tab')
        press('Enter')
        advance('Apply')
        press('Enter')
        expect(reading).to_contain_text('Accepted · Waiting for reading')
        expect(role('button', name='Close')).to_be_focused()
        expect(role('button', name='Apply')).to_be_disabled()
        press('Enter')
        expect(lights).to_be_focused()
        press('Enter')
        expect(role('button', name='Close')).to_be_focused()
        page.evaluate("view.update('lights',{adjustValue:40})")
        expect(reading).to_contain_text('Confirmed: 40 % · Live: 40 %')
        press('Escape')
        expect(lights).to_be_focused()
        press('Tab')
        expect(position).to_be_focused()
        page.set_viewport_size({'width': 320, 'height': 480})
        page.evaluate("document.documentElement.style.fontSize='200%'")
        fits()
        page.emulate_media(forced_colors='active')
        assert page.evaluate("matchMedia('(forced-colors:active)').matches")
        expect(position).to_have_css('outline-width', '4px')
        press('Enter')
        advance('Increase 5 s')
        press('Enter')
        expect(reading).to_contain_text('Preview: 0:10 · Second')
        advance('Increase 1 s')
        press('Enter')
        expect(reading).to_contain_text('Preview: 0:11 · Second')
        advance('Original')
        press('Enter')
        expect(reading).to_contain_text('Preview: 0:08 · First')
        fits()
        advance('Cancel')
        press('Space')
        expect(position).to_be_focused()
        press('Tab')
        weather = role('button', name='Weather Unavailable')
        expect(weather).to_be_focused()
        expect(weather).to_be_disabled()
        press('Tab')
        press('Enter')
        desk = role('button', name='Workspace Open tools')
        expect(desk).to_have_attribute('aria-busy', 'true')
        page.evaluate("finish('rejected')")
        expect(role('status')).to_have_text('Workspace · Declined')
        press('Tab')
        find = role('button', name='Find activity')
        expect(find).to_be_focused()
        press('Enter')
        fits()
        advance('Next activity')
        press('Enter')
        expect(role('option', selected=True)).to_have_text('Position')
        advance('Cancel')
        press('Enter')
        expect(find).to_be_focused()
        press('Enter')
        advance('Focus activity')
        press('Enter')
        expect(lights).to_be_focused()
        press('Enter')
        page.evaluate('home.inert=true')
        expect(dialog).to_have_count(0)
        page.evaluate('home.inert=false;view.resume()')
        expect(lights).to_be_focused()
        press('Enter')
        page.evaluate('view.dispose()')
        expect(dialog).to_have_count(0)
        assert page.evaluate('sent') == [40]
        assert page.evaluate('!localStorage.length && !sessionStorage.length')
        assert not errors, errors
        browser.close()


if __name__ == '__main__':
    check(Path(sys.argv[1]))
