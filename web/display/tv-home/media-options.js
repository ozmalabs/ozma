// Receives only a scoped projection. Submission passes opaque choices to the
// host; the host decides whether they remain eligible. No player operations.
export function mountMediaOptions(root, tile, {project, submit}) {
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
  root.querySelector('footer').append(trigger);
  document.body.append(dialog);
  let generation=0, committed, pending=false;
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
  function close() { if (!pending) dialog.close(); }
  function reset() {
    generation++;
    fields.forEach(field=>field.replaceChildren());
    edition.onchange=version.onchange=null;
    status.textContent='';
    if (tile.isConnected && !root.inert) tile.focus();
  }
  async function open() {
    if (root.inert || root.dataset.manipulation || dialog.open || pending || !tile.isConnected) return;
    const ticket=++generation;
    dialog.querySelector('h2').textContent=tile.querySelector('strong').textContent;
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
    status.textContent='Choose a version and tracks. This preview leaves playback unchanged.';
    list.hidden=false;apply.disabled=false;
    (fields.find(f=>!f.disabled) || apply).focus();
  }
  form.onsubmit=async event=>{
    event.preventDefault();
    if (pending || apply.disabled) return;
    const choice=Object.fromEntries(fields.map(f=>[f.name,f.value || null]));
    const ticket=generation;
    pending=true;apply.disabled=cancel.disabled=true;list.inert=true;
    status.textContent='Checking selection…';
    let accepted=false;
    try { accepted=await submit(choice)===true; } catch {}
    pending=false;cancel.disabled=false;list.inert=false;
    if (!dialog.open || ticket!==generation) return;
    if (accepted) {
      committed=choice;
      dialog.close();
      root.querySelector('output').textContent='Choices accepted · Playback unchanged';
    } else {
      status.textContent='Selection unavailable. Close and reopen to refresh.';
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
  dialog.oncancel=e=>{if(pending)e.preventDefault();};dialog.onclose=reset;
  cancel.onclick=close;trigger.onclick=open;
  function shortcut(e) {
    if (!e.repeat && !e.ctrlKey && !e.metaKey && !e.altKey && ['c','C','ContextMenu'].includes(e.key)) {
      e.preventDefault();open();
    }
  }
  tile.addEventListener('keydown',shortcut);
  return ()=>{
    generation++;tile.removeEventListener('keydown',shortcut);
    dialog.onclose=null;dialog.close();dialog.remove();trigger.remove();committed=null;
  };
}
