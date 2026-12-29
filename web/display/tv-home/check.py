"""Offline browser and D-pad checks. Optional destination for review screenshots."""
from pathlib import Path
import json
import sys
from urllib.parse import urlsplit
from playwright.sync_api import sync_playwright, expect

HERE = Path(__file__).resolve().parent
FILES = {'/tv-home/' + name: HERE/name for name in ('index.html','home.css','home.js','demo.js','discovery.js')}
FILES['/appliance-catalog.js'] = HERE.parent/'appliance-catalog.js'
FILES['/mesh-hci.js'] = HERE.parent/'mesh-hci.js'
FILES['/interaction-motion.js'] = HERE.parent/'interaction-motion.js'
FILES['/interaction-appearance.js'] = HERE.parent/'interaction-appearance.js'
FILES['/activity-art.js'] = HERE.parent/'activity-art.js'
FILES['/tv-home/manipulation.js'] = HERE/'manipulation.js'
FILES['/tv-home/feedback.js'] = HERE/'feedback.js'
FILES['/tv-home/media-options.js'] = HERE/'media-options.js'
FILES['/tv-home/media-options.css'] = HERE/'media-options.css'
for i in range(6):
    FILES[f'/tv-home/chapter-{i}.png'] = HERE/f'chapter-{i}.png'
for name in ('film','music'):
    FILES[f'/tv-home/media-{name}.json'] = HERE/f'media-{name}.json'
