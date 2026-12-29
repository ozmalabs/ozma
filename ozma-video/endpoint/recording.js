// SPDX-License-Identifier: AGPL-3.0-only
import { regionalLink } from './regional.js';

// Bind one trusted, ordered mirror socket to one grant. Register record as a
// message listener BEFORE live decoding or loss injection. The host authenticates
// the socket and calls withdraw on revocation (including while idle). Positions
// are original wire sequences; publication ticks may skip. Only replay decodes
// and verifies payloads. No feedback is sent to the live publisher.
export function regionalRecording({scope,canView,width,height,tile,epoch,revision,
  Reconstruction,TemporalReceiver,maxBytes=64*1024*1024,maxFrames=600}) {
  if(typeof scope!=='string'||!scope.trim()||typeof canView!=='function'||typeof Reconstruction!=='function'||
     ![width,height,tile].every(n=>Number.isInteger(n)&&n>0&&n<=8192)||width*height>16777216||
     ![epoch,revision].every(n=>typeof n==='bigint'&&n>=0n&&n<1n<<64n)||
     ![maxBytes,maxFrames].every(n=>Number.isSafeInteger(n)&&n>0))throw TypeError('recording configuration');
  const total=Math.ceil(width/tile)*Math.ceil(height/tile);
  if(total>4096)throw RangeError('recording tile count');
  const entries=[];
  let bytes=0,last=0n,tick=0n,closed=false,busy=false,decoder;
  function withdraw(){
    closed=true;entries.length=0;bytes=0;decoder?.close();
  }
  function allowed(){
    try {if(!closed&&canView(scope)===true&&!closed)return true;} catch {}
    withdraw();return false;
  }
  // A complete set of independent OVO1 seeds can start a fresh regionalLink.
  // In particular, a full set of predictive records is NOT a seek point.
  function inspect(view){
    const flags=view.getUint32(40),count=flags&0x3fffffff;
    if(!(flags&0x40000000)||count>total||view.getBigUint64(0)!==last+1n||view.getBigUint64(48)<=tick)
      throw Error('recording clock');
    const ids=new Set();
    let anchor=count===total,pos=56;
    for(let i=0;i<count;i++){
      const id=view.getUint32(pos),size=view.getUint32(pos+4);
      pos+=40;
      if(id>=total||ids.has(id)||size<41||size>tile*tile*4+128||pos+size>view.byteLength)
        throw Error('recording record');
      ids.add(id);
      if(view.getUint32(pos)!==0x4f564f31||view.getUint8(pos+4)!==0)anchor=false;
      pos+=size;
    }
    if(pos!==view.byteLength)throw Error('recording tail');
    return anchor;
  }
  function record({data}){
    if(!allowed()||busy)return false;
    try {
      if(!(data instanceof ArrayBuffer)||data.byteLength<56||data.byteLength>width*height*4+total*168+56)
        throw Error('recording size');
      const view=new DataView(data),anchor=inspect(view);
      if(!last&&!anchor)throw Error('missing initial anchor');
      last++;tick=view.getBigUint64(48);
      // Drop whole dependency chains. If the current chain alone overflows,
      // retain nothing until another independent picture arrives.
      while(entries.length&&(entries.length>=maxFrames||bytes+data.byteLength>maxBytes)){
        do {bytes-=entries.shift().data.byteLength;} while(entries.length&&!entries[0].anchor);
      }
      if(data.byteLength>maxBytes||(!entries.length&&!anchor))return false;
      entries.push({position:last,anchor,data:data.slice(0)});bytes+=data.byteLength;
      return true;
    } catch {withdraw();return false;}
  }
  function stats(){
    allowed();
    return {closed,bytes,frames:entries.length,first:entries[0]?.position,last:entries.at(-1)?.position,
      anchors:entries.filter(e=>e.anchor).map(e=>e.position)};
  }
  // A consumer applying updates needs the initial complete tile set. For an
  // arbitrary seek use full frames so internal preroll can remain invisible.
  async function replay({from=entries[0]?.position,to=entries.at(-1)?.position,onFrame,updatesOnly=false}={}){
    if(!allowed())throw Error('recording withdrawn');
    if(busy||typeof onFrame!=='function'||typeof from!=='bigint'||typeof to!=='bigint'||
       !entries.length||from<entries[0].position||to>last||from>to)throw RangeError('recording replay range');
    let start=Number(from-entries[0].position);
    if(updatesOnly&&!entries[start].anchor)throw RangeError('updates require an anchor');
    while(!entries[start].anchor)start--;
    const base=entries[start].position-1n;
    // Await each message handler, including all async digest checks and the
    // consumer callback. Rebase only the outer transport sequence on a copy.
    let message,failure,delivered=0;
    const link={addEventListener(name,fn){if(name==='message')message=fn;},
      removeEventListener(){},send(){},close(){}};
    busy=true;
    try {
      decoder=regionalLink({link,width,height,tile,epoch,revision,Reconstruction,TemporalReceiver,updatesOnly,
        canView:allowed,onError:e=>{failure=e||Error('recording replay failed');},onRegions:()=>{throw Error('damaged recording');},
        async onFrame(frame){
          frame.sequence+=base;
          if(frame.sequence>=from&&allowed()){await onFrame(frame);delivered++;}
        }});
      for(let i=start;i<entries.length&&entries[i].position<=to;i++){
        if(!allowed())throw Error('recording withdrawn');
        const entry=entries[i],data=entry.data.slice(0);
        new DataView(data).setBigUint64(0,entry.position-base);
        await message({data});
        if(!allowed())throw Error('recording withdrawn');
        if(failure){withdraw();throw failure;}
      }
      return delivered;
    } finally {decoder?.close();decoder=undefined;busy=false;}
  }
  return {record,replay,stats,withdraw};
}
