"""Pass an actual controller snapshot into the browser Display renderer, offline."""
from pathlib import Path
import sys
import tempfile

from playwright.sync_api import sync_playwright

DISPLAY = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(DISPLAY.parents[1]))
from controller.tv_home import build_tv_home
from controller.mesh_hci import build_surface
import json
from media_fixture import fixture as media_sample


def check(browser,touch=False,reading=None):
    page = browser.new_page(service_workers='block',has_touch=touch)
    origin = 'https://projection.invalid/'
    resources = {origin+file: DISPLAY/file for file in ('protocol.js','client.js','interaction-motion.js','interaction-appearance.js','interaction-composition.js','activity-art.js')}
    errors = []
    resources[origin+'tv-home/manipulation.js'] = DISPLAY/'tv-home/manipulation.js'
    resources[origin+'media-exploration.js'] = DISPLAY/'media-exploration.js'
    for name in ('media-options.css','media-options.js','dial.css'):
        resources[origin+'tv-home/'+name] = DISPLAY/'tv-home'/name
    page.on('pageerror',lambda error: errors.append(str(error)))
    page.on('websocket',lambda _: errors.append('Unexpected socket'))

    def route(request):
        url = request.request.url
        if url == origin:
            # Intentionally omit connect-form so the adapter never opens a connection.
            ids = 'screen empty-state definition-meta stats fields-empty fields-table fields-body log'
            request.fulfill(content_type='text/html',body=''.join(f'<div id="{id}"></div>' for id in ids.split()))
        elif url in resources:
            request.fulfill(path=resources[url])
        else:
            errors.append(url)
            request.abort()

    page.route('**/*',route)
    page.goto(origin)
    page.evaluate('''async () => {
      window.observed = [];
      const animate = Element.prototype.animate;
      Element.prototype.animate = function(frames, timing) {
        const animation = animate.call(this,frames,timing);
        animation.pause();
        observed.push(animation);
        return animation;
      };
      const client = await import('./client.js');
      window.render = client.renderDefinition;
      window.update = client.applyDataUpdate;
    }''')
    def present(**options):
        definition = build_tv_home('gaming',action_ids={'hdmi':1,'stock':2,'pc':3,'audio':4},**options)['definition']
        page.evaluate('definition => render({definition, id: definition.id, version: definition.version})',definition)
        return {field['key']:field['id'] for field in definition['fields']}

    present()
    page.wait_for_function('observed.length === 3 && document.querySelector("[data-ozma-palette=cool]")',timeout=3000)
    card = page.locator('[data-action-id="1"]')
    assert card.evaluate('el=>getComputedStyle(el).borderRadius') == '2px'
    card.focus()
    card.press('Enter')
    assert page.evaluate('observed.map(a=>a.effect.getTiming().duration)') == [112,126,140,110,90]
    present(reduced_motion=True,look='evening')
    page.wait_for_selector('[data-ozma-palette=warm]',state='attached')
    assert card.evaluate('el=>getComputedStyle(el).borderRadius') == '16px'
    assert not page.locator('[data-ozma-palette=cool]').count()
    card.focus()
    assert page.evaluate('observed.length === 5 && observed.every(a=>a.playState==="idle")')
    fields = present(composition='feature',start='pc',reduced_motion=True)
    page.wait_for_selector('.ozma-feature',state='attached')
    def update(values):
        page.evaluate('values => update({values})',
                      [dict(fieldId=fields[key],value=value) for key,value in values.items()])
    update({'pc.label':'Studio PC','pc.detail':'Ready','hdmi.label':'Console','hdmi.detail':'Standby'})
    title = page.locator('.ozma-feature-title')
    detail = page.locator('.ozma-feature-detail')
    assert title.text_content() == 'Studio PC',title.text_content()
    panel = page.locator('.ozma-feature')
    assert panel.get_attribute('data-motif') == 'play'
    assert not page.locator('#screen :focus').count()
    page.locator('[data-action-id="4"]').focus()
    assert panel.get_attribute('data-motif') == 'audio'
    card.focus()
    assert title.text_content() == 'Console'
    update({'hdmi.detail':'Running'})
    assert detail.text_content() == 'Running' and card.evaluate('el=>el===document.activeElement')
    assert panel.get_attribute('data-motif') == 'play'
    present(composition='grid',reduced_motion=True)
    assert not page.locator('.ozma-feature').count()
    assert 'Studio PC' not in page.locator('#screen').inner_text()
    # Recompose a live activity with a new wire action. Keep keyboard focus
    # only across a matching incarnation and capability, never by card position.
    spec = json.loads((DISPLAY/'tv-home/profiles.json').read_text())
    def recompose(identity, number):
        snap = build_surface(spec, 'mixed', action_ids={'stock':2, 'lights':number},
            activity_ids={'lights':identity, 'timer':'b'*32}, audience='solo', reduced_motion=True,
            live={'lights':{'level':35}, 'timer':{'level':60}}, version=number)
        definition = snap['definition']
        definition['meta']['ozma_ir']['appearance']['hierarchy'] = 'instrument'
        page.evaluate('definition => render({definition,id:definition.id,version:definition.version})',definition)
        nonlocal fields
        fields = {field['key']:field['id'] for field in definition['fields']}
        update(snap['values'])
        page.wait_for_selector('.ozma-feature',state='attached')
        assert set(page.locator('.activity-mode').all_text_contents()) == {'Viewing only','Controls available'}
        assert identity not in page.locator('#screen').inner_html()
    recompose('a'*32, 7)
    page.locator('[data-action-id="7"]').focus()
    assert '35%' in title.text_content(), title.text_content()
    recompose('a'*32, 8)
    assert page.locator('[data-action-id="8"]:focus').count()
    recompose('c'*32, 9)
    assert not page.locator('#screen :focus').count()
    page.add_style_tag(content='''body{margin:0;background:#10151f;--bg-panel:#141c2b;--border:#303947;
      --text:#fff;--text-muted:#c9cdda;--accent:#fdc48c;--radius:16px;font-family:system-ui}''')
    keys = {'timer':73,'lights':18,'job':91,'stock':2}
    snapshot = build_tv_home('mixed',audience='solo',action_ids=keys,live={k:{'level':0} for k in keys},
                             reduced_motion=True,start='timer')
    fields = {f['key']:f['id'] for f in snapshot['definition']['fields']}
    page.evaluate('definition => render({definition,id:definition.id,version:definition.version})',snapshot['definition'])
    page.wait_for_selector('.ozma-feature',state='attached')
    update(snapshot['values'])
    for key,kind in [('timer','remaining'),('lights','brightness'),('job','progress')]:
        tile = page.locator(f'[data-action-id="{keys[key]}"]')
        tile.focus()
        regions = set()
        for value in (0,50,100):
            update({key+'.level':value})
            assert panel.get_attribute('data-level') == str(value), (kind,value,panel.inner_text())
            assert tile.evaluate('el=>document.activeElement===el')
            regions.add(panel.locator('.activity-art svg').screenshot())
            if len(sys.argv)>1:
                panel.screenshot(path=Path(sys.argv[1])/f'browser-{kind}-{value}.png')
        assert len(regions)==3, f'Static browser {kind} artwork'
        for bad in (None,False,'50',-1,101,0.5):
            update({key+'.level':bad})
            assert panel.get_attribute('data-level') is None
    page.locator('[data-action-id="2"]').focus()
    assert panel.get_attribute('data-level') is None
    from controller.tests.test_mesh_manipulation import Manipulations
    fixture = Manipulations()
    fixture.setUp()
    fixture.setup_link('lights','brightness',presets=lambda seat,slot:[
        dict(label='Reading',value=80),dict(label='Evening',value=30),dict(label='Night',value=5)])
    snapshot = fixture.mesh.surface('panel')
    fields = {f['key']:f['id'] for f in snapshot['definition']['fields']}
    page.evaluate('definition => render({definition,id:definition.id,version:definition.version})',snapshot['definition'])
    update(snapshot['values'])
    tile=page.locator('[data-action-id="41"]')
    page.wait_for_selector('[data-adjustable]',timeout=3000)
    page.wait_for_function('document.querySelector("link[data-ozma-dial]")?.sheet')
    capture=len(sys.argv)>1 and not touch
    if capture:
        from io import BytesIO
        from PIL import Image
        page.add_style_tag(path=DISPLAY/'style.css')
        page.add_style_tag(content='body>div:not(#screen,.ozma-expansion){display:none} #screen{padding:2rem}')
        page.locator('#screen').evaluate('el=>el.classList.add("screen")')
        frames, delays = [], []
        def record(delay):
            with Image.open(BytesIO(page.screenshot())) as image:
                frames.append(image.resize((800,450),Image.Resampling.LANCZOS))
            delays.append(delay)
        def transition_frames():
            duration=shell.evaluate('el=>el.getAnimations()[0].effect.getTiming().duration')
            for step in range(8):
                shell.evaluate('''(el,t)=>{
                  el.getAnimations()[0].currentTime=t;
                  for(const child of document.querySelectorAll('dialog[open] > section,.dial-illustration'))
                    for(const a of child.getAnimations()) a.currentTime=t;
                }''',duration*step/8)
                record(round(duration*(step+1)/8)-round(duration*step/8))
        tile.focus()
        record(600)
    tile.press('Enter')
    slider=page.locator('input[type=range]')
    assert slider.input_value()=='35'
    shell=page.locator('.ozma-expansion')
    assert shell.count()==1 and slider.evaluate('el=>el===document.activeElement')
    assert shell.evaluate('''el=>{
      const a=el.getAnimations()[0];
      a.currentTime=0;
      const card=document.querySelector('[data-action-id="41"]').getBoundingClientRect();
      const start=el.getBoundingClientRect();
      a.currentTime=a.effect.getTiming().duration/2;
      return ['left','top','width','height'].every(k=>Math.abs(card[k]-start[k])<1);
    }''')
    dial_motion = '''()=>{for(const child of document.querySelectorAll('dialog[open] > section,.dial-illustration'))
        for(const a of child.getAnimations()) a.currentTime=a.effect.getTiming().duration*.5;}'''
    illustration=page.locator('.dial-illustration')
    assert illustration.evaluate('''el=>{
      const a=el.getAnimations()[0];a.currentTime=0;
      const source=document.querySelector('.ozma-feature .activity-art').getBoundingClientRect();
      const initial=el.getBoundingClientRect();
      return Math.abs(initial.x+initial.width/2-source.x-source.width/2)<1 &&
        Math.abs(initial.y+initial.height/2-source.y-source.height/2)<1;
    }''')
    page.evaluate(dial_motion)
    if capture:
        page.screenshot(path=Path(sys.argv[1])/'browser-dial-expansion.png')
        transition_frames()
    slider.press('ArrowRight')
    assert not shell.count()
    assert slider.input_value()=='36' and panel.get_attribute('data-level')=='35'
    dial = page.locator('.ozma-dial')
    face = dial.locator('.dial-face')
    page.wait_for_function('getComputedStyle(document.querySelector(".ozma-dial")).display==="grid"')
    bounds = face.bounding_box()
    def point(x,y):
        return (bounds['x']+x*bounds['width'],bounds['y']+y*bounds['height'])
    if touch:
        page.touchscreen.tap(*point(.9,.5))
    else:
        page.mouse.move(*point(.5,.1))
        page.mouse.down()
        page.mouse.move(*point(.9,.5),steps=8)
        page.mouse.up()
    assert abs(int(slider.input_value())-83)<=1 and panel.get_attribute('data-level')=='35', (slider.input_value(),bounds,errors)
    assert illustration.get_attribute('data-level')==slider.input_value()
    assert dial.locator('.dial-presets button').count()==3
    dial.get_by_role('button',name='Evening, 30%').click()
    assert slider.input_value()=='30' and panel.get_attribute('data-level')=='35'
    slider.press('PageUp')
    assert slider.input_value()=='80'
    assert dial.locator('.dial-presets button').first.get_attribute('aria-pressed')=='true'
    assert not panel.locator('.activity-art').is_visible()
    if len(sys.argv)>1:
        dial.screenshot(path=Path(sys.argv[1])/'browser-light-dial.png')
    if capture: record(950)
    slider.press('Escape')
    assert tile.evaluate('el=>el===document.activeElement')
    assert panel.locator('.activity-art').is_visible()
    assert shell.count()==1 and shell.evaluate('el=>getComputedStyle(el).pointerEvents==="none"')
    if capture:
        transition_frames()
        shell.evaluate('el=>el.getAnimations()[0].finish()')
        page.wait_for_selector('.ozma-expansion',state='detached')
        record(650)
        frames[0].save(Path(sys.argv[1])/'browser-dial-motion.webp',save_all=True,
                       append_images=frames[1:],duration=delays,loop=1,quality=90,method=2)
    tile.press('Enter')
    assert shell.count()==1
    page.emulate_media(reduced_motion='reduce')
    page.wait_for_selector('.ozma-expansion',state='detached')
    slider.press('Escape')
    assert not shell.count()
    tile.press('Enter')
    assert not shell.count()
    page.emulate_media(reduced_motion='no-preference')
    assert slider.input_value()=='35'
    slider.press('ArrowRight')
    slider.press('Enter')
    page.wait_for_selector('[data-manipulation=rejected]',timeout=2000)
    assert panel.get_attribute('data-level')=='35'
    fixture.setup_link('timer','duration')
    snapshot=fixture.mesh.surface('panel')
    fields={f['key']:f['id'] for f in snapshot['definition']['fields']}
    page.set_viewport_size({'width':375,'height':760})
    page.evaluate('definition=>render({definition,id:definition.id,version:definition.version})',snapshot['definition'])
    update(snapshot['values'])
    assert not dial.count()
    page.wait_for_selector('[data-adjustable]')
    tile.press('Enter')
    assert shell.count()==1
    page.evaluate('window.dispatchEvent(new Event("resize"))')
    assert not shell.count()
    slider.press('ArrowUp')
    assert slider.input_value()=='360'
    bounds=face.bounding_box()
    if touch:
        page.touchscreen.tap(*point(.5,.1))
    else:
        page.mouse.click(*point(.5,.1))
    assert abs(int(slider.input_value())-450)<=2,slider.input_value()
    assert slider.get_attribute('max')=='900'
    assert illustration.get_attribute('data-level')=='35'
    assert illustration.locator('circle').first.evaluate('el=>getComputedStyle(el).fill')=='none'
    update({'timer.level':22})
    assert illustration.get_attribute('data-level')=='22'
    assert dial.evaluate('el=>el.scrollWidth<=el.clientWidth && el.scrollHeight<=el.clientHeight')
    if len(sys.argv)>1:
        dial.screenshot(path=Path(sys.argv[1])/'browser-timer-dial.png')
    selected=slider.input_value()
    dial.locator('.dial-scale').click()
    assert slider.get_attribute('max')=='1800' and slider.input_value()==selected
    preset=dial.get_by_role('button',name='25 minutes',exact=True)
    if touch: preset.tap()
    else: preset.click()
    assert slider.input_value()=='1500' and preset.get_attribute('aria-pressed')=='true'
    assert illustration.get_attribute('data-level')=='22'
    if len(sys.argv)>1: dial.screenshot(path=Path(sys.argv[1])/'browser-timer-preset.png')
    slider.press('PageDown')
    assert slider.input_value()=='900'
    slider.press('PageUp')
    assert slider.input_value()=='1500'
    update({'timer.duration':305})
    assert '5:05' in dial.locator('.dial-current').text_content()
    slider.press('Escape')
    tile.press('Enter')
    assert slider.input_value()=='305'
    slider.press('Escape')
    page.set_viewport_size({'width':1280,'height':720})
    # Exercise the real editor against a local dispatch function, independently
    # of the offline Display client, whose socket is intentionally closed.
    awaitable = '''async definition=>{
      const {displayAdjustment}=await import('./tv-home/manipulation.js');
      const action=definition.actions.find(a=>a.id===41);
      const hint=definition.meta.ozma_ir.composition.adjustments['41'];
      const field=definition.fields.find(f=>f.key===hint.field);
      window.sent=[];
      window.editor=displayAdjustment(document.querySelector('[data-action-id="41"]'),action,hint,
        definition,new Map([[field.id,300]]),params=>{sent.push(params);return true;});
      editor.open();
    }'''
    page.evaluate(awaitable,snapshot['definition'])
    dial.locator('.dial-steps button').last.click()
    dial.get_by_role('button',name='25 minutes',exact=True).click()
    assert page.evaluate('sent')==[]
    dial.locator('.dial-actions button').last.click()
    assert page.evaluate('sent')==[{'duration':1500}]
    assert slider.is_disabled()
    page.evaluate('editor.dispose()')
    page.evaluate('''definition=>render({definition,id:definition.id,version:definition.version},
      {reducedMotion:true})''',snapshot['definition'])
    update(snapshot['values'])
    page.wait_for_selector('[data-adjustable]')
    tile.press('Enter')
    assert not shell.count() and illustration.locator('svg').count()==1
    slider.press('Escape')
    page.evaluate('''definition=>{
      definition.meta.ozma_ir.composition.artwork=false;
      render({definition,id:definition.id,version:definition.version});
    }''',snapshot['definition'])
    update(snapshot['values'])
    page.wait_for_selector('[data-adjustable]')
    tile.press('Enter')
    assert not illustration.locator('svg').count()
    assert shell.count()==1
    present(composition='grid',reduced_motion=True)
    assert not shell.count() and not dial.count()
    fixture.setup_link('film','seek')
    chapters=[dict(start_ms=0,end_ms=4000000,title='The ascent'),
              dict(start_ms=4000000,end_ms=6000000,title='Above the clouds')]
    from controller.media_preview_assets import review_fixture
    from controller.ozma_media import MediaId
    with review_fixture(subject=MediaId('fixture','movie','cut-a'),duration_seconds=6000) as (assets,scope,subject):
        snapshot=fixture.mesh.surface('panel',chapters_for=lambda identity,duration: chapters,
            previews_for=lambda identity,duration:assets.prepare(scope,identity,duration))
        rows=snapshot['definition']['meta']['ozma_ir']['composition']['adjustments']['41']['previews']
        assert len(rows)==3 and 'data:image' not in str(snapshot)
        decoded={r['asset']:list(assets.resolve(scope,subject,r['asset'])) for r in rows}
    page.evaluate('data=>window.fixtures=data',decoded)
    fields={f['key']:f['id'] for f in snapshot['definition']['fields']}
    page.evaluate('''definition=>render({definition,id:definition.id,version:definition.version},
        {resolvePreview:async key=>new Uint8Array(window.fixtures[key])})''',snapshot['definition'])
    update(snapshot['values'])
    page.wait_for_selector('[data-adjustable]',timeout=3000)
    tile.press('Enter')
    assert slider.input_value()=='3720'
    page.wait_for_selector(f'img[data-preview-asset="{rows[1]["asset"]}"]')
    strip = page.locator('.scrub-strip')
    assert strip.locator('.scrub-thumbnail').count() == 3
    if touch:
        strip.locator('.scrub-thumbnail').first.tap()
        assert slider.input_value() == '0'
        page.locator('.scrub-original').tap()
        assert slider.input_value() == '3720'
    slider.press('PageDown')
    assert slider.input_value()=='4000'
    page.wait_for_selector(f'img[data-preview-asset="{rows[2]["asset"]}"]')
    assert 'Above the clouds' in page.locator('#screen').inner_text()
    slider.press('Escape')
    assert not page.locator('img[data-preview-asset]').count()
    tile.press('Enter')
    assert slider.input_value()=='3720'
    present()
    assert not slider.count()
    assert not strip.count()
    if touch:
        assert not errors,errors
        page.close()
        return
    snapshot=build_tv_home('mixed',audience='solo',action_ids={'film':7,'music':9,'stock':1},
                           media_for=media_sample,reduced_motion=True)
    fields={f['key']:f['id'] for f in snapshot['definition']['fields']}
    page.evaluate('definition=>render({definition,id:definition.id,version:definition.version})',snapshot['definition'])
    update(snapshot['values'])
    page.wait_for_selector('.ozma-feature[data-media-art=backdrop]')
    for key,number,role in [('film',7,'backdrop'),('music',9,'cover')]:
        page.locator(f'[data-action-id="{number}"]').focus()
        page.wait_for_selector(f'.ozma-feature[data-media-art={role}]')
        assert media_sample(key)['caption'] in panel.inner_text()
        if len(sys.argv)>1: panel.screenshot(path=Path(sys.argv[1])/f'browser-media-{key}.png')
    page.locator('[data-action-id="1"]').focus()
    assert not panel.locator('img').count() and 'Ambient' not in panel.inner_text()
    present(composition='grid')
    assert not page.locator('.ozma-media').count()
    from controller.media_preview_assets import feature_review_fixture
    from controller.media_presentation import catalogue_features
    with feature_review_fixture() as (index,repo,assets,scope,subject):
        media_for=catalogue_features(index,repo,scope,{'film':subject},assets=assets)
        snapshot=build_tv_home('mixed',action_ids={'film':7,'stock':1},audience='solo',media_for=media_for,
                               reduced_motion=True)
        fields={f['key']:f['id'] for f in snapshot['definition']['fields']}
        entry=snapshot['definition']['meta']['ozma_ir']['composition']['media']['7']
        assert 'data:image' not in str(snapshot) and 'artwork' not in entry
        page.expose_function('assetBytes',lambda handle:list(assets.resolve(scope,subject,handle) or b''))
        page.evaluate('''definition=>render({definition,id:definition.id,version:definition.version},
          {resolvePreview:async handle=>new Uint8Array(await assetBytes(handle))})''',snapshot['definition'])
        update(snapshot['values'])
        page.wait_for_selector(f'.ozma-feature[data-media-art="{entry["role"]}"]')
        assert panel.locator('img').evaluate('el=>el.naturalWidth>0')
        present(composition='grid')
        assert not page.locator('.ozma-media').count()
    from controller.media_display import bind_choices, CHOICE_SCHEMA
    from controller.tests.test_media_choices import offline_fixture, WORK, REQUEST, NOW
    from controller.appliance_publish import compile_example
    import tempfile
    with tempfile.TemporaryDirectory() as directory:
        choices,_,_,_ = offline_fixture(directory)
        base = build_tv_home('mixed',audience='solo',action_ids={'film':7,'stock':1},reduced_motion=False)
        action = next(a for a in base['definition']['actions'] if a['id']==7)
        action.update(key='film:choices',label='Playback options',params_schema=CHOICE_SCHEMA)
        snapshot = bind_choices(base,7,choices.project('alice',WORK,REQUEST,at=NOW))
        compile_example(snapshot)
        fields={f['key']:f['id'] for f in snapshot['definition']['fields']}
        page.evaluate('definition=>render({definition,id:definition.id,version:definition.version})',snapshot['definition'])
        update(snapshot['values'])
        picker=page.locator('[data-action-id="7"][aria-haspopup="dialog"]')
        page.wait_for_function('document.querySelector("link[data-media-options]")?.sheet')
        picker.press('Enter')
        page.wait_for_selector('#media-options[open]')
        assert shell.count()==1
        shell.evaluate('el=>el.getAnimations()[0].finish()')
        page.wait_for_selector('.ozma-expansion',state='detached')
        page.keyboard.press('Escape')
        page.wait_for_selector('#media-options[open]',state='detached')
        assert shell.count()==1
        picker.press('Enter')
        page.wait_for_selector('#media-options[open]')
        page.keyboard.press('ArrowRight')
        assert not shell.count()
        assert page.locator('#media-options [name=representation_id] option').count()==1
        page.locator('#media-options [type=submit]').click()
        page.wait_for_function('document.querySelector("#media-options output").textContent.includes("unavailable")')
        present(composition='grid')
        assert not page.locator('#media-options').count()
    if reading:
        page.set_viewport_size({'width':1050,'height':650})
        for snapshot, name in zip(reading, ('reading','reading-result')):
            page.evaluate('definition=>render({definition,id:definition.id,version:1})',snapshot['definition'])
            screen = page.locator('#screen')
            assert 'Requested 10:00' in screen.inner_text()
            assert not screen.locator('[data-action-id]').count()
            if name == 'reading-result':
                assert 'Observed 9:59' in screen.inner_text() and '1 of 2 confirmed' in screen.inner_text().lower()
            if len(sys.argv)>1:
                screen.screenshot(path=Path(sys.argv[1])/f'{name}.png')
            page.set_viewport_size({'width':360,'height':720})
            assert screen.evaluate('el=>el.scrollWidth<=el.clientWidth')
            page.set_viewport_size({'width':1050,'height':650})
        from controller.tests.test_media_exploration import fixture, WORK
        from controller.tests.test_activity_participation import ParticipationTest
        from controller.activity_review import ParticipationReview
        station = ParticipationTest()
        station.setUp()
        link = station.left
        def participate():
            snap = link.mesh.surface(link.seat.endpoint)
            review = ParticipationReview(link,snap,current=lambda:True,destinations=['Studio'],ready=lambda _:True)
            page.evaluate('''([definition,controls])=>render({definition,id:definition.id,version:definition.version},
                {participation:{controls,submit:window.submitParticipation}})''', [snap['definition'],review.controls()])
            page.evaluate('values=>update({values})',[dict(fieldId=f['id'],value=snap['values'][f['key']])
                          for f in snap['definition']['fields']])
            return review
        page.expose_function('submitParticipation',lambda token: review.submit(token))
        review = participate()
        page.get_by_role('button',name='Join as participant').click()
        page.locator('.participation-controls output').get_by_text('Confirmed',exact=False).wait_for(timeout=3000)
        assert link.joined() and not link.binding
        assert link.attach(station.owner.acquire(link.seat,consent=True),consent=True)
        review = participate()
        assert 'Controller · Running in Workshop' in page.locator('#screen').inner_text()
        if len(sys.argv)>1:
            page.locator('#screen').screenshot(path=Path(sys.argv[1])/'participation.png')
        page.get_by_role('button',name='Move execution to Studio').click()
        page.wait_for_function("document.querySelector('.participation-controls output').textContent.startsWith('Confirmed')")
        assert station.moves == ['Studio']
        review = participate()
        page.get_by_role('button',name='Leave activity').click()
        page.wait_for_function("document.querySelector('.participation-controls output').textContent.startsWith('Confirmed')")
        assert not link.joined() and station.owner.destination == 'Studio'
        from controller.media_exploration import MediaExploration
        with tempfile.TemporaryDirectory() as directory:
            repo, links = fixture(directory)
            browse = MediaExploration(repo,'alice',WORK,current=lambda:True)
            page.expose_function('explore',browse.read)
            page.evaluate('''definition=>render({definition,id:definition.id,version:1},
                {exploreMedia: token => window.explore(token ?? null)})''',
                build_tv_home('mixed',action_ids={'stock':1},audience='solo',reduced_motion=True)['definition'])
            trigger = page.get_by_role('button',name='Explore connections')
            trigger.click()
            dialog = page.locator('dialog.media-exploration')
            child = dialog.get_by_role('button',name='Related · Field recordings')
            child.wait_for()
            if len(sys.argv)>1:
                dialog.screenshot(path=Path(sys.argv[1])/'connections.png')
            child.click()
            dialog.get_by_role('heading',name='Field recordings').wait_for()
            dialog.get_by_role('button',name='Back',exact=True).click()
            child.wait_for()
            repo.revoke('alice',WORK,links[0].link_id)
            child.click()
            dialog.get_by_text('Connections unavailable').wait_for()
            page.keyboard.press('Escape')
            assert trigger.evaluate('el=>el===document.activeElement')
            trigger.click()
            present(composition='grid')
            assert not dialog.count() and not trigger.count()
    assert not errors, errors
    print('Controller → browser Display reveal, focus, press and replacement veto passed')


if __name__ == '__main__':
    import asyncio
    from check_native_appearance import reading_views
    reading = asyncio.run(reading_views())
    with sync_playwright() as pw:
        browser = pw.firefox.launch()
        check(browser,reading=reading)
        check(browser,touch=True)
        browser.close()