FILES.update({'/tv-home/'+name:HERE/name for name in ('layout.js','preferences.js','outcomes.js','profiles.json')})
with sync_playwright() as pw:
    browser = pw.firefox.launch()
    page = browser.new_page(service_workers='block', viewport={'width':1280,'height':720})
    errors = []
    media_requests = []
    page.on('pageerror',lambda e: errors.append(str(e)))
    def serve(route):
        path = urlsplit(route.request.url).path
        if path.startswith('/tv-home/media-') and path.endswith('.json'): media_requests.append(path)
        if urlsplit(route.request.url).netloc == 'fixture.invalid' and path in FILES:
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
    page.keyboard.press('ArrowRight')
    expect(page.locator('[data-id="timer"]')).to_have_attribute('aria-valuenow','6')
    page.wait_for_timeout(1100)
    focused('timer')
    snap('timer')
    page.keyboard.press('Enter')
    expect(page.locator('main')).to_have_attribute('data-manipulation','confirmed')
    page.keyboard.press('Escape')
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
    for key in ['Enter','ArrowRight','ArrowDown','ArrowRight','ArrowRight',*['ArrowDown']*10,'Enter']:
        page.keyboard.press(key)
    expect(page.locator('main button')).to_have_count(6)
    focused('app:youtube')
    page.reload()
    focused('app:youtube')
    snap('favourites')
    page.goto(url+'?profile=mixed')
    page.locator('[data-id=custom]').click()
    expect(page.locator('[name=tactile]')).not_to_be_checked()
    expect(page.locator('[name=sound]')).not_to_be_checked()
    page.check('[name=remember]')
    page.click('[value=save]')
    expect(page.locator('dialog[open]')).to_have_count(0)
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
    page.select_option('[name=look]','evening')
    page.select_option('[name=composition]','grid')
    page.uncheck('[name=artwork]')
    snap('my-home')
    page.check('[name=remember]')
    page.click('[value=save]')
    focused('pc')
    expect(page.locator('main')).to_have_attribute('data-ozma-palette','warm')
    expect(page.locator('.hero')).to_be_hidden()
    page.reload()
    focused('pc')
    expect(page.locator('main')).to_have_attribute('data-composition','grid')
    expect(page.locator('main')).to_have_attribute('data-artwork','off')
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
    # Measure event-to-focus and animation-frame scheduling separately. Neither
    # is a measurement of the time the pixels appear on a physical display.
    page.emulate_media(reduced_motion='no-preference')
    page.evaluate('localStorage.clear()')
    reference = None
    for look in ('evening','studio','arcade'):
        page.goto(url+f'?profile=mixed&design=still&look={look}')
        focused('film')
        keys = page.locator('main button').evaluate_all('nodes => nodes.map(n=>n.dataset.id)')
        if reference is None: reference = keys
        assert reference == keys
        expect(page.locator('main')).to_have_attribute('data-ozma-material','matte' if look=='studio' else 'luminous')
        snap('look-'+look)
    page.goto(url+'?profile=mixed&design=still')
    focused('film')
    illustrations = set()
    for key,motif in [('film','cinema'),('music','audio'),('desk','workspace'),('lights','lighting'),
                      ('hdmi','play'),('timer','time'),('stock','fallback')]:
        tile = page.locator(f'[data-id="{key}"]')
        tile.focus()
        expect(page.locator('.hero h1')).to_have_text(tile.locator('strong').inner_text())
        if motif!='fallback':
            expect(page.locator('main')).to_have_attribute('data-motif',motif)
        else:
            assert page.locator('main').get_attribute('data-motif') in (None,'','fallback')
        assert page.evaluate('document.getAnimations().length')==0
        illustrations.add(page.screenshot(clip={'x':825,'y':72,'width':375,'height':155}))
        snap('home-art-'+motif)
    assert len(illustrations)==7, f'Only {len(illustrations)} distinct browser illustrations'
    page.goto(url+'?profile=mixed&design=still&media=demo')
    for key,role,caption in [('film','backdrop','2025 · Adventure'),('music','cover','2023 · Ambient')]:
        page.locator(f'[data-id="{key}"]').focus()
        expect(page.locator('main')).to_have_attribute('data-media-art',role)
        expect(page.locator('.hero')).to_contain_text(caption)
        focused(key)
        snap('home-media-'+key)
    page.evaluate('''()=>{for(const key of ['film','music','desk'])
      document.querySelector(`[data-id="${key}"]`).focus()}''')
    focused('desk')
    expect(page.locator('.ozma-media')).to_have_count(0)
    expect(page.locator('.hero')).not_to_contain_text('Adventure')
    media_requests.clear()
    page.goto(url+'?profile=mixed&design=still&media=demo&audience=shared&start=film')
    focused('music')
    assert media_requests == ['/tv-home/media-music.json'],media_requests
    expect(page.locator('main')).to_have_attribute('data-media-art','cover')
    expect(page.locator('main')).not_to_contain_text('Adventure')
    page.goto(url+'?profile=mixed&design=still&media=demo&seek=demo')
    focused('film')
    film=page.locator('[data-id="film"]')
    expect(page.locator('main')).to_have_attribute('data-media-art','backdrop')
    page.keyboard.press('Enter')
    expect(film).to_have_attribute('aria-valuenow','3720')
    page.keyboard.press('PageDown')
    expect(film).to_have_attribute('aria-valuenow','4000')
    expect(page.locator('main')).to_contain_text('Above the clouds')
    expect(page.locator('img[data-preview-asset]')).to_have_attribute('data-preview-asset','5'.zfill(64))
    expect(page.locator('.hero')).to_contain_text('38:00 left')
    snap('seek-preview')
    strip = page.locator('.scrub-strip')
    expect(strip.locator('img').first).to_be_visible()
    assert 1 <= strip.locator('img').count() <= 3
    strip.locator('.scrub-thumbnail').first.click()
    expect(page.locator('.hero')).to_contain_text('38:00 left')
    page.locator('.scrub-original').click()
    expect(film).to_have_attribute('aria-valuenow','3720')
    film.focus()
    page.keyboard.press('PageDown')
    page.keyboard.press('ArrowUp')
    expect(film).to_have_attribute('aria-valuenow','4001')
    page.keyboard.press('r')
    expect(film).to_have_attribute('aria-valuenow','3720')
    expect(page.locator('.hero')).to_contain_text('38:00 left')
    rail=film.locator('.adjust-track').bounding_box()
    x,y=rail['x']+rail['width']/2,rail['y']+rail['height']/2
    page.mouse.move(x,y)
    page.mouse.down()
    page.mouse.move(x,y+rail['height']+10)
    page.mouse.move(x+12,y+rail['height']+10)
    expect(film.locator('.adjust-track')).to_have_attribute('data-fine','true')
    page.mouse.up()
    assert 3000 < int(film.get_attribute('aria-valuenow')) <= 3013
    expect(page.locator('img[data-preview-asset]')).to_have_attribute('data-preview-asset','4'.zfill(64))
    expect(page.locator('.hero')).to_contain_text('38:00 left')
    page.keyboard.press('Escape')
    focused('film')
    expect(page.locator('img[data-preview-asset]')).to_have_count(0)
    page.keyboard.press('Enter')
    expect(film).to_have_attribute('aria-valuenow','3720')
    page.keyboard.press('ArrowRight')
    expect(film).to_have_attribute('aria-valuenow','3725')
    page.keyboard.press('PageDown')
    page.keyboard.press('Enter')
    expect(page.locator('main')).to_have_attribute('data-manipulation','acknowledged')
    expect(page.locator('.hero')).to_contain_text('38:00 left')
    expect(page.locator('main')).to_have_attribute('data-manipulation','confirmed')
    expect(page.locator('.hero')).to_contain_text('33:20 left')
    snap('seek-confirmed')
    page.keyboard.press('Escape')
    focused('film')
    page.keyboard.press('c')
    expect(page.locator('#media-options')).to_be_visible()
    page.keyboard.press('ArrowRight')
    expect(page.locator('[name=representation_id] option')).to_have_count(1)
    page.keyboard.press('Escape')
    focused('film')
    # Mount the same component against a viewer-scoped SQLite catalogue.
    import tempfile
    sys.path.insert(0,str(HERE.parents[2]))
    from controller.tests.test_media_choices import offline_fixture, WORK, REQUEST, NOW, HD
    page.goto(url+'?profile=mixed&design=still&media=demo')
    focused('film')
    with tempfile.TemporaryDirectory() as temp:
        choices,index,_,_=offline_fixture(temp)
        results=[]
        def submit(payload):
            results.append(choices.submit('alice',WORK,REQUEST,payload,at=NOW))
            return results[-1] is not None
        page.expose_function('validateFixture',submit)
        view=choices.project('alice',WORK,REQUEST,at=NOW)
        page.evaluate('''async view=>{
          const {mountMediaOptions}=await import('./media-options.js');
          window.removePicker=mountMediaOptions(document.querySelector('main'),document.querySelector('[data-id=film]'),
            {project:()=>view,submit:window.validateFixture});
        }''',view)
        page.keyboard.press('c')
        expect(page.locator('[name=edition_id]')).to_be_focused()
        for key in ('ArrowDown','ArrowDown','ArrowRight','ArrowDown','ArrowRight'):
            page.keyboard.press(key)
        snap('edition-tracks')
        page.locator('#media-options button[type=submit]').click()
        expect(page.locator('#media-options')).to_be_hidden()
        focused('film')
        assert results[-1].representation==HD and results[-1].audio_track_id=='private-b'
        assert results[-1].subtitle_track_id=='private-a'
        page.keyboard.press('c')
        index.revoke_offer_grant('alice','grant-'+HD.source,at=NOW)
        page.locator('#media-options button[type=submit]').click()
        expect(page.locator('#media-options output')).to_contain_text('unavailable')
        assert results==[results[0],None]
        page.keyboard.press('Escape')
        page.evaluate('removePicker()')
    page.goto(url+'?profile=mixed&design=still')
    focused('film')
    page.locator('[data-id="lights"]').focus()
    expect(page.locator('main')).to_have_attribute('data-level','35')
    main=page.locator('main')
    tile=page.locator('[data-id="lights"]')
    page.keyboard.press('Enter')
    page.keyboard.press('End')
    expect(tile).to_have_attribute('aria-valuenow','100')
    page.keyboard.press('Escape')
    page.keyboard.press('Enter')
    expect(tile).to_have_attribute('aria-valuenow','35')
    track=tile.locator('.adjust-track').bounding_box()
    page.mouse.move(track['x']+5,track['y']+track['height']/2)
    page.mouse.down()
    page.mouse.move(track['x']+.75*track['width'],track['y']+track['height']/2,steps=6)
    page.mouse.up()
    expect(tile).to_have_attribute('aria-valuenow','75')
    expect(main).to_have_attribute('data-level','35')
    snap('adjust-preview')
    page.keyboard.press('Enter')
    expect(main).to_have_attribute('data-manipulation','acknowledged')
    expect(main).to_have_attribute('data-level','35')
    snap('adjust-accepted')
    expect(main).to_have_attribute('data-manipulation','confirmed')
    expect(main).to_have_attribute('data-level','75')
    expect(page.locator('.hero p')).to_have_text('Brightness: 75% · Warm')
    snap('adjust-confirmed')
    page.keyboard.press('Escape')
    focused('lights')
    page.locator('[data-id="desk"]').focus()
    expect(page.locator('.hero h1')).to_have_text('Studio desktop')
    assert page.locator('main').get_attribute('data-level') is None
    for outcome in ('rejected','uncertain'):
        page.goto(url+'?profile=mixed&start=lights&design=still&simulate='+outcome)
        focused('lights')
        for key in ('Enter','ArrowRight','Enter'): page.keyboard.press(key)
        expect(main).to_have_attribute('data-manipulation',outcome)
        expect(main).to_have_attribute('data-level','35')
        snap('adjust-'+outcome)
    page.goto(url+'?profile=mixed&artwork=off')
    focused('film')
    expect(page.locator('.hero')).to_be_visible()
    expect(page.locator('.sky')).to_be_hidden()
    expect(page.locator('.activity-art')).to_have_count(0)
    snap('home-text-only')
    page.goto(url+'?profile=mixed&design=still&composition=grid')
    focused('film')
    expect(page.locator('.hero')).to_be_hidden()
    assert page.locator('main button').evaluate_all('nodes=>nodes.map(n=>n.dataset.id)')==reference
    snap('look-grid')
    page.keyboard.press('ArrowRight')
    focused('music')
    # A shared display must never amplify the previous viewer's private item.
    page.goto(url+'?profile=mixed&composition=feature&audience=shared&start=film')
    focused('music')
    expect(page.locator('.hero h1')).to_have_text('Evening radio')
    expect(page.locator('main')).to_have_attribute('data-motif','audio')
    expect(page.locator('main')).not_to_contain_text('Beyond the ridge')
    page.keyboard.press('ArrowRight')
    focused('discover')
    expect(page.locator('.hero h1')).to_have_text('Discover')
    snap('shared-selection')
    samples = {}
    for design in ('baseline','still','fluid'):
        page.goto(url+'?profile=mixed&design='+design)
        focused('film')
        expect(page.locator('main')).to_have_attribute('data-design',design)
        snap('home-'+design)
        trace = page.evaluate('''async () => {
          const frames=[], response=[], counts=[];
          let last, start;
          const frame = () => new Promise(resolve=>requestAnimationFrame(t=>{
            if (last !== undefined) frames.push(t-last);
            last=t;
            resolve();
          }));
          document.addEventListener('focusin',()=>response.push(performance.now()-start),true);
          await frame();
          for(let i=0;i<24;i++) {
            start=performance.now();
            document.activeElement.dispatchEvent(new KeyboardEvent('keydown',{
              key:i%2?'ArrowLeft':'ArrowRight',bubbles:true,cancelable:true
            }));
            if(document.activeElement.dataset.id !== (i%2?'film':'music')) throw Error('Lost focus during reversal');
            counts.push(document.getAnimations().length);
            await frame();
          }
          return {frames,response,counts};
        }''')
        assert len(trace['response']) == 24
        if design == 'still': assert not any(trace['counts']), trace
        if design == 'fluid': assert any(trace['counts']), trace
        page.wait_for_function('document.getAnimations().length === 0',timeout=2500)
        focused('film')
        if design != 'baseline':
            expect(page.locator('main')).to_have_attribute('data-motif','cinema')
        def stats(values):
            ordered=sorted(values)
            return {k:round(ordered[i],3) for k,i in [('p50',11),('p95',22),('max',23)]}
        samples[design] = dict(focus_ms=stats(trace['response']),frame_interval_ms=stats(trace['frames']),
                               peak_animations=max(trace['counts']),reversals=len(trace['response']))
    # Seek a deterministic mid-transition pose, independently of benchmark samples.
    page.keyboard.press('ArrowRight')
    focused('music')
    page.wait_for_function('document.querySelector(".hero").getAnimations().length > 0',timeout=2000)
    page.evaluate('''() => {
      for(const animation of document.querySelector('.hero').getAnimations()) {
        animation.pause(); animation.currentTime = animation.effect.getTiming().duration * .25;
      }
    }''')
    if len(sys.argv)>1:
        page.screenshot(path=Path(sys.argv[1])/'home-reveal.png')
    page.keyboard.press('ArrowLeft')
    focused('film')
    page.keyboard.press('ArrowRight')
    page.emulate_media(reduced_motion='reduce')
    page.wait_for_function('document.getAnimations().length === 0',timeout=1500)
    page.keyboard.press('ArrowLeft')
    focused('film')
    assert page.evaluate('document.getAnimations().length') == 0
    page.goto(url+'?profile=mixed')
    page.locator('[data-id=custom]').click()
    page.locator('[name=profile]').select_option('favourites')
    page.locator('[name=persist]').click()
    expect(page.locator('main')).to_have_attribute('data-profile','favourites')
    for audience in ('guest','shared'):
        page.goto(url+'?audience='+audience)
        expect(page.locator('main')).not_to_have_attribute('data-profile','favourites')
        page.locator('[data-id=custom]').click()
        expect(page.locator('[name=persist]')).to_be_hidden()
        expect(page.locator('[name=forget]')).to_be_hidden()
        expect(page.locator('[name=tactile]')).to_be_hidden()
        expect(page.locator('[name=sound]')).to_be_hidden()
    page.goto(url)
    expect(page.locator('main')).to_have_attribute('data-profile','favourites')
    page.locator('[data-id=custom]').click()
    page.locator('[name=forget]').click()
    expect(page.locator('main')).not_to_have_attribute('data-profile','favourites')
    if len(sys.argv)>1:
        (Path(sys.argv[1])/'interaction.json').write_text(json.dumps(samples,indent=2)+'\n')
    assert not errors, errors
    browser.close()
    print('TV Home checks passed')
