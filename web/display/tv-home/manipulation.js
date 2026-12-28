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

// Generic Display uses the same draft lifecycle with a native range control.
// A successful socket write alone cannot establish receipt or execution.
export function displayAdjustment(card, action, hint, doc, values, dispatch) {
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
  const input=document.createElement('input');
  input.type='range'; input.min=min; input.max=max; input.step=step;
  input.setAttribute('aria-label',action.label || action.key);
  const output=document.createElement('output');
  const apply=document.createElement('button');
  const cancel=document.createElement('button');
  apply.textContent='Apply'; cancel.textContent='Close';
  const box=document.createElement('div');
  box.style.cssText='display:grid;gap:.65rem;padding:1rem;color:var(--text);background:var(--bg-panel)';
  box.append(output,input,apply,cancel);
  let editor,phase;
  function close() { editor?.close(); box.remove(); card.focus(); }
  function open() {
    const value=values.get(source.id);
    if (!valid(value)) return;
    editor ??= adjustment({...hint,value,request:n=>({status:dispatch({[param]:n})?'uncertain':'rejected'})},state=>{
      phase=state.phase;
      box.dataset.manipulation=phase;
      input.value=state.draft;
      input.disabled=['request','uncertain','acknowledged'].includes(phase);
      apply.disabled=phase!=='preview';
      output.textContent=`${messages[phase]} ${state.draft}${unit} · Live ${state.live}${unit}`;
      if (box.isConnected && input.disabled) cancel.focus();
    });
    card.after(box); editor.open(); (input.disabled?cancel:input).focus();
  }
  input.oninput=()=>editor.preview(input.valueAsNumber);
  apply.onclick=()=>editor.submit(); cancel.onclick=close;
  box.onkeydown=e=>{
    if(e.key==='Escape') { e.preventDefault(); close(); }
    if(e.key==='Enter' && e.target===input) { e.preventDefault(); if(!e.repeat) editor.submit(); }
  };
  return {open,update(items){
    if (!editor || !items.some(i=>i.fieldId===source.id)) return;
    const actual=values.get(source.id);
    if (valid(actual)) editor.observe(actual);
    else { if (box.isConnected) close(); editor=null; }
  }};
}

export function attachAdjustment(root, button, item, status) {
  const {min, max, step, unit = ''} = item.adjust;
  const format = n => `${n}${unit === '%' ? '' : ' '}${unit}`.trim();
  const percent = n => `${100 * (n - min) / (max - min)}%`;
  const hint = root.querySelector('footer').firstChild;
  const initialHint = hint.textContent;
  const panel = root.ownerDocument.createElement('b');
  panel.className = 'adjustment';
  panel.hidden = true;
  panel.innerHTML = '<b class="adjust-value"></b><b class="adjust-track"><b></b></b><b class="adjust-action"></b><b class="adjust-cancel">×</b>';
  button.lastChild.before(panel);
  const [value, track, action, cancel] = panel.children;
  let phase, draft, pointer;
  const editor = adjustment(item.adjust, state => {
    if (panel.hidden) return;
    ({phase, draft} = state);
    root.dataset.manipulation = phase;
    value.textContent = format(draft);
    panel.style.setProperty('--draft', percent(draft));
    panel.style.setProperty('--live', percent(state.live));
    button.setAttribute('aria-valuenow', draft);
    button.setAttribute('aria-valuetext', `${messages[phase]} ${format(draft)}, live ${format(state.live)}`);
    action.textContent = phase === 'preview' ? 'Apply' : phase === 'request' ? '…' : 'Close';
    hint.textContent = phase === 'preview' ? 'Arrows · Adjust　 OK · Apply　 Back · Cancel' : 'Back · Close';
    status.textContent = `${messages[phase]} · Live ${format(state.live)}`;
  });
  function stopDrag() {
    const id = pointer;
    pointer = undefined;
    if (id != null && track.hasPointerCapture(id)) track.releasePointerCapture(id);
  }
  function close() {
    if (panel.hidden) return;
    stopDrag();
    panel.hidden = true;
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
    editor.preview(min + (max - min) * (event.clientX - rect.left) / rect.width);
  }
  track.onpointerdown = event => {
    if (event.button !== 0 || pointer != null || phase === 'request') return;
    event.preventDefault();
    pointer = event.pointerId;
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
