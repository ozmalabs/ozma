import {mountHome} from './home.js';
import {resolveLayout} from './layout.js';
import {createPreferences} from './preferences.js';
import {shortlist} from './discovery.js';
import {createVidaaCatalog} from '../appliance-catalog.js';

// Local fixtures only. No bridge, network, media or service access.
const allowlist = ['Moonfin','YouTube','Kodi'].map(label => ({key:label.toLowerCase(),label,appId:`demo-${label}`}));
const entries = allowlist.map(({appId,label}) => ({appId,appName:label,installed:true}));
let active = null;
const sdk = {
  me:{req:()=>({getData:(method, args)=>({result:method === 'getAppList' ? entries : entries.find(e=>e.appId===args.appId)})})},
  apc:{start:({appId})=>{active = appId; return true;}},
};
const catalog = createVidaaCatalog({sdk,allowlist,admitted:()=>true,
  source:{getCurrentAppSource:()=>({appId:active})},stockHome:()=>{active=null;return true;}});
const params = new URLSearchParams(location.search);
const variant = params.get('variant') === 'stable' ? 'stable' : 'adaptive';
const spec = await (await fetch('./profiles.json')).json();
const audience = ['shared','guest'].includes(params.get('audience')) ? params.get('audience') : 'solo';
const storageKey = `ozma.home.preview.v2.${audience}`;
let storage;
try { storage=localStorage; } catch {}
const preferences=createPreferences(storage,audience);
const temporary=createPreferences(null,'guest');
temporary.enable();
const choicesForPage=()=>preferences.enabled()?preferences:temporary;
let saved = {};
try { if(audience!=='guest') saved=JSON.parse(storage.getItem(storageKey))||{}; } catch {}
const layout=resolveLayout(spec,{...saved,audience,...(params.has('profile')?{profile:params.get('profile'),
  start:params.get('start'),sections:params.getAll('section')}: {})});
const mode=layout.mode;
let seconds = 252, percent = 68;
const activities=layout.rows.flatMap(row=>row.items).map(id=>({id,...spec.activities[id],
  color:{film:'#684455',music:'#234d53',desk:'#394570',discover:'#5b3c51',job:'#24434b'}[id],
  progress:{film:62,job:68}[id],category:{timer:'Add a minute',film:'Continue in Moonfin',desk:'Return to desktop'}[id],
  run:['weather','calendar','room'].includes(id)?null:()=>{
    if (id === 'custom') {edit(); return 'acknowledged';}
    if (id === 'discover') {openDiscovery(); return 'acknowledged';}
    if (id === 'timer') {seconds+=60; updateTimer(); return 'acknowledged';}
    if (id === 'film') return catalog.launch('moonfin');
    if (id === 'lights') {home.update('lights',{detail:'Warm · 15%'});return 'acknowledged';}
    home.update(id,{detail:'Selected · Simulation'});return 'acknowledged';
  }}));
const dialog = document.querySelector('dialog');
const form = dialog.querySelector('form');
const preset = form.elements.profile;
const start = form.elements.start;
const {first,second,remember}=form.elements;
for (const [key,p] of Object.entries(spec.profiles)) {
  preset.add(new Option(p.label,key));
  if (key!=='quiet') for (const field of [first,second]) field.add(new Option(p.rows[0].title,key));
}
preset.add(new Option('My mix','combine'));
remember.parentElement.hidden=audience==='guest';
function choices() {
  first.parentElement.hidden=second.parentElement.hidden=preset.value!=='combine';
  const next=resolveLayout(spec,{profile:preset.value,audience,sections:[first.value,second.value]});
  const ids=next.rows.flatMap(row=>row.items).filter(id=>id!=='custom');
  start.replaceChildren(...ids.map(id=>new Option(spec.activities[id].label,id)));
  start.value=mode===preset.value && ids.includes(layout.start)?layout.start:next.start;
}
function edit() {
  preset.value=mode;
  first.value=saved.sections?.[0] || 'mirror';second.value=saved.sections?.[1] || 'gaming';
  remember.checked=preferences.enabled();
  choices();
  form.elements.still.checked = !motion;
  dialog.showModal();
}
preset.onchange = first.onchange = second.onchange = choices;
form.onsubmit = event => {
  if (event.submitter?.value==='cancel') return;
  event.preventDefault();
  try {
    const settings={profile:preset.value,start:start.value,still:form.elements.still.checked,sections:[first.value,second.value]};
    const query=new URLSearchParams({audience,variant});
    if (audience==='guest') {
      query.set('profile',settings.profile);query.set('start',settings.start);
      for (const key of settings.sections) query.append('section',key);
      if(settings.still) query.set('motion','off');
    } else {
      if (!(remember.checked?preferences.enable():preferences.revoke())) throw Error('Storage unavailable');
      storage.setItem(storageKey,JSON.stringify(settings));
    }
    location.replace(`${location.pathname}?${query}`);
  } catch { dialog.querySelector('output').textContent='Could not save on this device.'; }
};
dialog.onkeydown = event => {
  if (!['ArrowLeft','ArrowRight','ArrowUp','ArrowDown'].includes(event.key)) return;
  event.preventDefault();
  const controls = [...form.querySelectorAll('select,input,button')].filter(el=>!el.closest('[hidden]'));
  if(event.target.type==='checkbox' && ['ArrowLeft','ArrowRight'].includes(event.key)) {
    event.target.checked=event.key==='ArrowRight';return;
  }
  const delta = ['ArrowLeft','ArrowUp'].includes(event.key)?-1:1;
  if (event.target.tagName==='SELECT' && ['ArrowLeft','ArrowRight'].includes(event.key)) {
    const field=event.target;
    field.selectedIndex=Math.min(field.length-1,Math.max(0,field.selectedIndex+delta));
    if(field!==start) choices();
  } else controls[controls.indexOf(event.target)+delta]?.focus();
};
const motion = params.get('motion')!=='off' && !saved.still;
const root=document.querySelector('main');
root.dataset.profile=mode;
const home = mountHome(root, {catalog,activities,layout,motion});
function rest() {
  if (!['quiet','mirror'].includes(mode)) return;
  root.dataset.rest='true';root.inert=true;
}
rest();
window.addEventListener('keydown',event=>{
  if (document.querySelector('dialog[open]')) return;
  if (root.inert && event.key==='Enter' && !event.repeat) {
    event.preventDefault();root.inert=false;delete root.dataset.rest;home.resume();
  } else if (event.key==='Escape') rest();
});
function updateTimer() {
  home.update('timer',{detail:seconds ? `${Math.floor(seconds/60)}:${String(seconds%60).padStart(2,'0')} remaining` : 'Ready'});
}
setInterval(()=>{
  seconds=Math.max(0,seconds-1);
  updateTimer();
  percent=Math.min(100,percent+1);
  home.update('job',{detail:percent===100?'Complete':`${percent}% complete`,progress:percent});
},1000);
window.addEventListener('pageshow',home.resume);

