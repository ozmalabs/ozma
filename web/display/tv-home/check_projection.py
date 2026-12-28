"""Pass an actual controller snapshot into the browser Display renderer, offline."""
from pathlib import Path
import sys

from playwright.sync_api import sync_playwright

DISPLAY = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(DISPLAY.parents[1]))
from controller.tv_home import build_tv_home


def check(browser):
    page = browser.new_page(service_workers='block')
    origin = 'https://projection.invalid/'
    resources = {origin+file: DISPLAY/file for file in ('protocol.js','client.js','interaction-motion.js','interaction-appearance.js','interaction-composition.js','activity-art.js')}
    errors = []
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
    assert not errors, errors
    print('Controller → browser Display reveal, focus, press and replacement veto passed')


if __name__ == '__main__':
    with sync_playwright() as pw:
        browser = pw.firefox.launch()
        check(browser)
        browser.close()
