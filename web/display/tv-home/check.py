"""Offline browser and D-pad checks. Optional destination for review screenshots."""
from pathlib import Path
import sys
from urllib.parse import urlsplit
from playwright.sync_api import sync_playwright, expect

HERE = Path(__file__).resolve().parent
FILES = {'/tv-home/' + name: HERE/name for name in ('index.html','home.css','home.js','demo.js','discovery.js')}
FILES['/appliance-catalog.js'] = HERE.parent/'appliance-catalog.js'
FILES['/mesh-hci.js'] = HERE.parent/'mesh-hci.js'
FILES.update({'/tv-home/'+name:HERE/name for name in ('layout.js','preferences.js','outcomes.js','profiles.json')})
with sync_playwright() as pw:
    browser = pw.firefox.launch()
    page = browser.new_page(service_workers='block', viewport={'width':1280,'height':720})
    errors = []
    page.on('pageerror',lambda e: errors.append(str(e)))
    def serve(route):
        path = urlsplit(route.request.url).path
        if path in FILES:
            route.fulfill(path=FILES[path])
        else:
            route.abort()
    page.route('**/*',serve)
    url = 'https://fixture.invalid/tv-home/index.html'
    page.goto(url)
    def focused(key):
        expect(page.locator('button:focus')).to_have_attribute('data-id',key)
    def snap(name):
        if len(sys.argv)>1:
            page.screenshot(path=Path(sys.argv[1])/f'{name}.png',animations='disabled')
    focused('film')
    snap('lounge')
    page.locator('[data-id="discover"]').focus()
    page.keyboard.press('Enter')
    expect(page.locator('#picks .row')).to_have_count(3)
    snap('discover')
    page.keyboard.press('ArrowDown')
    page.keyboard.press('Enter')
    page.keyboard.press('ArrowRight')
    page.keyboard.press('Enter')
    expect(page.locator('#picks strong').first).to_have_text('Hidden')
    page.keyboard.press('Escape')
    focused('discover')
    page.keyboard.press('Enter')
    expect(page.locator('#picks')).not_to_contain_text('The tide line')
    page.keyboard.press('Escape')
    page.locator('[data-id="film"]').focus()
    for key in ['ArrowLeft','ArrowDown','ArrowRight','ArrowRight']:
        page.keyboard.press(key)
    focused('app:kodi')
    page.keyboard.press('Enter')
    expect(page.locator('[data-id="app:kodi"] span')).to_have_text('In foreground')
    page.keyboard.press('ArrowUp')
    focused('film')
    page.keyboard.press('ArrowDown')
    focused('app:kodi')
    page.keyboard.press('ArrowDown')
    focused('job')
    page.keyboard.press('ArrowLeft')
    page.keyboard.press('Enter')
    expect(page.locator('h1')).to_have_text('Oven timer')
    page.wait_for_timeout(1100)
    focused('timer')
    snap('timer')
    page.emulate_media(reduced_motion='reduce')
    page.goto(url+'?profile=desk')
    focused('desk')
    assert page.locator(':focus').evaluate('el=>getComputedStyle(el).transform') == 'none'
    snap('desk')
    for w,h in [(1280,720),(1920,1080),(960,540)]:
        page.set_viewport_size({'width':w,'height':h})
        assert page.evaluate('''() => [...document.querySelectorAll('main button')].every(b => {
          const r = b.getBoundingClientRect(); return r.left>0 && r.right<innerWidth && r.bottom<innerHeight;
        })''')
    page.locator('[data-id="custom"]').focus()
    for key in ['Enter','ArrowRight','ArrowDown','ArrowRight','ArrowRight',*['ArrowDown']*5,'Enter']:
        page.keyboard.press(key)
    expect(page.locator('main button')).to_have_count(6)
    focused('app:youtube')
    page.reload()
    focused('app:youtube')
    snap('favourites')
    for variant, first in [('stable','The tide line'),('adaptive','Night sky')]:
        page.goto(url+'?profile=lounge&variant='+variant)
        page.locator('[data-id="discover"]').focus()
        page.keyboard.press('Enter')
        titles = page.locator('#picks strong')
        before = titles.all_text_contents()
        page.locator('#picks .row').nth(2).locator('button').first.click()
        assert titles.all_text_contents() == before
        page.keyboard.press('Escape')
        focused('discover')
        page.keyboard.press('Enter')
        expect(titles.first).to_have_text(first)
        snap(variant)
        page.locator('#reset').click()
        expect(titles.first).to_have_text('The tide line')
        page.locator('#done').click()
        focused('discover')
    page.set_viewport_size({'width':1280,'height':720})
    for mode in ('quiet','mirror','tv','gaming','combine'):
        page.goto(url+'?profile='+mode+'&audience=shared&section=mirror&section=gaming')
        expect(page.locator('main')).to_have_attribute('data-profile',mode)
        assert not page.locator('[data-id="calendar"],[data-id="desk"],[data-id="job"],[data-id="film"]').count()
        snap(mode)
        if mode in ('quiet','mirror'):
            assert page.locator('main').evaluate('el=>el.inert')
            if mode=='quiet': expect(page.locator('main')).to_be_hidden()
            else: expect(page.locator('#ambient time')).to_be_visible()
            page.keyboard.press('Enter')
            focused('weather' if mode=='mirror' else 'app:moonfin')
            expect(page.locator('main output')).to_be_empty()
            page.keyboard.press('Escape')
            assert page.locator('main').evaluate('el=>el.inert')
        if mode=='tv':
            focused('live')
            assert page.locator('main button').count()==4
        if mode=='gaming':
            focused('hdmi')
            page.keyboard.press('Enter')
            expect(page.locator('[data-id="hdmi"] span')).to_contain_text('Simulation')
        if mode=='combine':
            expect(page.locator('[data-id="hdmi"]')).to_have_count(1)
            expect(page.locator('[data-id="weather"]')).to_have_count(1)
    page.goto(url+'?profile=mixed')
    page.locator('[data-id="custom"]').click()
    page.select_option('[name=profile]','combine')
    page.select_option('[name=first]','tv')
    page.select_option('[name=second]','gaming')
    page.select_option('[name=start]','pc')
    page.check('[name=remember]')
    page.click('[value=save]')
    focused('pc')
    expect(page.locator('[data-id="live"]')).to_have_count(1)
    page.goto(url+'?profile=mixed')
    page.locator('[data-id="discover"]').click()
    page.locator('#picks .row').nth(2).locator('button').first.click()
    page.reload()
    page.locator('[data-id="discover"]').click()
    expect(page.locator('#picks strong').first).to_have_text('Night sky')
    page.goto(url+'?profile=mixed&audience=guest')
    page.locator('[data-id="discover"]').click()
    expect(page.locator('#picks strong').first).to_have_text('The tide line')
    page.goto(url+'?profile=tv&visibility=ambient&audience=shared')
    expect(page.locator('#ambient')).to_be_visible()
    page.keyboard.press('Enter')
    focused('live')
    page.keyboard.press('Escape')
    expect(page.locator('#ambient')).to_be_visible()
    for adaptation,focus in [('fixed','hdmi'),('explicit','hdmi'),('context','pc'),('adaptive','pc')]:
        page.goto(url+f'?profile=gaming&visibility=quiet&activity=computer&adaptation={adaptation}')
        expect(page.locator('main')).to_be_hidden()
        page.keyboard.press('Enter')
        focused(focus)
    assert not errors, errors
    browser.close()
    print('TV Home checks passed')
