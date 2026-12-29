import {activityArt,previewSource} from '../activity-art.js';

// The editor owns a draft. Only an observation from Home can move the live mark.
export function adjustment(spec, render) {
  const {min, max, step} = spec;
  const clamp = n => Math.max(min, Math.min(max, n));
  let live = clamp(spec.value), draft = live, phase = 'idle', revision = 0;
  const waiting = () => ['request','acknowledged','uncertain'].includes(phase);
  const publish = next => {
    phase = next;
    render({phase, live, draft});
  };
  return {
    open() { publish(waiting() ? phase : 'preview'); },
    close() {
      if (waiting()) return; // Closing cannot recall a dispatched command.
      draft = live;
      phase = 'idle';
    },
    preview(value) {
      if (waiting() || !Number.isFinite(value)) return;
      const snapped = min + Math.round((value - min) / step) * step;
      draft = value >= max ? max : clamp(Number(snapped.toPrecision(12)));
      publish('preview');
    },
    async submit() {
      if (phase !== 'preview') return;
      const ticket = ++revision;
      publish('request');
      let status;
      try { status = (await spec.request(draft))?.status; } catch { status = 'uncertain'; }
      if (revision !== ticket) return;
      publish(['acknowledged','rejected'].includes(status) ? status : 'uncertain');
    },
    observe(value) {
      if (!Number.isFinite(value) || value < min || value > max) return;
      live = value;
      if (phase === 'preview' || phase === 'rejected') return publish(phase);
      ++revision; // The observation may arrive before the transport resolves.
      const matched = live === draft;
      draft = live;
      if (waiting()) publish(matched ? 'confirmed' : 'reconciled');
      else if (phase !== 'idle') publish(phase);
    },
  };
}

const messages = {
  preview:'Preview', request:'Sending…', acknowledged:'Accepted · Waiting for reading',
  rejected:'Declined', uncertain:'Result unknown', confirmed:'Confirmed', reconciled:'Updated by device',
};

// Reserve a slot independently of decode success. A new selection (including
// returning to the same asset after a gap) owns a fresh image and request.
function previewFrame(doc, {previews,max}, resolvePreview) {
  if (typeof resolvePreview !== 'function' || !Array.isArray(previews)) return;
  const ranges = previews.filter(p => Number.isSafeInteger(p?.start_ms) && Number.isSafeInteger(p.end_ms) &&
    p.start_ms >= 0 && p.start_ms < p.end_ms && p.end_ms <= max * 1000 &&
    typeof p.asset === 'string' && /^[0-9a-f]{64}$/.test(p.asset));
  if (!ranges.length) return;
  const frame = doc.createElement('b');
  frame.className = 'scrub-frame';
  frame.setAttribute('aria-hidden','true');
  frame.style.cssText = `position:relative;aspect-ratio:16/9;overflow:hidden;border-radius:.55em;
    background:linear-gradient(145deg,#30394a,#101521);box-shadow:0 .18em .55em #0003;pointer-events:none`;
  const badge = doc.createElement('b');
  badge.textContent = 'Preview';
  badge.style.cssText = `position:absolute;bottom:.5em;left:.55em;border-radius:.35em;padding:.28em .55em;
    background:#090f19df;color:white;font:650 .65em/1.15 system-ui;letter-spacing:.09em;text-transform:uppercase`;
  badge.hidden = true;
  frame.append(badge);
  let image;
  function clear() {
    image?.remove();
    image?.removeAttribute('src');
    image = undefined;
    badge.hidden = true;
  }
  async function show({phase,draft}) {
    const ms = draft * 1000;
    const asset = phase === 'preview' ? ranges.find(p => p.start_ms <= ms && ms < p.end_ms)?.asset : undefined;
    if (image?.dataset.previewAsset === asset) return;
    clear();
    if (!asset) return;
    const next = doc.createElement('img');
    image = next;
    next.dataset.previewAsset = asset;
    next.alt = '';
    next.style.cssText = 'position:absolute;inset:0;width:100%;height:100%;object-fit:cover';
    try {
      const bytes = await resolvePreview(asset);
      if (image !== next) return;
      const src = previewSource(bytes);
      if (!src) return;
      next.src = src;
      await next.decode();
      if (image !== next) return;
      frame.prepend(next);
      badge.hidden = false;
    } catch {
      if (image === next) next.removeAttribute('src');
    }
  }
  return {frame,show,clear};
}

