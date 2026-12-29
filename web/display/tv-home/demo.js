import {mountHome} from './home.js';
import {resolveLayout} from './layout.js';
import {createPreferences,createWorkspace,createFeedbackPreferences} from './preferences.js';
import {browserFeedback,navigationFeedback} from './feedback.js';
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
const design = ['baseline','still'].includes(params.get('design')) ? params.get('design') : 'fluid';
const variant = params.get('variant') === 'stable' ? 'stable' : 'adaptive';
const spec = await (await fetch('./profiles.json')).json();
const audiences=params.getAll('audience');
const audience = !audiences.length ? 'solo' : audiences.length===1 && ['solo','shared'].includes(audiences[0])
  ? audiences[0] : 'guest';
const solo=audience==='solo';
let storage;
try { if (solo) storage=localStorage; } catch {}
const workspace=createWorkspace(storage,audience,spec);
const preferences=createPreferences(storage,audience);
const cues=createFeedbackPreferences(storage,audience);
const pageHides=new Set();
const config=params.has('profile')?{profile:params.get('profile'),start:params.get('start'),
  sections:params.getAll('section')}:workspace.read()??{};
const look=params.get('look')??config.look??'';
const composition=params.get('composition')??config.composition??'';
const artwork=params.has('artwork')?params.get('artwork')!=='off':config.artwork!==false;
const layout=resolveLayout(spec,{...config,audience,look,activity:params.get('activity'),
  composition,artwork,
  visibility:params.get('visibility')||config.visibility,adaptation:params.get('adaptation')||config.adaptation});
const mode=layout.mode;
const fixtureAssets=new Map();
// Opt-in public fixtures. Production hosts supply an already scoped projection.
if (params.get('media')==='demo' && artwork && layout.visibility==='home' &&
    layout.meta?.ozma_ir?.composition?.mode==='feature') {
  const keys=layout.rows.flatMap(row=>row.items).filter(id=>['film','music'].includes(id));
  const samples=await Promise.allSettled(keys.map(async id=>[id,await (await fetch(`./media-${id}.json`)).json()]));
  layout.media=Object.fromEntries(samples.filter(s=>s.status==='fulfilled').map(s=>s.value));
  for (const [key,item] of Object.entries(layout.media)) {
    const asset=(key==='film'?'a':'b').repeat(64);
    fixtureAssets.set(asset,Uint8Array.from(atob(item.artwork.split(',')[1]),c=>c.charCodeAt(0)));
    delete item.artwork;
    item.asset=asset;
  }
}
let seconds = 252, duration = 300, percent = 68, brightness = 35;
const scrub = params.get('media')==='demo' && params.get('seek')==='demo';
const filmLength=6000;
const chapters = ['First light','The crossing','Into the valley','The ascent','Above the clouds','Homeward']
  .map((title,i)=>({title,start_ms:i*1_000_000,end_ms:(i+1)*1_000_000}));
const previews=chapters.map(({start_ms,end_ms},i)=>({start_ms,end_ms,asset:(i+1).toString(16).padStart(64,'0')}));
async function resolvePreview(asset) {
  if (artwork && fixtureAssets.has(asset)) return fixtureAssets.get(asset);
  const i=previews.findIndex(p=>p.asset===asset);
  if (i<0 || !scrub || !artwork || audience!=='solo') return null;
  const response=await fetch(`./chapter-${i}.png`,{credentials:'omit',cache:'no-store'});
  return response.ok ? new Uint8Array(await response.arrayBuffer()) : null;
}
// The fixture separates a receipt from the subsequent owner observation.
// Only the observation changes the actual reading or countdown.
function adjustment(id) {
  const seek=scrub && id==='film';
  if (!seek && id!=='lights' && id!=='timer') return;
  const timer=id==='timer';
  const bounds=seek ? {min:0,max:filmLength,step:1,value:3720,unit:'s',chapters,...(artwork?{previews,resolvePreview}:{})}
    : timer ? {min:1,max:60,step:1,value:duration/60,unit:'min'}
    : {min:0,max:100,step:5,value:brightness,unit:'%'};
  return {...bounds,async request(value) {
    await new Promise(resolve=>setTimeout(resolve,110));
    if (!Number.isInteger(value) || value<bounds.min || value>bounds.max || (value-bounds.min)%bounds.step)
      return {status:'rejected'};
    const result=params.get('simulate');
    if (result==='rejected' || result==='uncertain') return {status:result};
    setTimeout(()=>{
      if (seek) {
        const remaining=filmLength-value;
        home.update(id,{detail:`Simulation · ${Math.floor(remaining/60)}:${String(remaining%60).padStart(2,'0')} left`,
          progress:100*value/filmLength,adjustValue:value});
      } else if (timer) {
        const elapsed=seconds ? duration-seconds : 0;
        duration=value*60;
        seconds=Math.max(0,duration-elapsed);
        updateTimer({adjustValue:value});
      } else {
        brightness=value;
        home.update(id,{detail:`Warm · ${value}%`,level:value,adjustValue:value});
      }
    },450);
    return {status:'acknowledged'};
  }};
}
const activities=layout.rows.flatMap(row=>row.items).map(id=>({id,...spec.activities[id],
  adjust:adjustment(id),
  readingContext:{lights:'Warm',job:''}[id],
  color:{film:'#684455',music:'#234d53',desk:'#394570',discover:'#5b3c51',job:'#24434b'}[id],
  ...(scrub && id==='film'?{detail:'Simulation · 38:00 left'}:{}),
  progress:{film:62,job:68}[id],category:{timer:'Adjust duration',lights:'Adjust brightness',film:scrub?'Seek · Simulation':'Continue in Moonfin',desk:'Return to desktop'}[id],
  run:['weather','calendar','room'].includes(id)?null:()=>{
    if (id === 'custom') {edit(); return 'acknowledged';}
    if (id === 'discover') {openDiscovery(); return 'acknowledged';}
    if (id === 'timer' || id === 'lights') return 'rejected';
    if (id === 'film') return catalog.launch('moonfin');
    home.update(id,{detail:'Selected · Simulation'});return 'acknowledged';
  }}));
