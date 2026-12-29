// SPDX-License-Identifier: AGPL-3.0-only
import {codecStartup} from './hybrid.js';

const hex=bytes=>Array.from(bytes,b=>b.toString(16).padStart(2,'0')).join('');

// The caller supplies only authenticated records already available in this
// session. Packet metadata, never a capability query, builds the offer list.
export async function deliverStartup({frame,raw,representations=[],canView,onFrame,onPreview,
  Reconstruction,ProgressiveReceiver,profiles,store,...limits}) {
  const {width,height,epoch,sequence,digest}=frame;
  if(!/^[0-9a-f]{64}$/.test(digest)||typeof onFrame!=='function'||!Array.isArray(representations)||representations.length>31)
    throw TypeError('startup catalogue');
  const allowed=()=>canView(frame)===true;
  if(!allowed())return null;
  const size=width*height*4;
  const offers=[];
  if(raw instanceof Uint8Array && raw.length===size)
    offers.push({kind:'raw',bytes:size,decodeMs:0,scratchBytes:size,exact:true,ready:true});
  for(const {records,cost} of representations) {
    if(!Array.isArray(records)||![2,5].includes(records.length)||!records.every(r=>r instanceof Uint8Array)||!cost)continue;
    const [header,second]=records,view=new DataView(header.buffer,header.byteOffset,header.length);
    const bytes=records.reduce((n,r)=>n+r.length,0);
    const common={bytes,records,ready:true,exact:true,observedMs:cost.observedMs,expiresMs:cost.expiresMs,
      decodeMs:cost.decodeMs,scratchBytes:cost.scratchBytes};
    if(records.length===2 && header.length>68 && second.length>68 && view.getUint32(0)===0x4f564331 &&
       view.getBigUint64(8)===epoch && view.getBigUint64(16)===sequence && view.getUint16(24)===width &&
       view.getUint16(26)===height && view.getUint32(28)===header.length-68 && !view.getUint32(32) &&
       new DataView(second.buffer,second.byteOffset).getUint32(0)===0x4f565a31 &&
       hex(second.subarray(36,68))===digest && header.subarray(36,68).every((b,i)=>b===second[i+4])) {
      offers.push({...common,kind:'codec',profile:{codec:header[4],profile:view.getUint16(6),error:header[5]},
        preview:{error:header[5],bytes:header.length,decodeMs:cost.previewMs}});
    } else if(records.length===5 && ProgressiveReceiver && header.length===12 && view.getUint32(0)===0x4f5a5031 &&
              view.getUint32(4,true)===width && view.getUint32(8,true)===height && bytes<=size+76) {
      const errors=[63,15,3],pass=errors.findIndex(e=>e<=limits.tolerance);
      const preview=pass<0?undefined:{error:errors[pass],decodeMs:cost.passMs?.[pass],
        bytes:records.slice(0,pass+2).reduce((n,r)=>n+r.length,0)};
      offers.push({...common,kind:'progressive',preview});
    }
  }
  const started=performance.now();
  for(;;) {
    const deadlineMs=limits.deadlineMs-(performance.now()-started);
    if(deadlineMs<0||!allowed())return null;
    const choice=startPicture({...limits,deadlineMs,frame,canView,store,profiles,offers});
    if(!choice)return null;
    const {kind,offer}=choice;
    let pixels=choice.pixels;
    if(kind==='raw')pixels=new Uint8Array(raw);
    if(offer)offers.splice(offers.indexOf(offer),1);
    const preview=p=>{if(allowed()&&choice.preview)onPreview?.(p);};
    if(kind==='codec') {
      const decoder=codecStartup({width,height,epoch,sequence,Reconstruction,canView:allowed,
        tolerance:limits.tolerance??0,onPreview:preview,onFrame:f=>pixels=f.pixels});
      try {for(const record of offer.records)if(!await decoder.receive(record))break;}
      finally {decoder.close();}
      if(!pixels)profiles.invalidate({...offer.profile,width,height,corrected:false});
    } else if(kind==='progressive') {
      let decoder;
      try {
        decoder=new ProgressiveReceiver(offer.records[0],size+76,limits.tolerance);
        for(let i=1;i<=4&&allowed();i++) {
          const output=decoder.apply(offer.records[i]);
          if(i===4)pixels=output;
          else if(output)preview({pixels:output,maxError:[63,15,3][i-1]});
        }
      } catch {pixels=undefined;} finally {decoder?.free();}
    }
    if(!pixels)continue;
    if(kind!=='retained' && hex(new Uint8Array(await crypto.subtle.digest('SHA-256',pixels)))!==digest)continue;
    if(!allowed()||performance.now()-started>limits.deadlineMs)return null;
    onFrame({...frame,pixels});return kind;
  }
}

// Synchronous selection from an authenticated catalogue of ready, exact-ending
// representations. No remote queries or decoder probes on the startup path.
export function startPicture({frame,canView,store,profiles,offers,linkBps,deadlineMs,
  maxBytes,memoryBytes,tolerance=0,now=Date.now()}) {
  const {width,height}=frame;
  const valid=n=>Number.isFinite(n)&&n>=0;
  const size=width*height*4;
  if(![width,height].every(n=>Number.isInteger(n)&&n>=1&&n<=8192)||size>67108864||
    ![deadlineMs,maxBytes,memoryBytes,linkBps,now].every(valid)||!Number.isInteger(tolerance)||
    tolerance<0||tolerance>255||!Array.isArray(offers)||offers.length>32)throw RangeError('startup limits');
  if(canView(frame)!==true||memoryBytes<size)return null;
  const ad=store?.lookup(frame);
  if(ad && canView(frame)===true) {
    const pixels=store.resolve(frame,ad);
    if(pixels && canView(frame)===true)return {kind:'retained',pixels,bytes:0};
  }
  if(!linkBps)return null;
  let best=null;
  for(const offer of offers) {
    const {kind,bytes,decodeMs,scratchBytes,preview,profile}=offer;
    if(!Number.isSafeInteger(bytes)||bytes<=0||bytes>maxBytes||!valid(decodeMs)||!valid(scratchBytes)||
       size+scratchBytes>memoryBytes || offer.ready!==true || offer.exact!==true ||
       !['raw','progressive','codec'].includes(kind))continue;
    if(kind==='raw') {if(bytes!==size)continue;}
    else if(!valid(offer.observedMs)||!valid(offer.expiresMs)||offer.observedMs>now||now>=offer.expiresMs)continue;
    if(kind==='codec' && (!profile||!profiles?.lookup({...profile,width,height,corrected:false})))continue;
    const exactMs=decodeMs+bytes*8000/linkBps;
    if(exactMs>deadlineMs)continue;
    const permit=kind!=='raw' && tolerance>0 && preview && Number.isInteger(preview.error) &&
      preview.error>=0 && preview.error<=tolerance && (kind!=='codec'||profile.error===preview.error) &&
      Number.isSafeInteger(preview.bytes)&&preview.bytes>0&&preview.bytes<=bytes&&
      valid(preview.decodeMs)&&preview.decodeMs<=decodeMs;
    const visibleMs=permit?preview.decodeMs+preview.bytes*8000/linkBps:exactMs;
    if(!best||visibleMs<best.visibleMs||(visibleMs===best.visibleMs&&bytes<best.bytes))
      best={kind,offer,bytes,visibleMs,exactMs,preview:!!permit};
  }
  return canView(frame)===true?best:null;
}