// Generic Display uses the same draft lifecycle with a native range control.
// A successful socket write alone cannot establish receipt or execution.
export function displayAdjustment(card, action, hint, doc, values, dispatch, resolvePreview, transition, sourceArt) {
  const uint = n => Number.isInteger(n) && n >= 0 && n <= 0xffffffff;
  if (!hint || typeof hint !== 'object' || !action || action.requires_confirmation ||
      !Array.isArray(doc.fields) || !Array.isArray(doc.actions)) return;
  const {min,max,step,unit,param,field} = hint;
  const source=doc.fields.find(f=>f.key===field);
  const schema=action.params_schema;
  if (!source || source.type!=='uint' || !uint(source.id) || !source.id ||
      doc.fields.filter(f=>f.key===field || f.id===source.id).length!==1 ||
      doc.actions.filter(a=>a.id===action.id || a.key===action.key).length!==1 ||
      ![min,max,step].every(uint) || min>=max || !step || step>max-min ||
      typeof unit!=='string' || unit.length>6 || typeof param!=='string' || !/^\w+$/.test(param) ||
      !schema || Object.keys(schema).length!==1 || !Object.hasOwn(schema,param) || schema[param]!=='uint') return;
  const valid=n=>uint(n) && n>=min && n<=max;
  const timeline=chapterTimeline(hint);
  const art=timeline && previewFrame(document,hint,resolvePreview);
  const input=document.createElement('input');
  input.type='range'; input.min=min; input.max=max; input.step=step;
  input.setAttribute('aria-label',action.label || action.key);
  const output=document.createElement('output');
  const apply=document.createElement('button');
  const cancel=document.createElement('button');
  apply.textContent='Apply'; cancel.textContent='Close';
  const instrument = !timeline && step===1 && ((param==='brightness' && min===0 && max===100 && unit==='%') ||
    (param==='duration' && min===1 && max<=86400 && unit==='s'));
  const box=document.createElement(instrument?'dialog':'div');
  box.style.cssText='display:grid;gap:.65rem;padding:1rem;color:var(--text);background:var(--bg-panel)';
  if (timeline) {
    box.dataset.scrubber='';
    output.style.cssText='white-space:pre-line;overflow-wrap:anywhere;font-variant-numeric:tabular-nums';
  }
  let dial;
  if (instrument) {
    box.removeAttribute('style');
    const presets=doc.meta?.ozma_ir?.composition?.presets?.[action.id];
    dial=mountDial(box,input,output,apply,cancel,hint,value=>editor.preview(value),close,sourceArt,presets);
    card.setAttribute('aria-haspopup','dialog');
  } else if (art) {
    const header=document.createElement('div');
    header.style.cssText='display:grid;grid-template-columns:min(35%,12rem) minmax(0,1fr);gap:1rem;align-items:center';
    art.frame.style.width='100%';
    header.append(art.frame,output);
    box.append(header,input,apply,cancel);
  } else box.append(output,input,apply,cancel);
  const navigation=timeline && timelineControls(document,timeline,n=>editor.preview(n),true);
  if (navigation) {
    input.setAttribute('aria-description',navigation.help);
    input.after(navigation.group);
  }
  let editor,phase,cancelMotion;
  function interrupt() { cancelMotion?.(); cancelMotion=undefined; }
  function dispose() { interrupt(); dial?.stop(); art?.clear(); editor?.close(); box.remove(); }
  function close() {
    interrupt();
    const exiting=dial && box.isConnected && card.isConnected ?
      transition?.(box,card.getBoundingClientRect(),box.getBoundingClientRect(),true) : undefined;
    dispose(); card.focus(); cancelMotion=exiting;
  }
  function open() {
    const value=values.get(source.id);
    if (!valid(value) || box.isConnected) return;
    interrupt();
    const origin=dial && card.getBoundingClientRect();
    editor ??= adjustment({...hint,value,request:n=>({status:dispatch({[param]:n})?'uncertain':'rejected'})},state=>{
      phase=state.phase;
      art?.show(state);
      box.dataset.manipulation=phase;
      input.value=state.draft;
      input.disabled=['request','uncertain','acknowledged'].includes(phase);
      apply.disabled=phase!=='preview';
      if (dial) dial.render(state);
      else if (timeline) {
        navigation.render(state);
        const {format,label}=timeline;
        const preview=`${format(state.draft)} / ${format(max)} · ${label(state.draft)}`;
        input.setAttribute('aria-valuetext',preview);
        output.textContent=`${messages[phase]} ${preview}\nLive ${format(state.live)} · ${label(state.live)}`;
      } else output.textContent=`${messages[phase]} ${state.draft}${unit} · Live ${state.live}${unit}`;
      if (box.isConnected && input.disabled) cancel.focus();
    });
    if (dial) {document.body.append(box);box.showModal();}
    else card.after(box);
    navigation?.start();
    editor.open(); (input.disabled?cancel:input).focus();
    if (dial && getComputedStyle(box).display==='grid') {
      cancelMotion=transition?.(box,origin,box.getBoundingClientRect(),false,dial.artwork());
    }
  }
  input.oninput=()=>editor.preview(input.valueAsNumber);
  apply.onclick=()=>editor.submit(); cancel.onclick=close;
  box.onkeydown=e=>{
    if (dial?.hasPresets && e.target===input && ['PageUp','PageDown'].includes(e.key)) {
      e.preventDefault();e.stopPropagation();dial.jump(e.key==='PageUp');return;
    }
    if (dial && param==='duration' && e.target===input && ['ArrowUp','ArrowDown','ArrowRight','ArrowLeft'].includes(e.key)) {
      e.preventDefault(); editor.preview(input.valueAsNumber+({ArrowUp:60,ArrowDown:-60,ArrowLeft:-1,ArrowRight:1})[e.key]); return;
    }
    if (navigation && (e.target===input || navigation.group.contains(e.target)) && navigation.key(e)) return;
    if(e.key==='Escape') { e.preventDefault(); close(); }
    if(e.key==='Enter' && e.target===input) { e.preventDefault(); if(!e.repeat) editor.submit(); }
  };
  return {open,dispose,update(items){
    if (!editor) return;
    if (dial && box.isConnected) dial.refreshArtwork();
    if (!items.some(i=>i.fieldId===source.id)) return;
    const actual=values.get(source.id);
    if (valid(actual)) editor.observe(actual);
    else { if (box.isConnected) close(); editor=null; }
  }};
}

