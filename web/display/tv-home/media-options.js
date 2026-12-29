// Receives only a scoped projection. Submission passes opaque choices to the
// host; the host decides whether they remain eligible. No player operations.
export function mountMediaOptions(root, tile, {project, submit, standalone=false, transition}) {
  const dialog=document.createElement('dialog');
  dialog.id='media-options';
  dialog.setAttribute('aria-labelledby','options-title');
  dialog.innerHTML=`<small>OzmaMedia · Playback options</small><h2 id="options-title"></h2>
    <form><div class="options-list"></div><output role="status"></output>
    <div class="options-buttons"><button type="button">Cancel</button><button type="submit">Apply choices</button></div></form>`;
  const form=dialog.querySelector('form'), list=form.querySelector('.options-list');
  const [cancel,apply]=form.querySelectorAll('button');
  const status=form.querySelector('output');
  const trigger=document.createElement('button');
  trigger.className='media-options-trigger';
  trigger.textContent='Playback options · C';
  trigger.setAttribute('aria-haspopup','dialog');
  if (!standalone) root.querySelector('footer').append(trigger);
  document.body.append(dialog);
  let generation=0, committed, pending=false;
  let cancelMotion;
  function interrupt() { cancelMotion?.(); cancelMotion=undefined; }
  const names=['edition_id','representation_id','audio_id','subtitle_id'];
  const fields=['Edition','Video','Audio','Subtitles'].map((title,i)=>{
    const label=document.createElement('label');
    label.textContent=title;
    const select=document.createElement('select');
    select.name=names[i]; label.append(select); list.append(label);
    return select;
  });
  const [edition,version,audio,subtitles]=fields;
  function fill(field,items,empty) {
    const options=items.map(item=>new Option(item.label,item.id));
    if (empty) options.unshift(new Option(empty,''));
    field.replaceChildren(...options);
    field.disabled=options.length<=1;
    if (committed && options.some(o=>o.value===committed[field.name])) field.value=committed[field.name];
  }
  function close() {
    if (pending) return;
    interrupt();
    if (tile.isConnected && dialog.open) cancelMotion=transition?.(dialog,tile.getBoundingClientRect(),dialog.getBoundingClientRect(),true);
    dialog.close();
  }
  function reset() {
    if (dialog.open) return;
    generation++;
    fields.forEach(field=>field.replaceChildren());
    edition.onchange=version.onchange=null;
    status.textContent='';
    if (tile.isConnected && !root.inert) tile.focus();
  }
  async function open() {
    if (root.inert || root.dataset.manipulation || dialog.open || pending || !tile.isConnected) return;
    interrupt();
    const origin=transition && tile.getBoundingClientRect();
    const ticket=++generation;
    dialog.querySelector('h2').textContent=tile.querySelector('strong,.widget-label')?.textContent || 'Playback options';
    dialog.showModal(); list.hidden=true; apply.disabled=true;
    status.textContent='Checking availability…';
    let view;
    try { view=await project(); } catch {}
    if (!dialog.open || ticket!==generation) return;
    if (!view?.editions?.length) {status.textContent='No available versions.';return;}
    const cut=()=>view.editions[edition.selectedIndex];
    function tracks() {
      const rep=cut().representations[version.selectedIndex];
      fill(audio,rep.audio,rep.audio.length?null:'Default');
      fill(subtitles,rep.subtitles,'Off');
    }
    function versions() { fill(version,cut().representations); tracks(); }
    fill(edition,view.editions); versions();
    edition.onchange=versions;version.onchange=tracks;
    status.textContent=standalone?'Choose a version and tracks. Apply sends a request to the player.':
      'Choose a version and tracks. This preview leaves playback unchanged.';
    list.hidden=false;apply.disabled=false;
    (fields.find(f=>!f.disabled) || apply).focus();
    if (transition && document.querySelector('link[data-media-options]')?.sheet) {
      cancelMotion=transition(dialog,origin,dialog.getBoundingClientRect());
    }
  }
  form.onsubmit=async event=>{
    event.preventDefault();
    if (pending || apply.disabled) return;
    const choice=Object.fromEntries(fields.map(f=>[f.name,f.value || null]));
    const ticket=generation;
    pending=true;apply.disabled=cancel.disabled=true;list.inert=true;
    status.textContent='Checking selection…';
    let accepted=false;
    try { accepted=await submit(choice); } catch {accepted='unknown';}
    pending=false;cancel.disabled=false;list.inert=false;
    if (!dialog.open || ticket!==generation) return;
    if (accepted===true) {
      committed=choice;
      close();
      if (!standalone) root.querySelector('output').textContent='Choices accepted · Playback unchanged';
    } else {
      status.textContent=accepted==='unknown'?'Player confirmation unavailable. Check playback before retrying.':
        'Selection unavailable. Close and reopen to refresh.';
      cancel.focus();
    }
  };
  dialog.onkeydown=event=>{
    if (!['ArrowDown','ArrowUp','ArrowLeft','ArrowRight'].includes(event.key)) return;
    event.preventDefault();
    if (pending) return;
    const delta=['ArrowUp','ArrowLeft'].includes(event.key)?-1:1;
    if (fields.includes(event.target) && ['ArrowLeft','ArrowRight'].includes(event.key)) {
      const field=event.target;
      field.selectedIndex=Math.min(field.length-1,Math.max(0,field.selectedIndex+delta));
      field.dispatchEvent(new Event('change'));
    } else {
      const controls=[...fields,cancel,apply].filter(f=>!f.disabled && f.getClientRects().length);
      controls[controls.indexOf(event.target)+delta]?.focus();
    }
  };
  dialog.oncancel=e=>{e.preventDefault();close();};dialog.onclose=reset;
  cancel.onclick=close;trigger.onclick=open;
  function shortcut(e) {
    if (!e.repeat && !e.ctrlKey && !e.metaKey && !e.altKey && ['c','C','ContextMenu'].includes(e.key)) {
      e.preventDefault();open();
    }
  }
  if (!standalone) tile.addEventListener('keydown',shortcut);
  const dispose=()=>{
    interrupt();
    generation++;tile.removeEventListener('keydown',shortcut);
    dialog.onclose=null;dialog.close();dialog.remove();trigger.remove();committed=null;
  };
  if (standalone) return {open,dispose,update(){}};
  return dispose;
}

export function displayOptions(tile,action,view,dispatch,transition) {
  const schema={edition_id:'string',representation_id:'string',audio_id:'string?',subtitle_id:'string?'};
  if (!action || action.requires_confirmation || !action.params_schema || Object.keys(action.params_schema).length!==4 ||
      !Object.entries(schema).every(([k,v])=>action.params_schema[k]===v)) return;
  function valid(items,check=()=>true) {
    return Array.isArray(items) && items.length<=128 && new Set(items.map(i=>i?.id)).size===items.length &&
      items.every(i=>typeof i?.id==='string' && /^[0-9a-f]{64}$/.test(i.id) && typeof i.label==='string' &&
        i.label.length<=160 && check(i));
  }
  if (!valid(view?.editions,e=>valid(e.representations,r=>valid(r.audio)&&valid(r.subtitles)) && e.representations.length)) return;
  if (!document.querySelector('link[data-media-options]')) {
    const sheet=document.createElement('link');
    sheet.dataset.mediaOptions='';sheet.rel='stylesheet';sheet.href=new URL('media-options.css',import.meta.url).href;
    document.head.append(sheet);
  }
  return mountMediaOptions(tile,tile,{standalone:true,transition,project:()=>view,submit:choice=>dispatch(choice)?'unknown':false});
}
