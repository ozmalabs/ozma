import test from 'node:test';
import assert from 'node:assert/strict';
import {adjustment, chapterTimeline, displayAdjustment, dialValue, ownerPresets, previewRanges} from './manipulation.js';

test('owner shortcuts retain order and reject malformed groups',()=>{
  const list=[{label:'Reading',value:80},{label:'Night',value:5}];
  assert.deepEqual(ownerPresets(list,0,100),list);
  for(const row of [null,{label:'Night',value:1},{label:'Extra',value:80},{label:'X',value:true},
      {label:'X',value:101},{label:'X',value:50,url:'private'},{label:'A\nB',value:9}]) {
    assert.deepEqual(ownerPresets([...list,row],0,100),[]);
  }
});

test('the dial uses the same scale at its endpoints and midpoint as the slider',()=>{
  for (const limit of [60,100,900,86400]) {
    assert.equal(dialValue(-1,1,limit),0);
    assert.equal(dialValue(0,-1,limit),limit/2);
    assert.equal(dialValue(1,1,limit),limit);
    assert.equal(dialValue(1,0,limit),Math.round(limit*5/6));
  }
});

const movie = {min:0,max:7200,step:1,unit:'s',chapters:[
  {start_ms:60500,end_ms:120000,title:'Scene two'},
  {start_ms:0,end_ms:60500,title:'Opening'},
  {start_ms:120001,end_ms:120500,title:'Flash'},
  {start_ms:150000,end_ms:7200000,title:'  '},
]};

test('only chapter-bearing whole-second ranges opt in', () => {
  for (const patch of [{unit:'%'},{min:1},{max:12.5},{step:5},{chapters:undefined}]) {
    assert.equal(chapterTimeline({...movie,...patch}),undefined);
  }
  assert.equal(chapterTimeline({...movie,max:3599}).format(85),'1:25');
});

test('timestamps use stable hours and chapter labels respect half-open millisecond intervals', () => {
  const t = chapterTimeline(movie);
  assert.equal(t.format(60),'0:01:00');
  assert.equal(t.format(3665),'1:01:05');
  assert.equal(t.label(60),'Opening');
  assert.equal(t.label(60.5),'Scene two');
  assert.equal(t.label(120),'No chapter');
  assert.equal(t.label(150),'Chapter 4');
  assert.equal(t.label(7200),'End');
  assert.equal(movie.chapters[0].title,'Scene two');
});

test('jump to the adjacent playable chapter, including from gaps and the end', () => {
  const t = chapterTimeline(movie);
  for (const [from,previous,next] of [[5,5,61],[61,0,150],[90,0,150],[120,61,150],[150,61,150],[7200,150,7200]]) {
    assert.equal(t.adjacent(from,-1),previous);
    assert.equal(t.adjacent(from,1),next);
  }
});

test('coarse steps stop at reachable chapter starts; fine steps traverse gaps and clamp',()=>{
  const t=chapterTimeline(movie);
  for (const [from,delta,to] of [[58,5,61],[64,-5,61],[61,-1,60],[61,1,62],[119,5,124],
    [147,5,150],[150,-5,145],[0,-1,0],[7199,5,7200]]) assert.equal(t.move(from,delta),to);
});

const cues=Array.from({length:1000},(_,i)=>({asset:i.toString(16).padStart(64,'0'),start_ms:i*1000,end_ms:i*1000+1000}));
test('preview targets are bounded, unambiguous whole seconds from scoped handles only',()=>{
  const ranges=previews=>previewRanges({...movie,previews});
  assert.equal(ranges(cues).length,64);
  assert.equal(chapterTimeline({...movie,chapters:cues}).entries.length,64);
  for (const patch of [{asset:'https://invalid.example/'},{asset:'z'.repeat(64)},{url:'private'},
      {start_ms:-1},{end_ms:7200001},{start_ms:1},{end_ms:0},{start_ms:NaN}]) {
    assert.deepEqual(ranges([{...cues[0],...patch}]),[]);
  }
  assert.deepEqual(ranges([cues[0],cues[0]]),[]);
  assert.equal(ranges([{...cues[0],start_ms:1,end_ms:1001}])[0].seconds,1);
});

function previewDOM(t) {
  const original = globalThis.document;
  t.after(() => {
    if (original === undefined) delete globalThis.document;
    else globalThis.document = original;
  });
  const decodes = [];
  globalThis.document = {createElement:() => ({
    style:{}, dataset:{}, focus(){document.activeElement=this;}, after(node){this.tools=node;}, setAttribute(k,v){this[k]=v;}, removeAttribute(k){delete this[k];},
    append(...children){ this.children=children; }, get valueAsNumber(){ return Number(this.value); },
    prepend(node){ node.remove(); this.visible=node; node.parentNode=this; },
    remove(){if(this.parentNode?.visible===this) delete this.parentNode.visible; this.parentNode=null;},
    cloneNode(){return Object.assign(document.createElement('img'),{src:this.src});},
    decode(){ return new Promise(resolve=>decodes.push(resolve)); },
  })};
  return decodes;
}
const still = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAADUlEQVR4nGP4z8AARAAI/gH/xp559wAAAABJRU5ErkJggg==','base64');