// A 270° arc leaves room for the current reading. Lock its scale while dragging.
export function dialValue(x,y,limit) {
  const angle=Math.atan2(x,-y)*180/Math.PI;
  return Math.round(limit*(Math.max(-135,Math.min(135,angle))+135)/270);
}

export function ownerPresets(rows,min,max) {
  if (!Array.isArray(rows) || rows.length>6 || !rows.every(row=>
    row && Object.keys(row).length===2 && Number.isInteger(row.value) && row.value>=min && row.value<=max &&
    typeof row.label==='string' && row.label.trim()===row.label && /^[^\p{C}\p{Zl}\p{Zp}]{1,12}$/u.test(row.label)) ||
    new Set(rows.map(r=>r.value)).size!==rows.length || new Set(rows.map(r=>r.label)).size!==rows.length) return [];
  return rows;
}

function mountDial(box,input,output,apply,cancel,hint,preview,close,instrument,authored) {
  const timer=hint.param==='duration';
  const title=timer?'Timer duration':'Brightness';
  if (!document.querySelector('link[data-ozma-dial]')) {
    const link=document.createElement('link');
    link.rel='stylesheet';link.dataset.ozmaDial='';link.href=new URL('dial.css',import.meta.url).href;
    document.head.append(link);
  }
  const format=n=>timer?[Math.floor(n/3600),Math.floor(n/60)%60,n%60].slice(n>=3600?0:1)
    .map((v,i)=>i?String(v).padStart(2,'0'):String(v)).join(':'):`${n}%`;
  const point=(fraction,r=128)=>{
    const a=(fraction-.5)*1.5*Math.PI;
    return [160+Math.sin(a)*r,160-Math.cos(a)*r];
  };
  box.className='ozma-dial';box.setAttribute('aria-label',title);
  box.innerHTML=`<section><div class="dial-face" aria-hidden="true">
    <svg viewBox="0 0 320 320">
      <path class="rail" d="M69.49 250.51 A128 128 0 1 1 250.51 250.51"/>
      <path class="reading" pathLength="100" d="M69.49 250.51 A128 128 0 1 1 250.51 250.51"/>
      ${Array.from({length:61},(_,i)=>{const [x,y]=point(i/60,108),[a,b]=point(i/60,i%5?112:117);
        return `<line x1="${x}" y1="${y}" x2="${a}" y2="${b}"/>`;}).join('')}
      <circle class="live" r="6"/><circle class="marker" r="10"/>
    </svg><div class="dial-value"><small></small><strong></strong></div>
    <span class="dial-limit"></span></div></section>
    <section class="dial-controls"><h2>${title}</h2><div class="dial-current"></div>
    <div class="dial-steps"></div><div class="dial-actions"></div></section>`;
  const find=s=>box.querySelector(s),face=find('.dial-face');
  const motif=timer?'time':'lighting';
  const illustration=document.createElement('span');
  illustration.className='dial-illustration';
  illustration.setAttribute('aria-hidden','true');
  face.append(illustration);
  const paint=activityArt(illustration,illustration,{control:motif});
  let artwork;
  function refreshArtwork() {
    const source=latest && box.open && instrument?.(motif);
    if (artwork && artwork.source!==source?.element) artwork.source.style.removeProperty('visibility');
    if (!source) {
      artwork=undefined;
      paint(null);
      delete box.dataset.illustrated;
      return;
    }
    box.dataset.illustrated=motif;
    for (const [key,color] of source.colors) illustration.style.setProperty(key,color);
    const level=timer?source.level:latest.phase==='preview'?latest.draft:latest.live;
    paint('control',timer?'remaining':'brightness',level);
    source.element.style.visibility='hidden';
    artwork={element:illustration,origin:source.rect,source:source.element};
  }
  const step=timer?60:5;
  for(const sign of [-1,1]) {
    const button=document.createElement('button');button.type='button';
    button.textContent=(sign<0?'−':'+')+(timer?'1 min':'5%');
    button.onclick=()=>preview(input.valueAsNumber+sign*step);
    find('.dial-steps').append(button);
  }
  input.setAttribute('aria-label',title);
  face.after(input);find('.dial-actions').append(cancel,apply);
  find('.dial-current').after(output);
  let drag,limit,latest;
  const scales=[60,300,900,1800,3600,10800,21600,43200,86400];
  const defaults=timer && authored===undefined;
  const presets=defaults?[5,10,15,25,30,60].filter(n=>n*60<=hint.max).map(n=>({label:String(n),value:n*60})):
    ownerPresets(authored,hint.min,hint.max);
  const ordered=presets.map(r=>r.value).sort((a,b)=>a-b);
  const buttons=[];
  function jump(forward) {
    const target=forward ? ordered.find(n=>n>input.valueAsNumber) :
      [...ordered].reverse().find(n=>n<input.valueAsNumber);
    if (target!==undefined && !input.disabled) preview(target);
  }
  const scaleButton=document.createElement('button');
  if (presets.length) {
      const group=document.createElement('div');
      group.className='dial-presets';group.setAttribute('role','group');group.setAttribute('aria-label',defaults?'Timer presets in minutes':'Presets');
      group.dataset.heading=defaults?'Minutes':'Presets';
      for (const {label,value} of presets) {
        const b=document.createElement('button');b.type='button';
        b.textContent=label; b.setAttribute('aria-label',defaults?`${label} minutes`:`${label}, ${format(value)}`);
        if (!defaults) {const detail=document.createElement('span');detail.textContent=format(value);b.append(detail);}
        b.onclick=()=>preview(value);
        group.append(b);buttons.push(b);
      }
      find('.dial-steps').before(group);
  }
  if (timer) {
    scaleButton.type='button';scaleButton.className='dial-scale';
    scaleButton.onclick=()=>{
      const next=scales.find(n=>n>limit);
      limit=limit===hint.max?undefined:Math.min(hint.max,next);
      render(latest);
    };
    input.after(scaleButton);
  }
  const place=(name,n)=>{
    const [x,y]=point(Math.min(1,n/limit));const dot=find(name);
    dot.setAttribute('cx',x);dot.setAttribute('cy',y);
  };
  function render(state) {
    latest=state;
    const {phase,draft,live}=state;
    if (!limit || Math.max(draft,live)>limit) limit=timer?Math.min(hint.max,scales.find(n=>n>=Math.max(draft,live))):100;
    input.max=limit;input.value=draft;
    buttons.forEach((b,i)=>{
        b.disabled=input.disabled;
        b.setAttribute('aria-pressed',String(draft===presets[i].value));
    });
    if (timer) {
      scaleButton.disabled=input.disabled;
      scaleButton.textContent=limit===hint.max?'Fit scale':`Extend to ${format(Math.min(hint.max,scales.find(n=>n>limit)))}`;
    }
    find('.reading').setAttribute('stroke-dasharray',`${Math.min(100,live/limit*100)} 100`);
    place('.live',live);place('.marker',draft);
    find('.dial-limit').textContent=`0   —   ${format(limit)}`;
    find('strong').textContent=format(draft);
    find('small').textContent=input.disabled?'Requested':phase==='preview'?'Preview':'Setting';
    find('.dial-current').textContent=`Current  ${format(live)}`;
    input.setAttribute('aria-valuetext',format(draft));
    output.textContent=phase==='preview'?'Drag the dial or use the slider.':messages[phase];
    for(const b of box.querySelectorAll('.dial-steps button')) b.disabled=input.disabled;
    face.style.setProperty('--intensity',timer?0.09:0.03+draft/450);
    refreshArtwork();
  }
  function move(e) {
    if (!drag || e.pointerId!==drag.id || input.disabled) return;
    const r=face.getBoundingClientRect(),x=(e.clientX-r.left)/r.width-.5,y=(e.clientY-r.top)/r.height-.5;
    if (Math.hypot(x,y)<.22) return;
    // Crossing the gap must never wrap a nearly full setting to zero.
    if (y>Math.abs(x)) return;
    const next=dialValue(x,y,drag.scale);
    if (drag.last!=null && Math.abs(next-drag.last)>drag.scale*.6) return;
    drag.last=next;preview(next);
  }
  face.onpointerdown=e=>{
    if (input.disabled || drag || e.button!==0 || !e.isPrimary) return;
    e.preventDefault();input.focus();face.setPointerCapture(e.pointerId);
    drag={id:e.pointerId,initial:input.valueAsNumber,scale:limit};move(e);
  };
  face.onpointermove=move;
  face.onpointerup=e=>{if(drag?.id===e.pointerId){move(e);drag=null;}};
  face.onpointercancel=face.onlostpointercapture=e=>{
    if(drag?.id===e.pointerId){const {initial}=drag;drag=null;preview(initial);}
  };
  box.oncancel=e=>{e.preventDefault();close();};
  return {render,jump,hasPresets:presets.length>0,refreshArtwork,artwork:()=>artwork,stop(){drag=null;limit=undefined;latest=undefined;refreshArtwork();box.close();}};
}