const dialog = document.querySelector('dialog');
const form = dialog.querySelector('form');
const preset = form.elements.profile;
const start = form.elements.start;
const {first,second,remember,tactile,sound}=form.elements;
const {visibility,adaptation}=form.elements;
for (const [key,item] of Object.entries(spec.looks)) form.elements.look.add(new Option(item.label,key));
for (const field of [visibility,adaptation]) {
  for (const [value,label] of Object.entries(spec.policy[field.name])) field.add(new Option(label,value));
}
for (const [key,p] of Object.entries(spec.profiles)) {
  preset.add(new Option(p.label,key));
  if (key!=='quiet') for (const field of [first,second]) field.add(new Option(p.rows[0].title,key));
}
preset.add(new Option('My mix','combine'));
for (const field of [remember,tactile,sound]) field.parentElement.hidden=!solo;
form.elements.persist.hidden=form.elements.forget.hidden=!solo;
const status=form.querySelector('output');
let remembered=false;
let previousCues;
function choices() {
  first.parentElement.hidden=second.parentElement.hidden=preset.value!=='combine';
  const next=resolveLayout(spec,{profile:preset.value,audience,sections:[first.value,second.value]});
  const ids=next.rows.flatMap(row=>row.items).filter(id=>id!=='custom');
  start.replaceChildren(new Option('Automatic',''),...ids.map(id=>new Option(spec.activities[id].label,id)));
  start.value=mode===preset.value && ids.includes(config.start)?config.start:'';
}
function edit() {
  preset.value=mode;
  first.value=config.sections?.[0] || 'mirror';second.value=config.sections?.[1] || 'gaming';
  visibility.value=layout.visibility;adaptation.value=layout.adaptation;
  form.elements.look.value=Object.hasOwn(spec.looks,look)?look:'';
  form.elements.composition.value=['grid','feature'].includes(composition)?composition:'';
  form.elements.artwork.checked=artwork;
  remember.checked=remembered=preferences.enabled();
  previousCues=cues.read();
  tactile.checked=previousCues.tactile;sound.checked=previousCues.sound;
  status.textContent=solo && workspace.read()?'Saved Home restores on solo visits in this browser.':'';
  choices();
  form.elements.still.checked = !motion;
  dialog.showModal();
}
first.onchange = second.onchange = choices;
preset.onchange=()=>{visibility.value=spec.policy.defaults[preset.value]||'home';choices();};
form.onsubmit = event => {
  if (event.submitter?.value==='cancel') return;
  event.preventDefault();
  try {
    const query=new URLSearchParams({audience,variant,design});
    if (event.submitter===form.elements.forget) {
      if (!workspace.forget()) {status.textContent='Could not forget Home on this device.';return;}
      location.replace(`${location.pathname}?${query}`);
      return;
    }
    const settings={profile:preset.value,start:start.value,still:form.elements.still.checked,sections:[first.value,second.value],
      visibility:visibility.value,adaptation:adaptation.value,look:form.elements.look.value,
      composition:form.elements.composition.value,artwork:form.elements.artwork.checked};
    if (solo && (previousCues.tactile!==tactile.checked || previousCues.sound!==sound.checked)) {
      const current=cues.read();
      if (!cues.save(previousCues.tactile===tactile.checked?current.tactile:tactile.checked,
          previousCues.sound===sound.checked?current.sound:sound.checked)) throw Error('Storage unavailable');
      previousCues={tactile:tactile.checked,sound:sound.checked};
    }
    if (solo && remember.checked!==remembered) {
      if (!(remember.checked?preferences.enable():preferences.revoke())) throw Error('Storage unavailable');
      remembered=remember.checked;
    }
    if (event.submitter===form.elements.persist) {
      if (!workspace.save(settings)) throw Error('Invalid settings or unavailable storage');
    } else {
      query.set('profile',settings.profile);query.set('start',settings.start);
      query.set('look',settings.look);
      query.set('composition',settings.composition);
      if (!settings.artwork) query.set('artwork','off');
      query.set('visibility',settings.visibility);query.set('adaptation',settings.adaptation);
      for (const key of settings.sections) query.append('section',key);
      if(settings.still) query.set('motion','off');
    }
    location.replace(`${location.pathname}?${query}`);
  } catch { status.textContent='Could not save on this device.'; }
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
    field.onchange?.();
  } else controls[controls.indexOf(event.target)+delta]?.focus();
};
const motion = params.get('motion')!=='off' && !config.still;
const root=document.querySelector('main');
root.dataset.profile=mode;
root.dataset.artwork=artwork?'on':'off';
const home = mountHome(root, {catalog,activities,layout,motion,design,resolvePreview});
const endpoint=browserFeedback(window);
const interrupted=()=>!document.hasFocus() || root.inert || !!root.dataset.manipulation ||
  active!==null || params.has('activity') || params.has('interrupted');
