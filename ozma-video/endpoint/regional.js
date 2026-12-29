// SPDX-License-Identifier: AGPL-3.0-only
import { tiledReceiver } from './tiles.js';

// Dedicated ordered socket bound to one authenticated source. Hashes detect
// accidental damage; the host authenticates the manifest and channel.
export function regionalLink({link, width,height,tile,epoch,revision,Reconstruction,TemporalReceiver,
  canView,onFrame,onRegions,onClose,onError,pressure=()=>0,updatesOnly=false}) {
  const total=Math.ceil(width/tile)*Math.ceil(height/tile);
  if(total>4096 || typeof onRegions!=='function'||typeof onFrame!=='function'||typeof canView!=='function')
    throw TypeError('regional configuration');
  let closed=false,busy=false,last=0n,missing=[],output;
  const queue=[], stats={frames:0,partial:0,repairs:0,requests:0,bytes:0,damaged:0,shared:0,skippedTicks:0,pressureReports:0};
  stats.tileBytes=0;stats.fullCopyBytes=0;
  const hashes=new Uint8Array(total*32);
  let lastTick=0n,clocked;
  const allowed=()=>!closed && canView()===true && !closed;
  const decoder=tiledReceiver({width,height,tile,revision,Reconstruction,TemporalReceiver,canView:allowed,includeUpdates:true,updatesOnly,
    onFrame:f=>{output=f;},onRegions:f=>{output=f;},onRefresh:()=>{throw Error('invalid regional manifest');}});
  function close(){
    if(closed)return;
    closed=true;queue.length=0;output=undefined;decoder.close();
    link.removeEventListener('message',message);link.removeEventListener('close',close);
    link.removeEventListener('error',close);link.close();onClose?.();
  }
  async function consume(buffer){
    const view=new DataView(buffer),seq=view.getBigUint64(0),count=view.getUint32(40)&0x3fffffff;
    const grouped=!!(view.getUint32(40)&0x40000000);
    clocked??=grouped;
    const tick=grouped?view.getBigUint64(48):seq;
    if(grouped!==clocked||tick<=lastTick||(updatesOnly&&!grouped))throw Error('publication clock');
    if(lastTick)stats.skippedTicks+=Number(tick-lastTick-1n);
    lastTick=tick;
    stats.shared+=view.getUint32(40)>>>31;
    if(seq!==last+1n||count>total)throw Error('regional sequence');
    const records=[],lost=[],seen=new Set();
    let offset=grouped?56:48;
    stats.bytes+=buffer.byteLength;
    const pending=[];
    for(let i=0;i<count;i++) {
      const id=view.getUint32(offset),size=view.getUint32(offset+4);
      if(id>=total||seen.has(id)||size<41||size>tile*tile*4+128||offset+40+size>buffer.byteLength)
        throw Error('regional record');
      seen.add(id);
      const expected=new Uint8Array(buffer,offset+8,32);
      const record=new Uint8Array(size+4);
      new DataView(record.buffer).setUint32(0,id);
      record.set(new Uint8Array(buffer,offset+40,size),4);offset+=40+size;
      pending.push({id,record,expected,hash:crypto.subtle.digest('SHA-256',record.subarray(4))});
      if(pending.length===16||i===count-1){
        const results=await Promise.all(pending.map(p=>p.hash));
        if(!allowed())return close();
        pending.forEach((p,j)=>{
          if(!new Uint8Array(results[j]).every((v,k)=>v===p.expected[k])){lost.push(p.id);stats.damaged++;}
          else records.push(p.record);
        });
        pending.length=0;
      }
    }
    if(offset!==buffer.byteLength)throw Error('regional tail');
    output=undefined;
    if(!decoder.receive({epoch,sequence:seq,refresh:seq===1n,count,lost},records)||!output)
      throw Error('regional decode');
    const frame=output;output=undefined;
    frame.tick=tick;
    stats.tileBytes+=frame.updates.reduce((n,p)=>n+p.pixels.length,0);
    stats.fullCopyBytes+=frame.pixels?.length??0;
    if(grouped){
      for(let i=0;i<frame.updates.length;i+=16){
        await Promise.all(frame.updates.slice(i,i+16).map(async ({id,pixels})=>{
          hashes.set(new Uint8Array(await crypto.subtle.digest('SHA-256',pixels)),id*32);
        }));
        if(!allowed())return close();
      }
    }
    frame.prepareUs=view.getUint32(44);
    if(frame.missing) {
      missing=frame.missing.slice();
      stats.partial++;await onRegions(frame);
    } else {
      const hash=new Uint8Array(await crypto.subtle.digest('SHA-256',grouped?hashes:frame.pixels));
      if(!allowed())return close();
      if(!hash.every((v,i)=>v===view.getUint8(8+i)))throw Error('regional digest');
      frame.digest=Array.from(hash,b=>b.toString(16).padStart(2,'0')).join('');
      if(missing.length)stats.repairs++;
      frame.dirty=frame.updates.map(({x,y,width,height})=>({x,y,width,height}));
      if(!updatesOnly)delete frame.updates;
      missing=[];stats.frames++;await onFrame(frame);
    }
    if(!allowed())return close();
    last=seq;
    if(seq%4n===0n){
      const masks=new Uint32Array(Math.ceil(total/32));
      for(const id of missing)masks[id>>>5]|=1<<(id&31);
      const size=total<=32?12:8+5*masks.filter(Boolean).length;
      const report=new DataView(new ArrayBuffer(size+Number(grouped)));
      report.setBigUint64(0,seq);
      if(total<=32)report.setUint32(8,masks[0]);
      else {
        let pos=8;
        masks.forEach((mask,i)=>{if(mask){report.setUint8(pos++,i);report.setUint32(pos,mask);pos+=4;}});
      }
      if(grouped){
        const level=Math.max(queue.length>=2?1:0,pressure());
        if(![0,1,2].includes(level))throw Error('invalid receiver pressure');
        report.setUint8(size,level);
        if(level)stats.pressureReports++;
        if(!allowed())return close();
      }
      link.send(report.buffer);if(missing.length)stats.requests++;
    }
  }
  async function message({data}) {
    try {
      if(!allowed())return close();
      if(!(data instanceof ArrayBuffer)||data.byteLength<48||data.byteLength>width*height*4+total*168+56||queue.length>=3)
        throw Error('regional window');
      queue.push(data);
      if(busy)return;
      busy=true;
      while(queue.length && !closed){if(!allowed())return close();await consume(queue.shift());}
      busy=false;
    } catch(e){if(!closed){close();onError?.(e);}}
  }
  link.binaryType='arraybuffer';
  link.addEventListener('message',message);link.addEventListener('close',close);link.addEventListener('error',close);
  return {close,stats:()=>({...stats,closed})};
}