export function chapterTimeline({unit,min,max,step,chapters}) {
  if (unit !== 's' || min !== 0 || step !== 1 || !Number.isSafeInteger(max) || max <= 0 || !Array.isArray(chapters)) return;
  const format = seconds => {
    const pad = n => String(n).padStart(2,'0');
    const minutes = Math.floor(seconds / 60);
    const prefix = max >= 3600 ? `${Math.floor(minutes / 60)}:${pad(minutes % 60)}` : minutes;
    return `${prefix}:${pad(Math.floor(seconds % 60))}`;
  };
  const entries = chapters.filter(c => Number.isSafeInteger(c?.start_ms) && Number.isSafeInteger(c.end_ms) &&
    c.start_ms >= 0 && c.start_ms < max * 1000 && c.end_ms > c.start_ms)
    .sort((a,b) => a.start_ms - b.start_ms);
  const indexAt = seconds => entries.findIndex(c => c.start_ms <= seconds * 1000 && seconds * 1000 < c.end_ms);
  // The first whole second inside a chapter can be later than its tick.
  const start = c => Math.ceil(c.start_ms / 1000);
  const stops = entries.map(start).filter((n,i)=>n<max && n*1000<entries[i].end_ms);
  return {
    entries, format,
    // A coarse step lands on the first reachable chapter start it crosses.
    // Fine steps always move by one second, including through gaps.
    move(seconds, delta) {
      const target = Math.max(0,Math.min(max,seconds+delta));
      if (delta>1) return stops.find(n=>seconds<n && n<target) ?? target;
      if (delta < -1) return stops.findLast(n=>target<n && n<seconds) ?? target;
      return target;
    },
    label(seconds) {
      const i = indexAt(seconds);
      if (i < 0) return seconds === max ? 'End' : 'No chapter';
      const title = entries[i].title;
      return (typeof title === 'string' && title.trim()) || `Chapter ${i+1}`;
    },
    adjacent(seconds, direction) {
      let i = indexAt(seconds);
      if (i < 0) i = direction > 0 ? -1 : entries.length;
      for (i += direction; entries[i]; i += direction) {
        const target = start(entries[i]);
        if (target < max && (target - seconds) * direction > 0 && target * 1000 < entries[i].end_ms) return target;
      }
      return seconds;
    },
  };
}

