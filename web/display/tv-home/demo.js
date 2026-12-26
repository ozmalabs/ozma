import {mountHome} from './home.js';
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
const watch = {title:'Continue & explore',items:['film','music','desk','discover']};
const apps = {title:'Apps & inputs',items:['app:moonfin','app:youtube','app:kodi','hdmi','stock','custom']};
const room = {title:'Room & tasks',items:['timer','job','lights','audio']};
const presets = {lounge:[watch,apps,room],desk:[room,watch,apps],quiet:[apps]};
let saved = {};
try { saved = JSON.parse(localStorage.getItem('ozma.home.preview.v1')) || {}; } catch {}
function profile(value) { return Object.hasOwn(presets,value) ? value : 'lounge'; }
const mode = profile(params.get('profile') || saved.profile);
const desk = mode === 'desk';
const layout = {room:desk?'Studio · Preview':'Lounge · Preview',
  theme:params.get('theme') || (desk?'cool':mode==='quiet'?'plain':'dusk'),
  rows:presets[mode],start:desk?'desk':mode==='quiet'?'app:moonfin':'film'};
if (!params.has('profile') && layout.rows.some(r=>r.items.includes(saved.start))) layout.start=saved.start;
let seconds = 252, percent = 68;
const activities = [
  ['film','Beyond the ridge','Moonfin · 38 min left','Continue in Moonfin','#684455',62],
  ['music','Evening radio','Kitchen · Playing','Listen here','#234d53'],
  ['desk','Studio desktop','Workstation · Connected','Return to desktop','#394570'],
  ['hdmi','HDMI 1','Console · Ready','Switch input'],
  ['timer','Oven timer','4:12 remaining','Add a minute'],
  ['job','Video export','68% complete','View progress','#24434b',68],
  ['lights','Lighting','Warm · 35%','Dim lights'],
  ['audio','Sound','Lounge speakers','Choose output'],
  ['custom','My home','Change layout','Personalise'],
  ['discover','Discover','Pick a time limit','Find something to watch','#5b3c51'],
].map(([id,label,detail,category,color,progress]) => ({id,label,detail,category,color,progress,
  run:()=>{
    if (id === 'custom') {edit(); return 'acknowledged';}
    if (id === 'discover') {openDiscovery(); return 'acknowledged';}
    if (id === 'timer') {seconds+=60; updateTimer(); return 'acknowledged';}
    if (id === 'film') return catalog.launch('moonfin');
    if (id === 'lights') {home.update('lights',{detail:'Warm · 15%'});return 'acknowledged';}
    return 'unavailable';
  }}));
const dialog = document.querySelector('dialog');
const form = dialog.querySelector('form');
const preset = form.elements.profile;
const start = form.elements.start;
function choices() {
  const ids = presets[preset.value].flatMap(row=>row.items).filter(id=>id!=='custom');
  start.replaceChildren(...ids.map(id=>new Option(activities.find(a=>a.id===id)?.label ||
    allowlist.find(a=>'app:'+a.key===id)?.label || 'TV Home',id)));
  start.value = ids.includes(layout.start) ? layout.start : ids[0];
}
function edit() {
  preset.value=mode;
  choices();
  form.elements.still.checked = !motion;
  dialog.showModal();
}
preset.onchange = choices;
form.onsubmit = event => {
  if (event.submitter?.value==='cancel') return;
  event.preventDefault();
  try {
    localStorage.setItem('ozma.home.preview.v1',JSON.stringify({profile:preset.value,start:start.value,still:form.elements.still.checked}));
    location.replace(location.pathname);
  } catch { dialog.querySelector('output').textContent='Could not save on this device.'; }
};
dialog.onkeydown = event => {
  if (!['ArrowLeft','ArrowRight','ArrowUp','ArrowDown'].includes(event.key)) return;
  event.preventDefault();
  const controls = [...form.querySelectorAll('select,input,button')];
  const delta = ['ArrowLeft','ArrowUp'].includes(event.key)?-1:1;
  if (event.target.tagName==='SELECT' && ['ArrowLeft','ArrowRight'].includes(event.key)) {
    const field=event.target;
    field.selectedIndex=Math.min(field.length-1,Math.max(0,field.selectedIndex+delta));
    if(field===preset) choices();
  } else controls[controls.indexOf(event.target)+delta]?.focus();
};
const motion = params.get('motion')!=='off' && !saved.still;
const home = mountHome(document.querySelector('main'), {catalog,activities,layout,motion});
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
let votes = {}, recent = [], budget = 30;
function openDiscovery() {
  message.textContent = 'Preview · Choices stay in this tab. Pick a title to simulate opening it.';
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
  for (const item of shortlist(library,{minutes:budget,votes,recent,variant})) {
    const row=document.createElement('div');
    row.className='row';
    row.innerHTML='<button><strong></strong><span></span></button><button>More like this</button><button>Hide</button>';
    const [pick,like,hide]=row.children;
    pick.firstChild.textContent=item.label;
    pick.lastChild.textContent=`${item.minutes} min · ${item.why}`;
    pick.onclick=()=>{
      recent=[item.topic,...recent].slice(0,3);
      message.textContent=`Preview · Selected ${item.label}. Close when you’re done.`;
    };
    like.onclick=()=>{
      votes[item.id]='like';
      message.textContent=`More ${item.topic} next time.`;
    };
    hide.onclick=()=>{
      votes[item.id]='hide';
      pick.firstChild.textContent='Hidden'; pick.lastChild.textContent='';
      pick.disabled=like.disabled=true;
      hide.textContent='Undo';
      hide.onclick=()=>{delete votes[item.id]; rebuild(); explore.querySelector('[aria-pressed=true]').focus();};
      message.textContent='Hidden from future suggestions.';
    };
    picks.append(row);
  }
  if (!picks.children.length) picks.textContent='No matches. Try another length or return home.';
}
explore.querySelector('#done').onclick=()=>explore.close();
explore.querySelector('#reset').onclick=()=>{votes={};recent=[];rebuild();message.textContent='Choices cleared.';};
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
