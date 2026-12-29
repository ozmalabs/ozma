// SPDX-License-Identifier: AGPL-3.0-only
import { encodeOperation, operationReceiver } from './operations.js';
import { hybridReceiver } from './hybrid.js';

// The authenticated frame manifest supplies the expected tile count and global
// sequence. Tile sequences are independent because unchanged tiles are omitted.
export function tiledReceiver({ Reconstruction, TemporalReceiver, revision, width, height, tile, canView, onRefresh, onFrame, onRegions, includeUpdates=false,updatesOnly=false }) {
  if (![width,height,tile].every(v=>Number.isInteger(v) && v>0 && v<=8192) ||
      width*height>16777216 || ![canView,onRefresh,onFrame,Reconstruction].every(f=>typeof f==='function'))
    throw TypeError('invalid tiled receiver');
  const cols=Math.ceil(width/tile), total=cols*Math.ceil(height/tile);
  if(total>4096) throw RangeError('tile count');
  let history=new Map(), current, last, waiting=false, closed=false, busy=false;
  const missing=new Set();
  function close() {closed=true;history.clear();missing.clear();current=undefined;}
  function allowed() {
    try {if(!closed && canView()===true && !closed) return true;} catch {}
    close();return false;
  }
  function reject() {
    if(!waiting && !closed) {waiting=true;onRefresh();}
    return false;
  }
  function receive({epoch,sequence,refresh,count,lost=[]}, records) {
    if(closed || busy) return false;
    busy=true;
    try {
      if(!allowed()) return false;
      if(![epoch,sequence].every(n=>typeof n==='bigint' && n>=0n && n<1n<<64n)) return reject();
      if(last && (epoch<last.epoch || (epoch===last.epoch && sequence<=last.sequence))) return false;
      if(!Array.isArray(lost) || lost.length>total || (lost.length && (refresh||typeof onRegions!=='function')) ||
         typeof refresh!=='boolean' || !Array.isArray(records) || count!==records.length+lost.length || count>total ||
         (refresh ? count!==total : waiting || !last || last.epoch!==epoch || sequence!==last.sequence+1n)) return reject();
      const staged=new Map();
      const absent=new Set(lost);
      if(absent.size!==lost.length || lost.some(id=>!Number.isInteger(id)||id<0||id>=total))return reject();
      const blocked=refresh?new Set():new Set([...missing,...absent]);
      for(const record of records) {
        if(!(record instanceof Uint8Array) || record.length<45) return reject();
        const header=new DataView(record.buffer,record.byteOffset,record.length);
        const id=header.getUint32(0);
        if(id>=total || absent.has(id)) return reject();
        absent.add(id);
        const x=(id%cols)*tile,y=Math.floor(id/cols)*tile;
        const w=Math.min(tile,width-x), h=Math.min(tile,height-y);
        const prior=last?.epoch===epoch && history.get(id);
        if(blocked.has(id)) {
          if(header.getUint32(4)!==0x4f564f31 || record[8]!==0)continue;
          blocked.delete(id);
        }
        if(header.getUint32(4)===0x4f565431) {
          if(!prior || refresh || !TemporalReceiver || typeof revision!=='bigint' || record.length<61 ||
             header.getBigUint64(8)!==epoch || header.getBigUint64(16)!==revision) return reject();
          const decoder=new TemporalReceiver(w,h,epoch,revision);
          try {
            decoder.seed(prior.sequence,prior.pixels);
            const sequence=prior.sequence+1n;
            const pixels=decoder.apply(sequence,record.subarray(4));
            staged.set(id,{epoch,sequence,pixels,x,y,width:w,height:h});
          } catch {return reject();} finally {decoder.free();}
          continue;
        }
        if(header.getBigUint64(9)!==epoch || (refresh && record[8]!==0))return reject();
        if(prior && header.getBigUint64(25)<=prior.sequence) return reject();
        // Stage against a private copy, so malformed later records never partially commit.
        let picture;
        const decoder=operationReceiver({Reconstruction,width:w,height:h,canView:allowed,
          onPicture:p=>{picture={...p,x,y,width:w,height:h};}});
        try {
          if(prior && record[8]!==0) {
            const seed=encodeOperation({kind:'seed',epoch,next:prior.sequence,width:w,height:h,data:prior.pixels});
            if(!decoder.receive(seed)) return reject();
          }
          if(!decoder.receive(record.subarray(4))) return reject();
        } finally {decoder.close();}
        staged.set(id,picture);
      }
      if(!allowed())return false;
      if(refresh) {history=new Map();if(!updatesOnly)current=new Uint8Array(width*height*4);}
      for(const [id,p] of staged) {
        history.set(id,p);
        if(updatesOnly)continue;
        const stride=p.width*4;
        for(let row=0;row<p.height;row++) current.set(p.pixels.subarray(row*stride,(row+1)*stride),((p.y+row)*width+p.x)*4);
      }
      last={epoch,sequence}; waiting=false;
      missing.clear();
      for(const id of blocked)missing.add(id);
      if(missing.size) {
        onRegions({epoch,sequence,missing:[...missing],updates:[...staged].map(([id,p])=>({id,...p,pixels:p.pixels.slice()}))});
        return true;
      }
      const frame={epoch,sequence,changed:count};
      if(!updatesOnly)frame.pixels=current.slice();
      if(includeUpdates||updatesOnly)frame.updates=[...staged].map(([id,p])=>({id,...p,pixels:p.pixels.slice()}));
      onFrame(frame);
      return true;
    } finally {busy=false;}
  }
  // Convert independent exact codec tiles into verified seeds before the
  // same atomic commit as spatial and temporal records. Serialize all calls.
  async function receiveMixed(manifest, records) {
    if(closed || busy || !allowed())return false;
    busy=true;
    try {
      const meta={...manifest};
      if(!Array.isArray(records)||records.length!==meta.count||meta.count>total)return reject();
      let remaining=72*1024*1024;
      const ids=new Set(), batch=[];
      for(const record of records) {
        if(!(record instanceof Uint8Array)||record.length<45||(remaining-=record.length)<0)return reject();
        const copy=new Uint8Array(record);
        const id=new DataView(copy.buffer).getUint32(0);
        if(id>=total||ids.has(id))return reject();
        ids.add(id);batch.push(copy);
      }
      for(const [index,record] of batch.entries()) {
        const view=new DataView(record.buffer);
        if(view.getUint32(4)!==0x4f564331)continue;
        if(record.length<72||record[9]!==0||view.getBigUint64(12)!==meta.epoch)return reject();
        const id=view.getUint32(0),w=Math.min(tile,width-(id%cols)*tile),h=Math.min(tile,height-Math.floor(id/cols)*tile);
        let seed;
        const decoder=hybridReceiver({Reconstruction,width:w,height:h,canView:allowed,
          onFrame:({epoch,sequence,pixels})=>{seed=encodeOperation({kind:'seed',epoch,next:sequence,width:w,height:h,data:pixels});}});
        try {
          if(!await decoder.receive(record.subarray(4))||!seed||!allowed())return reject();
        } finally {decoder.close();}
        const output=new Uint8Array(seed.length+4);
        output.set(record.subarray(0,4));output.set(seed,4);batch[index]=output;
      }
      busy=false;
      return receive(meta,batch);
    } finally {busy=false;}
  }
  return {receive,receiveMixed,close};
}