// Both sliders explore a local draft. The opening position stays fixed even
// when fresh observations advance the live marker during exploration.
function timelineControls(doc,timeline,preview,native=false) {
  const group=doc.createElement('div');
  group.className='scrub-tools';
  group.setAttribute('role','group');
  group.setAttribute('aria-label','Preview position');
  if (native) group.style.cssText='display:flex;flex-wrap:wrap;gap:.4em;justify-content:center';
  let original,draft,locked;
  const buttons=[];
  function add(text,label,position) {
    const b=doc.createElement('button');
    b.type='button'; b.textContent=text; b.setAttribute('aria-label',label);
    if (native) b.style.minHeight='44px';
    b.onclick=()=>{ if (!locked) preview(position()); };
    buttons.push(b);
    return b;
  }
  if (timeline.entries.length) add('Prev','Previous chapter',()=>timeline.adjacent(draft,-1));
  const reset=add('Original','Return to original position',()=>original);
  reset.className='scrub-original';
  if (timeline.entries.length) add('Next','Next chapter',()=>timeline.adjacent(draft,1));
  for (const n of [-5,-1,1,5]) {
    add(`${n>0?'+':'−'}${Math.abs(n)}s`,`${n>0?'Forward':'Back'} ${Math.abs(n)} second${Math.abs(n)===1?'':'s'}`,()=>timeline.move(draft,n));
  }
  group.append(...buttons);
  const arrows=native?'Arrows: 1 second. Shift+Left/right: 5 seconds.':'Left/right: 5 seconds. Up/down: 1 second.';
  return {
    group,
    help:`${arrows} Page Up/Down: chapters. R: original. Enter: apply. Escape: cancel.`,
    start(){ original=undefined; },
    render(state){
      draft=state.draft;
      if (original===undefined) {
        original=state.live;
        reset.textContent=`Original ${timeline.format(original)}`;
        reset.setAttribute('aria-label',`Return to original position ${timeline.format(original)}, ${timeline.label(original)}`);
      }
      locked=['request','acknowledged','uncertain'].includes(state.phase);
      for (const b of buttons) b.setAttribute('aria-disabled',String(locked));
    },
    key(e){
      if (e.ctrlKey || e.metaKey || e.altKey) return false;
      const delta={ArrowLeft:-1,ArrowRight:1,ArrowDown:-1,ArrowUp:1}[e.key];
      let target;
      if (delta) {
        const horizontal=['ArrowLeft','ArrowRight'].includes(e.key);
        const coarse=native ? (horizontal && e.shiftKey) : (horizontal && !e.shiftKey);
        target=timeline.move(draft,delta*(coarse?5:1));
      } else if (['PageUp','PageDown'].includes(e.key)) target=timeline.adjacent(draft,e.key==='PageUp'?-1:1);
      else if (['r','R'].includes(e.key)) target=original;
      else return false;
      e.preventDefault(); e.stopPropagation();
      if (!locked) preview(target);
      return true;
    },
  };
}

