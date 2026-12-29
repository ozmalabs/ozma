"""Offline Firefox comparison of the real dial adapter with synthetic values."""
import json
from pathlib import Path
import sys

from playwright.sync_api import sync_playwright


DISPLAY = Path(__file__).resolve().parents[1]
ORIGIN = 'https://materials.invalid/'
FILES = {ORIGIN + name: DISPLAY / name for name in (
    'interaction-motion.js', 'activity-art.js', 'tv-home/manipulation.js', 'tv-home/dial.css')}
HTML = '''<!doctype html><link rel="stylesheet" data-ozma-dial href="tv-home/dial.css">
<style>body{background:#162c38}button#tile{margin:40px;padding:32px}
#art{position:absolute;right:40px;top:80px;width:240px;height:160px;pointer-events:none}</style>
<button id="tile">Adjust</button><div id="art"></div>'''

SETUP = '''async ({timer,mode})=>{
  const {displayAdjustment}=await import('./tv-home/manipulation.js');
  const {createMotion}=await import('./interaction-motion.js');
  const param=timer?'duration':'brightness';
  const hint={param,field:'reading',min:timer?1:0,max:timer?3600:100,step:1,unit:timer?'s':'%'};
  const action={id:1,key:param,params_schema:{[param]:'uint'}};
  const doc={fields:[{id:1,key:'reading',type:'uint'}],actions:[action]};
  const motion=createMotion({mode});
  const editor=displayAdjustment(tile,action,hint,doc,new Map([[1,35]]),
    ()=>{throw Error('unexpected dispatch')},null,motion.surface,
    ()=>({element:art,rect:art.getBoundingClientRect(),colors:[],level:.35}));
  tile.onclick=editor.open;
  window.shell=()=>document.querySelector('.ozma-expansion');
  window.pose=()=>[shell(),document.querySelector('.dial-illustration')||art].map(el=>{
    const {left,top,width,height}=el.getBoundingClientRect();
    return [left+width/2,top+height/2,Math.min(width,height)];
  }).flat();
  window.seek=()=>{for(const a of document.getAnimations()){
    a.pause();a.currentTime=a.effect.getTiming().duration*.42;
  }};
  window.escape=()=>document.activeElement.dispatchEvent(new KeyboardEvent('keydown',
    {key:'Escape',bubbles:true,cancelable:true}));
}'''


def check(browser, output, timer, mode):
    page = browser.new_page(service_workers='block', viewport={'width': 1200, 'height': 800})
    errors = []

    def route(request):
        url = request.request.url
        if url == ORIGIN:
            request.fulfill(content_type='text/html', body=HTML)
        elif url in FILES:
            request.fulfill(path=FILES[url])
        else:
            errors.append(url)
            request.abort()

    page.route('**/*', route)
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.goto(ORIGIN)
    page.evaluate(SETUP, {'timer': timer, 'mode': mode})
    name = ('timer' if timer else 'brightness') + '-' + mode
    if mode == 'fluid':
        pairs = page.evaluate('''()=>{
          tile.click();seek();const a=pose();escape();const b=pose();
          seek();const c=pose();tile.click();const d=pose();seek();return [[a,b],[c,d]];
        }''')
        for before, after in pairs:
            assert max(abs(x-y) for x, y in zip(before, after)) < 1, pairs
        page.screenshot(path=output / f'{name}-moving.png')
        page.evaluate('escape()')
        page.wait_for_selector('.ozma-expansion', state='detached')
    result = page.evaluate('''async ()=>{
      tile.click();const input=document.querySelector('input');
      const rect=input.getBoundingClientRect();
      const style=getComputedStyle(input.closest('dialog'));
      const first={animated:!!shell(),focused:document.activeElement===input,
        hit:document.elementFromPoint(rect.x+rect.width/2,rect.y+rect.height/2)===input,
        opaque:[...document.querySelectorAll('dialog > section')].every(s=>getComputedStyle(s).opacity==='1'),
        ink:style.color,material:style.backgroundImage};
      const start=performance.now();while(performance.now()-start<110){} // one missed frame budget
      await new Promise(requestAnimationFrame);
      if(shell()) throw Error('motion survived stalled frame');
      escape();tile.click();
      if(shell()) throw Error('motion restarted during recovery');
      return first;
    }''')
    assert result.pop('animated') == (mode == 'fluid')
    assert result['focused'] and result['hit'] and result['opaque'] and result['material'] != 'none'
    page.wait_for_selector('.ozma-expansion', state='detached')
    page.keyboard.press('ArrowRight')
    assert page.locator('input').input_value() == '36'
    page.screenshot(path=output / f'{name}.png')
    page.emulate_media(reduced_motion='reduce')
    page.keyboard.press('Escape')
    assert page.evaluate('()=>document.activeElement===tile && !shell()')
    assert not errors, errors
    page.close()
    return result


if __name__ == '__main__':
    output = Path(sys.argv[1])
    output.mkdir(exist_ok=True, parents=True)
    results = {}
    with sync_playwright() as pw:
        browser = pw.firefox.launch()
        for timer in (False, True):
            pair = {mode: check(browser, output, timer, mode) for mode in ('still', 'fluid')}
            assert pair['still'] == pair['fluid'], pair
            results['timer' if timer else 'brightness'] = pair
        browser.close()
    (output / 'materials.json').write_text(json.dumps(results, indent=2) + '\n')
    print('Firefox: brightness and timer reversals, first-frame controls and loaded still/fluid passed')