test('Display only publishes the current draft still and discards pending decodes on close', async t => {
  const decodes=previewDOM(t);
  const action = {id:2,key:'film.seek',params_schema:{seek:'uint'}};
  const assets = ['a'.repeat(64),'b'.repeat(64),'https://example.invalid','c'.repeat(64)];
  const hint = {...movie,field:'film.position',param:'seek',previews:assets.map((asset,i)=>
    ({asset,start_ms:i*10000,end_ms:(i+1)*10000}))};
  const doc = {actions:[action],fields:[{key:hint.field,id:1,type:'uint'}]};
  const calls = [];
  let box;
  const card = {after(node){ box=node; },focus(){}};
  const control = displayAdjustment(card,action,hint,doc,new Map([[1,0]]),assert.fail,async asset=>{
    calls.push(asset);
    return asset === assets[3] ? new Uint8Array(256*1024+1) : still;
  });
  control.open();
  const [header,input,,cancel] = box.children;
  const [frame] = header.children;
  const seek = n => { input.value=n; input.oninput(); };
  await Promise.resolve();
  seek(10);
  await Promise.resolve();
  decodes[1]();
  await Promise.resolve();
  assert.equal(frame.visible.dataset.previewAsset, assets[1]);
  seek(19); seek(20);
  assert.equal(frame.visible,undefined);
  seek(30);
  await Promise.resolve();
  assert.equal(decodes.length,2);
  input.tools.children[1].onclick();
  assert.equal(input.valueAsNumber,0);
  await Promise.resolve();
  cancel.onclick(); decodes[0]();
  await Promise.resolve();
  assert.equal(frame.visible,undefined);
  assert.deepEqual(calls,[assets[0],assets[1],assets[3]]);
});

test('three reusable thumbnail targets, stale decodes and privacy withdrawal never dispatch',async t=>{
  const decodes=previewDOM(t);
  const action={id:2,key:'film.seek',params_schema:{seek:'uint'}};
  const hint={...movie,field:'position',param:'seek',previews:cues};
  const composition={artwork:true};
  const doc={actions:[action],fields:[{key:hint.field,id:1,type:'uint'}],meta:{ozma_ir:{composition}}};
  const values=new Map([[1,10]]), calls=[],sent=[];
  let box;
  const control=displayAdjustment({after(node){box=node;},focus(){}},action,hint,doc,values,
    payload=>sent.push(payload),async asset=>{calls.push(asset);return still;});
  control.open();
  const [header,input,apply]=box.children;
  const strip=input.tools.children.at(-1), buttons=strip.children;
  assert.deepEqual(buttons.map(b=>b.dataset.seconds),[9,10,11]);
  await Promise.resolve();
  for(const n of [24,32,46]) {input.value=n;input.oninput();}
  assert.equal(calls.length,3);
  decodes.slice().forEach(done=>done());
  await Promise.resolve();await Promise.resolve();
  assert.deepEqual(calls.slice(3),[46,45,47].map(i=>cues[i].asset));
  assert.ok(buttons.every(b=>!b.visible));
  decodes[3](); decodes[5](); await Promise.resolve();
  assert.equal(header.children[0].visible.dataset.previewAsset,cues[46].asset);
  buttons[2].focus(); buttons[2].onclick();
  assert.equal(document.activeElement,buttons[1]);
  assert.equal(input.valueAsNumber,47);
  assert.equal(buttons[1]['aria-pressed'],'true');
  values.set(1,12);control.update([{fieldId:1}]);
  input.tools.children[1].onclick();
  assert.equal(input.valueAsNumber,10);
  await Promise.resolve();
  composition.artwork=false;control.update([]);
  decodes.forEach(done=>done());await Promise.resolve();
  assert.equal(strip.style.display,'none');
  assert.ok(buttons.every(b=>!b.visible));
  assert.equal(header.children[0].visible,undefined);
  values.delete(1);control.update([{fieldId:1}]);
  input.oninput(); buttons[2].onclick();apply.onclick();
  assert.deepEqual(sent,[]);
});

function fixture(request, options = {}) {
  const states = [];
  const editor = adjustment({min:0,max:100,step:5,value:40,request,...options}, state => states.push(state));
  editor.open();
  return {editor, state:() => states.at(-1)};
}

