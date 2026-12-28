import {stillPng} from '../activity-art.js';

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
      if (image !== next || !(bytes instanceof Uint8Array) || bytes.length > 256 * 1024) return;
      let binary = '';
      for (let i = 0; i < bytes.length; i += 8192) binary += String.fromCharCode(...bytes.subarray(i,i+8192));
      const src = 'data:image/png;base64,' + btoa(binary);
      if (!stillPng(src)) return;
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
export function displayAdjustment(card, action, hint, doc, values, dispatch, resolvePreview) {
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
  const box=document.createElement('div');
  box.style.cssText='display:grid;gap:.65rem;padding:1rem;color:var(--text);background:var(--bg-panel)';
  if (timeline) {
    box.dataset.scrubber='';
    output.style.cssText='white-space:pre-line;overflow-wrap:anywhere;font-variant-numeric:tabular-nums';
  }
  if (art) {
    const header=document.createElement('div');
    header.style.cssText='display:grid;grid-template-columns:min(35%,12rem) minmax(0,1fr);gap:1rem;align-items:center';
    art.frame.style.width='100%';
    header.append(art.frame,output);
    box.append(header,input,apply,cancel);
  } else box.append(output,input,apply,cancel);
  let editor,phase;
  function dispose() { art?.clear(); editor?.close(); box.remove(); }
  function close() { dispose(); card.focus(); }
  function open() {
    const value=values.get(source.id);
    if (!valid(value)) return;
    editor ??= adjustment({...hint,value,request:n=>({status:dispatch({[param]:n})?'uncertain':'rejected'})},state=>{
      phase=state.phase;
      art?.show(state);
      box.dataset.manipulation=phase;
      input.value=state.draft;
      input.disabled=['request','uncertain','acknowledged'].includes(phase);
      apply.disabled=phase!=='preview';
      if (timeline) {
        const {format,label}=timeline;
        const preview=`${format(state.draft)} / ${format(max)} · ${label(state.draft)}`;
        input.setAttribute('aria-valuetext',preview);
        output.textContent=`${messages[phase]} ${preview}\nLive ${format(state.live)} · ${label(state.live)}`;
      } else output.textContent=`${messages[phase]} ${state.draft}${unit} · Live ${state.live}${unit}`;
      if (box.isConnected && input.disabled) cancel.focus();
    });
    card.after(box); editor.open(); (input.disabled?cancel:input).focus();
  }
  input.oninput=()=>editor.preview(input.valueAsNumber);
  apply.onclick=()=>editor.submit(); cancel.onclick=close;
  box.onkeydown=e=>{
    if (timeline && e.target===input && ['PageUp','PageDown'].includes(e.key)) {
      e.preventDefault(); e.stopPropagation();
      editor.preview(timeline.adjacent(input.valueAsNumber,e.key==='PageUp'?-1:1));
      return;
    }
    if(e.key==='Escape') { e.preventDefault(); close(); }
    if(e.key==='Enter' && e.target===input) { e.preventDefault(); if(!e.repeat) editor.submit(); }
  };
  return {open,dispose,update(items){
    if (!editor || !items.some(i=>i.fieldId===source.id)) return;
    const actual=values.get(source.id);
    if (valid(actual)) editor.observe(actual);
    else { if (box.isConnected) close(); editor=null; }
  }};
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
  return {
    entries, format,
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
        if ((target - seconds) * direction > 0 && target * 1000 < entries[i].end_ms) return target;
      }
      return seconds;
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
    const controls = timeline ? 'Arrows · 5s　 PgUp/PgDn · Chapter　 Drag vertically · Fine' : 'Arrows · Adjust';
    hint.textContent = phase === 'preview' ? `${controls}　 OK · Apply　 Back · Cancel` : 'Back · Close';
    const message = phase === 'preview' && track.dataset.fine ? 'Fine scrub' : messages[phase];
    status.textContent = timeline ? message : `${message} · Live ${format(state.live)}`;
  });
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
    art?.clear();
    editor.close();
    for (const attr of ['role','aria-label','aria-valuemin','aria-valuemax','aria-valuenow','aria-valuetext']) button.removeAttribute(attr);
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
      editor.open();
    } else if (phase === 'preview') editor.submit();
    else if (phase !== 'request') close();
  }
  button.onblur = close;
  cancel.onclick = event => { event.stopPropagation(); close(); };
  function key(event) {
    const delta = {ArrowLeft:-1, ArrowDown:-1, ArrowRight:1, ArrowUp:1}[event.key];
    const chapter = timeline && {PageUp:-1,PageDown:1}[event.key];
    if (panel.hidden || !(delta || chapter || ['Escape','Backspace','BrowserBack','Home','End','Enter',' '].includes(event.key))) return;
    event.preventDefault();
    event.stopPropagation();
    if (chapter) editor.preview(timeline.adjacent(draft, chapter));
    else if (delta) editor.preview(draft + delta * (timeline ? 5 : step));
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