const library = [
  ['coast','The tide line',12,'nature'], ['wire','Inside the workshop',24,'craft'],
  ['orbit','Night sky',9,'science'], ['forest','A forest returns',27,'nature'],
  ['clay','Clay and fire',14,'craft'], ['ice','Ice cores',48,'science'],
].map(([id,label,minutes,topic])=>({id,label,minutes,topic,available:true}));
const explore = document.querySelector('#discover');
const picks = explore.querySelector('#picks');
const message = explore.querySelector('output');
let budget = 30;
function openDiscovery() {
  message.textContent = preferences.enabled() ? 'Preview · Remembering choices locally' : 'Preview · Choices stay in this page.';
  rebuild();
  explore.showModal();
  explore.querySelector('[aria-pressed=true]').focus();
}
function rebuild() {
  for (const b of explore.querySelectorAll('#budgets button')) {
    b.setAttribute('aria-pressed', String(parseInt(b.textContent,10) === budget));
    b.onclick = () => {budget=parseInt(b.textContent,10); rebuild();};
  }
  picks.replaceChildren();
  for (const item of shortlist(library,{minutes:budget,...choicesForPage().read(),variant})) {
    const row=document.createElement('div');
    row.className='row';
    row.innerHTML='<button><strong></strong><span></span></button><button>More like this</button><button>Hide</button>';
    const [pick,like,hide]=row.children;
    pick.firstChild.textContent=item.label;
    pick.lastChild.textContent=`${item.minutes} min · ${item.why}`;
    pick.onclick=()=>{
      choicesForPage().choose(item.topic);
      message.textContent=`Preview · Selected ${item.label}. Close when you’re done.`;
    };
    like.onclick=()=>{
      choicesForPage().vote(item.id,'like');
      message.textContent=`More ${item.topic} next time.`;
    };
    hide.onclick=()=>{
      choicesForPage().vote(item.id,'hide');
      pick.firstChild.textContent='Hidden'; pick.lastChild.textContent='';
      pick.disabled=like.disabled=true;
      hide.textContent='Undo';
      hide.onclick=()=>{choicesForPage().vote(item.id,null); rebuild(); explore.querySelector('[aria-pressed=true]').focus();};
      message.textContent='Hidden from future suggestions.';
    };
    picks.append(row);
  }
  if (!picks.children.length) picks.textContent='No matches. Try another length or return home.';
}
explore.querySelector('#done').onclick=()=>explore.close();
explore.querySelector('#reset').onclick=()=>{choicesForPage().reset();rebuild();message.textContent='Choices cleared.';};
explore.onkeydown=event=>{
  if (event.repeat && event.key==='Enter') {event.preventDefault();return;}
  if (!['ArrowLeft','ArrowRight','ArrowUp','ArrowDown'].includes(event.key)) return;
  event.preventDefault();
  const rows=[...explore.querySelectorAll('.row')];
  const row=rows.indexOf(event.target.parentElement);
  if (row<0) return;
  const col=[...rows[row].children].indexOf(event.target);
  const dy=Number(event.key==='ArrowDown')-Number(event.key==='ArrowUp');
  const dx=Number(event.key==='ArrowRight')-Number(event.key==='ArrowLeft');
  const cells=rows[row+dy]?.children;
  if (cells) {
    const cell=cells[Math.min(cells.length-1,col+dx)];
    (cell?.disabled ? cells[2] : cell)?.focus();
  }
};