// Registered after Home's synchronous keyboard handler: compare the original
// key target with current focus, including at row edges where focus stays put.
const respond=navigationFeedback({read:cues.read,endpoint,attention:event=>({
  audience,visibility:layout.visibility,visible:document.visibilityState==='visible',
  interrupted:interrupted() || !!document.querySelector('dialog[open]'),
  from:event.target.dataset.id,to:root.contains(document.activeElement)?document.activeElement.dataset.id:null,
})});
root.addEventListener('keydown',respond);
window.addEventListener('blur',endpoint.stop);
window.addEventListener('pagehide',endpoint.stop);
window.addEventListener('storage',endpoint.stop);
document.addEventListener('visibilitychange',endpoint.stop);
const filmTile=root.querySelector('[data-id="film"]');
if (scrub && filmTile && audience==='solo') {
  const {mountMediaOptions}=await import('./media-options.js');
  // Local presentation sample only. The review harness also exercises the
  // same picker with an actual MediaChoices projection and host validation.
  const editions=['Theatrical','Extended'].map((label,i)=>({label,id:`cut-${i}`,
    representations:(i?['1920 × 1080']:['1920 × 1080','3840 × 2160']).map((size,j)=>{
      const id=`cut-${i}-${j}`;
      const tracks=(type,labels)=>labels.map((label,k)=>({id:`${id}-${type}-${k}`,label}));
      return {id,label:`Version ${j+1} · ${size}`,audio:tracks('audio',['English','French · Commentary','English · Audio description']),
        subtitles:tracks('sub',['Spanish · SDH','English · Forced'])};
    })}));
  const dispose=mountMediaOptions(root,filmTile,{
    project:()=>({editions}),
    submit:choice=>{
      const rep=editions.find(e=>e.id===choice.edition_id)?.representations.find(r=>r.id===choice.representation_id);
      return !!rep && rep.audio.some(t=>t.id===choice.audio_id) &&
        (choice.subtitle_id===null || rep.subtitles.some(t=>t.id===choice.subtitle_id));
    },
  });
  window.addEventListener('pagehide',e=>{if(!e.persisted)dispose();});
}
const ambient=document.querySelector('#ambient');
const readings=new Map();
if(layout.visibility==='ambient') {
  for(const id of layout.glance) {
    const item=spec.activities[id];
    if(item.private && audience!=='solo') continue;
    const part=document.createElement('div');
    part.innerHTML='<strong></strong><span></span>';
    part.firstChild.textContent=item.label;
    part.lastChild.textContent=item.detail;
    readings.set(id,part.lastChild);
    ambient.querySelector('.row').append(part);
  }
}
function tickClock() {
  ambient.querySelector('time').textContent=new Date().toLocaleTimeString([],{hour:'2-digit',minute:'2-digit'});
}
function rest() {
  if (layout.visibility==='home') return;
  tickClock();ambient.hidden=layout.visibility!=='ambient';
  root.dataset.rest='true';root.inert=true;
}
rest();
window.addEventListener('keydown',event=>{
  if (event.defaultPrevented || document.querySelector('dialog[open]')) return;
  if (root.inert && event.key==='Enter' && !event.repeat) {
    event.preventDefault();ambient.hidden=true;root.inert=false;delete root.dataset.rest;home.resume();
  } else if (event.key==='Escape') rest();
});
function updateTimer(observation={}) {
  const detail=seconds ? `${Math.floor(seconds/60)}:${String(seconds%60).padStart(2,'0')} remaining` : 'Ready';
  home.update('timer',{detail,level:Math.ceil(seconds*100/duration),...observation});
  if(readings.has('timer')) readings.get('timer').textContent=detail;
}
setInterval(()=>{
  if(!ambient.hidden) tickClock();
  seconds=Math.max(0,seconds-1);
  updateTimer();
  percent=Math.min(100,percent+1);
  home.update('job',{detail:percent===100?'Complete':`${percent}% complete`,progress:percent,level:percent});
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
let visitTopics=new Map();
const adaptive=solo && layout.adaptation==='adaptive' && variant==='adaptive' &&
  layout.visibility==='home' && !params.has('interrupted');
function openDiscovery() {
  message.textContent = preferences.enabled() ? 'Preview · Remembering choices locally' : 'Preview · No learning. Hides last until reload.';
  visitTopics=new Map(adaptive && !interrupted()?[15,30,90].map(n=>[n,preferences.read(n).recent]):[]);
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
  const signals=preferences.read(budget);
  signals.recent=(visitTopics.get(budget)??[]).filter(topic=>signals.recent.includes(topic));
  for (const id of pageHides) signals.votes[id]='hide';
  const fixed=layout.adaptation==='fixed';
  if(fixed) signals.votes=Object.fromEntries(Object.entries(signals.votes).filter(([,v])=>v==='hide'));
  for (const item of shortlist(library,{minutes:budget,...signals,variant:adaptive?'adaptive':'stable'})) {
    const row=document.createElement('div');
    row.className='row';
    row.innerHTML='<button><strong></strong><span></span></button><button>More like this</button><button>Hide</button>';
    const [pick,like,hide]=row.children;
    pick.firstChild.textContent=item.label;
    pick.lastChild.textContent=`${item.minutes} min · ${item.why}`;
    pick.onclick=()=>{
      if(adaptive && document.visibilityState==='visible' && !interrupted()) preferences.choose(item.topic,budget);
      message.textContent=`Preview · Selected ${item.label}. Close when you’re done.`;
    };
    if(fixed || !preferences.enabled()) {like.disabled=true;like.textContent=fixed?'Fixed order':'Memory off';}
    like.onclick=()=>{
      message.textContent=preferences.vote(item.id,'like')?`More ${item.topic} next time.`:'Choice could not be saved.';
    };
    hide.onclick=()=>{
      const saved=preferences.vote(item.id,'hide');
      if (!saved) pageHides.add(item.id);
      pick.firstChild.textContent='Hidden'; pick.lastChild.textContent='';
      pick.disabled=like.disabled=true;
      hide.textContent='Undo';
      hide.onclick=()=>{
        if(saved) preferences.vote(item.id,signals.votes[item.id]??null);
        pageHides.delete(item.id); rebuild(); explore.querySelector('[aria-pressed=true]').focus();
      };
      message.textContent=saved?'Hidden from future suggestions.':'Hidden until reload.';
    };
    picks.append(row);
  }
  if (!picks.children.length) picks.textContent='No matches. Try another length or return home.';
}
explore.querySelector('#done').onclick=()=>explore.close();
explore.querySelector('#reset').onclick=()=>{
  if(preferences.enabled() && !preferences.reset()) {message.textContent='Could not clear choices.';return;}
  visitTopics.clear();pageHides.clear();rebuild();message.textContent='Choices cleared.';
};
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
    let index=Math.min(cells.length-1,col+dx);
    const direction=dx || -1;
    while (cells[index]?.disabled) index+=direction;
    if (!dx && !cells[index]) index=[...cells].findIndex(cell=>!cell.disabled);
    cells[index]?.focus();
  }
};
