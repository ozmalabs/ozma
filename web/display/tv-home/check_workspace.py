"""Offline keyboard checks: python -B tv-home/check_workspace.py <outdir>."""
from pathlib import Path
import sys

from playwright.sync_api import expect, sync_playwright

DISPLAY = Path(__file__).resolve().parents[1]
ORIGIN = 'https://fixture.invalid/'
FILES = {ORIGIN + path: DISPLAY / path for path in (
    'tv-home/home.css', 'tv-home/home.js', 'tv-home/manipulation.js',
    'interaction-motion.js', 'interaction-appearance.js', 'activity-art.js', 'mesh-hci.js',
)}
HTML = '''<!doctype html><meta charset="utf-8"><link rel="stylesheet" href="tv-home/home.css">
<main id="home"></main><dialog id="other">Other</dialog>
<script type="module">
import {mountHome} from './tv-home/home.js';
import {project} from './mesh-hci.js';
window.calls = 0;
const run = () => ++window.calls;
const activities = Object.entries({desk:'Workspace',lights:'Desk lights',timer:'Focus timer',
  job:'Work queue',hidden:'Hidden label',private:'Private label'}).map(([id,label]) =>
  ({id,label,run,private:id==='private',detail:'Synthetic detail',category:'Metadata'}));
const spec = {activities:Object.fromEntries(activities.map(a=>[a.id,a])),
  profiles:{desk:{rows:[{title:'Studio',items:activities.map(a=>a.id)}]}},
  policy:{defaults:{},targets:{},visibility:{quiet:true},adaptation:{adaptive:true}}};
const layout = project(spec,{profile:'desk',audience:'guest',visibility:'quiet',invoked:true});
window.view = mountHome(home,{activities,layout:{...layout,theme:'cool',room:'Studio'},
  catalog:{read:()=>({entries:[{key:'unused',label:'Catalogue label'}]}),launch:run}});
home.querySelector('[data-id=hidden]').hidden = true;
</script>'''


def serve(route):
    url = route.request.url
    if url == ORIGIN:
        route.fulfill(body=HTML, content_type='text/html')
    elif url in FILES:
        route.fulfill(path=FILES[url])
    else:
        route.abort()


def check(out):
    out.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as pw:
        browser = pw.firefox.launch()
        context = browser.new_context(service_workers='block', reduced_motion='reduce',
                                      viewport={'width': 1280, 'height': 720})
        context.route('**/*', serve)
        page = context.new_page()
        errors = []
        page.on('pageerror', lambda exc: errors.append(str(exc)))
        page.goto(ORIGIN)
        press = page.keyboard.press
        desk = page.locator('[data-id=desk]')
        queue = page.locator('[data-id=job]')
        box = page.get_by_role('combobox', name='Find activity')
        options = page.get_by_role('option')
        expect(desk).to_be_focused()
        press('Control+k')
        expect(box).to_be_focused()
        expect(options).to_have_text(['Workspace', 'Desk lights', 'Focus timer', 'Work queue'])
        for token in ('label', 'job', 'metadata', 'detail'):
            box.fill(token)
            expect(options).to_have_count(0)
            press('Enter')
            expect(box).to_be_focused()
        box.fill('WoRk')
        expect(options).to_have_text(['Workspace', 'Work queue'])
        press('ArrowDown')
        selected = page.get_by_role('option', selected=True)
        expect(selected).to_have_text('Work queue')
        expect(box).to_have_attribute('aria-activedescendant', selected.get_attribute('id'))
        page.screenshot(path=out / 'workspace-palette.png', animations='disabled')
        press('Enter')
        expect(queue).to_be_focused()
        expect(box).to_have_count(0)
        page.set_viewport_size({'width': 320, 'height': 480})
        press('Meta+k')
        expect(box).to_have_value('')
        press('ArrowUp')
        expect(selected).to_have_text('Work queue')
        assert page.locator('dialog[open]').evaluate('d=>d.scrollWidth<=d.clientWidth && d.offsetWidth<=innerWidth')
        press('Escape')
        expect(queue).to_be_focused()
        press('Control+k')
        expect(box).to_be_focused()
        page.evaluate('home.inert=true')
        expect(box).to_have_count(0)
        page.evaluate('home.inert=false; view.resume()')
        for attr in ('data-rest', 'data-manipulation', 'inert'):
            page.evaluate('attr=>home.setAttribute(attr,"true")', attr)
            press('Control+k')
            expect(box).to_have_count(0)
            page.evaluate('attr=>home.removeAttribute(attr)', attr)
            queue.focus()
        page.evaluate('other.show()')
        press('Control+k')
        expect(box).to_have_count(0)
        page.evaluate('other.close(); home.append(document.createElement("input")); home.lastChild.focus()')
        press('Control+k')
        expect(box).to_have_count(0)
        queue.focus()
        press('Control+k')
        expect(box).to_be_focused()
        page.evaluate('view.dispose()')
        expect(box).to_have_count(0)
        expect(page.locator('head style')).to_have_count(0)
        assert page.evaluate('calls===0 && !localStorage.length && !sessionStorage.length')
        assert not errors, errors
        browser.close()


if __name__ == '__main__':
    check(Path(sys.argv[1]))