test('Display previews chapters on its native range and rejects a closed socket only on Apply', async t => {
  const original = globalThis.document;
  t.after(() => {
    if (original === undefined) delete globalThis.document;
    else globalThis.document = original;
  });
  globalThis.document = {createElement:() => ({
    style:{}, dataset:{}, focus(){}, remove(){}, after(node){this.tools=node;}, setAttribute(key,value){ this[key]=value; },
    append(...children){ this.children=children; }, get valueAsNumber(){ return Number(this.value); },
  })};
  let box;
  const card = {after(node){ box=node; },focus(){}};
  const action = {id:2,key:'film.seek',params_schema:{seek:'uint'}};
  const hint = {...movie,max:6000,field:'film.position',param:'seek'};
  const doc = {actions:[action],fields:[{key:hint.field,id:1,type:'uint'}]};
  const sent = [];
  const values = new Map([[1,10]]);
  const control = displayAdjustment(card,action,hint,doc,values,payload=>{ sent.push(payload); return false; });
  control.open();
  const [output,input,apply] = box.children;
  const page = (key,shiftKey=false) => box.onkeydown({key,shiftKey,target:input,preventDefault(){},stopPropagation(){}});
  assert.equal(input.type,'range');
  page('PageDown');
  assert.equal(input.valueAsNumber,61);
  assert.match(output.textContent,/Preview 0:01:01 .*Scene two\nLive 0:00:10 · Opening/);
  page('PageUp');
  assert.equal(input.valueAsNumber,0);
  input.value='160'; input.oninput();
  values.set(1,11); control.update([{fieldId:1}]);
  assert.match(input['aria-valuetext'],/0:02:40 .*Chapter 4/);
  const [prev,reset,next,back,finer,fine,forward]=input.tools.children;
  assert.match(reset.textContent,/0:00:10/);
  reset.onclick(); assert.equal(input.valueAsNumber,10);
  next.onclick(); assert.equal(input.valueAsNumber,61);
  finer.onclick(); assert.equal(input.valueAsNumber,60);
  forward.onclick(); assert.equal(input.valueAsNumber,61);
  fine.onclick(); assert.equal(input.valueAsNumber,62);
  back.onclick(); assert.equal(input.valueAsNumber,61);
  prev.onclick(); assert.equal(input.valueAsNumber,0);
  page('r'); page('ArrowRight'); page('ArrowRight',true);
  assert.equal(input.valueAsNumber,16);
  page('PageDown'); page('PageDown'); forward.onclick(); forward.onclick();
  assert.deepEqual(sent,[]);
  const pending=apply.onclick();
  assert.equal(reset['aria-disabled'],'true');
  reset.onclick(); page('ArrowLeft');
  assert.equal(input.valueAsNumber,160);
  await pending;
  assert.deepEqual(sent,[{seek:160}]);
  assert.equal(box.dataset.manipulation,'rejected');
  assert.match(output.textContent,/Declined .*\nLive 0:00:11/);
  assert.equal(reset['aria-disabled'],'false');
  control.dispose(); control.open();
  assert.match(reset.textContent,/0:00:11/);
  assert.equal(input.valueAsNumber,11);
  assert.deepEqual(sent,[{seek:160}]);
});

test('preview snaps and clamps, live updates preserve draft until cancel', () => {
  let calls = 0;
  const {editor, state} = fixture(() => calls++);
  for (const [input,expected] of [[-12,0],[101,100],[73,75]]) {
    editor.preview(input);
    assert.equal(state().draft,expected);
  }
  editor.observe(30);
  assert.deepEqual(state(),{phase:'preview',draft:75,live:30});
  editor.close(); editor.open();
  assert.equal(state().draft,30);
  assert.equal(calls,0);
});

test('an acknowledgement does not change live state; a differing reading reconciles', async () => {
  const calls = [];
  const {editor,state} = fixture(async n => { calls.push(n); return {status:'acknowledged'}; });
  editor.preview(61);
  const pending = editor.submit();
  assert.equal(state().phase,'request');
  editor.preview(20); editor.submit();
  await pending;
  assert.deepEqual(state(),{phase:'acknowledged',draft:60,live:40});
  editor.close(); editor.open(); editor.submit();
  assert.deepEqual(calls,[60]);
  editor.observe(55);
  assert.deepEqual(state(),{phase:'reconciled',draft:55,live:55});
});

test('an early reading wins over late response', async () => {
  const {editor,state} = fixture(async () => ({status:'rejected'}));
  editor.preview(65);
  const pending = editor.submit();
  editor.observe(65);
  await pending;
  assert.deepEqual(state(),{phase:'confirmed',draft:65,live:65});
});

test('rejection and unknown outcomes preserve the live reading', async () => {
  for (const status of ['rejected','uncertain',undefined]) {
    const {editor,state} = fixture(async () => {
      if (!status) throw Error('offline');
      return {status};
    }, {min:0.1,step:0.1});
    editor.preview(0.1 + 0.2);
    await editor.submit();
    assert.deepEqual(state(),{phase:status ?? 'uncertain',draft:0.3,live:40});
  }
});
