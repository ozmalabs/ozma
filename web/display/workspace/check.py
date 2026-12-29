"""Offline Firefox gate: python -B workspace/check.py <outdir> from web/display."""
from pathlib import Path
import sys

from playwright.sync_api import expect, sync_playwright

DISPLAY = Path(__file__).resolve().parents[1]
ORIGIN = 'https://fixture.invalid/'
URL = ORIGIN + 'workspace/index.html'
FILES = {ORIGIN + name: DISPLAY / name for name in (
    'workspace/index.html', 'workspace/demo.js', 'workspace/studio.css',
    'workspace/workspace.js', 'protocol.js', 'interaction-motion.js',
)}


def check(out):
    out.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as pw:
        browser = pw.firefox.launch()
        context = browser.new_context(service_workers='block', viewport={'width': 1440, 'height': 960})
        errors = []

        def serve(route):
            url = route.request.url
            if url in FILES:
                route.fulfill(path=FILES[url])
            else:
                if url != ORIGIN + 'favicon.ico':
                    errors.append(url)
                route.abort()

        context.route('**/*', serve)
        page = context.new_page()
        page.set_default_timeout(4000)
        page.on('pageerror', lambda exc: errors.append(str(exc)))
        page.goto(URL)
        find = page.locator
        press = page.keyboard.press
        save = find('[data-layout=save]')
        restore = find('[data-layout=restore]')
        guide = find('[data-panel=guide]')
        atlas = page.get_by_label('Atlas layer')
        draft = find('#text')
        point = find('#point')
        expect(point).to_contain_text('Lake Camp')
        page.screenshot(path=out / 'professional.png', full_page=True, animations='disabled')
        guide.locator('[data-order]').click()
        expect(find('#dock h3')).to_have_text(['Copy desk', 'Trail companion'])
        move = guide.locator('[data-move]')
        move.click()
        expect(move).to_be_focused()
        expect(find('#bench h3')).to_have_text('Trail companion')
        atlas.select_option('ink')
        page.get_by_label('Distance units').select_option('mi')
        save.click()
        saved = page.evaluate('localStorage.getItem(localStorage.key(0))')
        assert saved and all(s not in saved for s in ('northern', 'Lake', 'guide.next', 'Dispatch'))
        page.reload()
        expect(find('#bench')).to_be_hidden()
        expect(atlas).to_have_value('terrain')
        original = draft.input_value()
        draft.focus()
        press('Control+End')
        page.keyboard.type(' Test')
        find('summary').click()
        find('#permission').uncheck()
        restore.click()
        expect(find('[role=status]')).to_contain_text('unavailable')
        expect(find('#bench')).to_be_hidden()
        find('#permission').check()
        restore.click()
        expect(atlas).to_have_value('ink')
        expect(point).to_have_text('Lake Camp · 0.0 mi')
        expect(find('#bench h3')).to_have_text('Trail companion')
        expect(draft).to_have_value(original + ' Test')
        draft.focus()
        press('Control+z')
        expect(draft).to_have_value(original)
        press('Control+Shift+z')
        expect(draft).to_have_value(original + ' Test')
        press('Escape')
        expect(find('#exit')).to_be_focused()
        press('Escape')
        expect(find('#back')).to_be_focused()
        press('Enter')
        expect(find('#exit')).to_be_focused()
        move.click()
        find('[data-command]').click()
        restore.click()
        expect(point).to_contain_text('Saddle')
        atlas.select_option('terrain')
        page.evaluate('''() => {
          const key = localStorage.key(0), record = JSON.parse(localStorage.getItem(key));
          record.panels.at(-1).command = 'guide.next';
          localStorage.setItem(key, JSON.stringify(record));
        }''')
        restore.click()
        expect(atlas).to_have_value('terrain')
        expect(point).to_contain_text('Saddle')
        page.evaluate('s => localStorage.setItem(localStorage.key(0),s)', saved)
        page.evaluate("async () => {window.fixture = await import('./demo.js')}")
        page.evaluate("fixture.activities['atlas.label'].id = 'e'.repeat(32)")
        restore.click()
        expect(atlas).to_have_value('terrain')
        page.evaluate('fixture.workspace.refresh()')
        expect(atlas).to_be_hidden()
        find('[data-layout=forget]').click()
        assert page.evaluate('localStorage.length') == 0
        page.set_viewport_size({'width': 320, 'height': 540})
        page.emulate_media(reduced_motion='reduce', forced_colors='active')
        page.reload()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        for change in ({'authenticated': False}, {'private': False}, {'audience': 'guest'},
                       {'audience': 'shared'}, {'scope': 'b' * 32}):
            page.reload()
            page.evaluate('''async patch => {
              const fixture = await import('./demo.js');
              Object.assign(fixture.user, patch);
              Object.defineProperty(window, 'localStorage', {get(){ window.accessed = true; }});
              document.querySelector('[data-layout=save]').click();
              fixture.workspace.refresh();
            }''', change)
            expect(find('#studio')).to_be_hidden()
            assert not page.evaluate('window.accessed')
        page.reload()
        page.evaluate('''async () => {
          const {mountWorkspace} = await import('./workspace.js');
          const fixture = await import('./demo.js');
          const copy = document.querySelector('#studio').cloneNode(true);
          mountWorkspace(copy, {
            session:() => ({...fixture.user, authenticated:false}),
            definition:() => ({}), storage:() => {window.accessed = true;},
            leave:() => {}, owners:{}
          });
          if (!copy.hidden || copy.childElementCount || window.accessed) throw Error('Private content exposed');
        }''')
        assert not errors, errors
        browser.close()


if __name__ == '__main__':
    check(Path(sys.argv[1]))