export function attachAdjustment(root, button, item, status) {
  const {min, max, step, unit = ''} = item.adjust;
  const timeline = chapterTimeline(item.adjust);
  const art = timeline && root.dataset.artwork !== 'off' ?
    previewFrame(root.ownerDocument,item.adjust,item.adjust.resolvePreview) : undefined;
  const format = timeline?.format ?? (n => `${n}${unit === '%' ? '' : ' '}${unit}`.trim());
  const percent = n => `${100 * (n - min) / (max - min)}%`;
  const hint = root.querySelector('footer').firstChild;
  const initialHint = hint.textContent;
  const panel = root.ownerDocument.createElement('b');
  panel.className = 'adjustment';
  panel.hidden = true;
  panel.innerHTML = '<b class="adjust-value"></b><b class="adjust-track"><b></b></b><b class="adjust-action"></b><b class="adjust-cancel">×</b>';
  button.lastChild.before(panel);
  if (art) panel.before(art.frame);
  const [value, track, action, cancel] = panel.children;
  let phase, draft, pointer, originY, fineX, fineDraft;
  if (timeline) {
    panel.classList.add('scrubber');
    value.innerHTML = `<b class="scrub-live">Live <b></b><b class="scrub-chapter"></b></b>
      <b class="scrub-preview">Preview <b></b><b class="scrub-chapter"></b></b><b class="scrub-duration"></b>`;
    value.lastChild.textContent = format(max);
    for (const chapter of timeline.entries) {
      if (!chapter.start_ms) continue;
      const tick = root.ownerDocument.createElement('b');
      tick.className = 'chapter-tick';
      tick.style.left = percent(chapter.start_ms / 1000);
      track.append(tick);
    }
  }
  function reading(node, seconds) {
    const name = timeline.label(seconds);
    node.children[0].textContent = format(seconds);
    node.children[1].textContent = node.children[1].title = name;
    return `${format(seconds)}, ${name}`;
  }
  const editor = adjustment(item.adjust, state => {
    if (panel.hidden) return;
    ({phase, draft} = state);
    art?.show(state);
    root.dataset.manipulation = phase;
    if (timeline) {
      navigation.render(state);
      const live = reading(value.children[0],state.live);
      const preview = reading(value.children[1],draft);
      const prefix = phase === 'preview' ? '' : `${messages[phase]}, `;
      button.setAttribute('aria-valuetext', `${prefix}Preview ${preview} of ${format(max)}, live ${live}`);
    } else {
      value.textContent = format(draft);
      button.setAttribute('aria-valuetext', `${messages[phase]} ${format(draft)}, live ${format(state.live)}`);
    }
    panel.style.setProperty('--draft', percent(draft));
    panel.style.setProperty('--live', percent(state.live));
    button.setAttribute('aria-valuenow', draft);
    action.textContent = phase === 'preview' ? 'Apply' : phase === 'request' ? '…' : 'Close';
    const controls = timeline ? '← → 5s　 ↑ ↓ 1s　 PgUp/PgDn · Chapter　 R · Original' : 'Arrows · Adjust';
    hint.textContent = phase === 'preview' ? `${controls}　 OK · Apply　 Back · Cancel` : 'Back · Close';
    const message = phase === 'preview' && track.dataset.fine ? 'Fine scrub' : messages[phase];
    status.textContent = timeline ? message : `${message} · Live ${format(state.live)}`;
  });
  const navigation=timeline && timelineControls(root.ownerDocument,timeline,n=>editor.preview(n));
  const tools=navigation?.group;
  if (tools) {
    tools.onkeydown=event=>{
      if (['Escape','Backspace','BrowserBack'].includes(event.key)) {
        event.preventDefault(); event.stopPropagation(); button.focus(); close();
      } else navigation.key(event);
    };
    tools.onfocusout=event=>{ if (event.relatedTarget!==button && !tools.contains(event.relatedTarget)) close(); };
    // Keep the slider focused on pointer browsers that blur on button taps.
    tools.onmousedown=event=>event.preventDefault();
  }
  function stopDrag() {
    const id = pointer;
    pointer = undefined;
    if (track.dataset.fine && phase === 'preview') status.textContent = messages[phase];
    delete track.dataset.fine;
    if (id != null && track.hasPointerCapture(id)) track.releasePointerCapture(id);
  }
  function close() {
    if (panel.hidden) return;
    stopDrag();
    panel.hidden = true;
    tools?.remove();
    art?.clear();
    editor.close();
    for (const attr of ['role','aria-label','aria-valuemin','aria-valuemax','aria-valuenow','aria-valuetext','aria-description']) button.removeAttribute(attr);
    delete root.dataset.manipulation;
    hint.textContent = initialHint;
    status.textContent = '';
  }
  function activate() {
    if (panel.hidden) {
      button.focus();
      panel.hidden = false;
      button.setAttribute('role','slider');
      button.setAttribute('aria-label',item.label);
      button.setAttribute('aria-valuemin',min);
      button.setAttribute('aria-valuemax',max);
      if (navigation) {
        navigation.start();
        button.setAttribute('aria-description',navigation.help);
        button.after(tools);
      }
      editor.open();
    } else if (phase === 'preview') editor.submit();
    else if (phase !== 'request') close();
  }
  button.onblur = event => { if (!tools?.contains(event.relatedTarget)) close(); };
  cancel.onclick = event => { event.stopPropagation(); close(); };
  function key(event) {
    if (!panel.hidden && navigation?.key(event)) return;
    if (timeline && (event.ctrlKey || event.metaKey || event.altKey)) return;
    const delta = {ArrowLeft:-1, ArrowDown:-1, ArrowRight:1, ArrowUp:1}[event.key];
    if (panel.hidden || !(delta || ['Escape','Backspace','BrowserBack','Home','End','Enter',' '].includes(event.key))) return;
    event.preventDefault();
    event.stopPropagation();
    if (delta) editor.preview(draft + delta * step);
    else if (event.key === 'Home') editor.preview(min);
    else if (event.key === 'End') editor.preview(max);
    else if (['Enter',' '].includes(event.key)) { if (!event.repeat) activate(); }
    else close();
  }
  function drag(event) {
    if (event.pointerId !== pointer) return;
    const rect = track.getBoundingClientRect();
    if (timeline) {
      // Latch fine mode until release so returning to the rail never jumps.
      if (!track.dataset.fine && Math.abs(event.clientY - originY) > rect.height) {
        track.dataset.fine = 'true';
        fineX = event.clientX;
        fineDraft = draft;
      }
      if (track.dataset.fine) {
        const secondsPerPixel = Math.min(1, max / rect.width / 4);
        return editor.preview(fineDraft + (event.clientX - fineX) * secondsPerPixel);
      }
    }
    editor.preview(min + (max - min) * (event.clientX - rect.left) / rect.width);
  }
  track.onpointerdown = event => {
    if (event.button !== 0 || pointer != null || phase === 'request') return;
    event.preventDefault();
    pointer = event.pointerId;
    originY = event.clientY;
    track.setPointerCapture(pointer);
    drag(event);
  };
  track.onpointermove = drag;
  track.onpointerup = event => {
    if (event.pointerId === pointer) { drag(event); stopDrag(); }
  };
  track.onpointercancel = track.onlostpointercapture = event => {
    if (event.pointerId === pointer) close();
  };
  button.addEventListener('click', event => {
    if (!panel.hidden && event.detail && event.target !== action) event.stopImmediatePropagation();
  });
  button.addEventListener('wheel', event => {
    if (panel.hidden || event.ctrlKey || !event.deltaY) return;
    event.preventDefault();
    editor.preview(draft - Math.sign(event.deltaY) * step);
  }, {passive:false});
  return {activate, key, close, observe:editor.observe};
}
