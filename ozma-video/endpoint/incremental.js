// SPDX-License-Identifier: AGPL-3.0-only
import {representationStream} from './graph.js';

const tick=n=>typeof n==='bigint'&&n>=0n&&n<=0xffffffffffffffffn;
const valid=n=>Number.isSafeInteger(n)&&n>=0;
const label=id=>typeof id==='string'&&id.length<=128&&id.trim().length>0;
const bounded=a=>Array.isArray(a)&&a.length<=32;

// One trusted local owner per viewer, source and epoch. Deltas contain graph
// routes, never pictures. Keep interned work objects immutable. The reference
// is the receiver's opaque generation; replace it on reset. No signalling or
// probing here: profiles must already have evidence from decoderProfiles.
export function incrementalCatalogue({dispatcher,profiles,canView,present,epoch,width,height,
  clock=Date.now,capacity=32}){
  const size=width*height*4;
  if(!tick(epoch)||![width,height].every(n=>valid(n)&&n>0&&n<=8192)||size>64*1024*1024||
     !valid(capacity)||!capacity||capacity>32||![canView,present,clock].every(f=>typeof f==='function'))
    throw TypeError('incremental catalogue');
  let entries=new Map(),revision=0,closed=false;
  const stream=representationStream({dispatcher,profiles,canView,present,clock});
  function prune(now){
    for(const [id,r] of entries)if(now>=r.resources.expiresMs)entries.delete(id);
  }

  // Apply one ordered delta atomically. Never skip a possible withdrawal.
  function apply({revision:next,upsert=[],withdraw=[]}){
    if(closed||!valid(next)||next!==revision+1||!bounded(upsert)||!bounded(withdraw)||
       upsert.length>capacity||withdraw.length>capacity)return false;
    const now=clock();
    if(!valid(now))return false;
    prune(now);
    const staged=new Map(entries),seen=new Set();
    for(const id of withdraw){
      if(!label(id)||seen.has(id))return false;
      seen.add(id);staged.delete(id);
    }
    for(const item of upsert){
      if(!item)return false;
      const {id,kind,reference,resources,work,operations,lease,maxError,networkMs,ready,compatible}=item;
      const codec=['avc','hevc','av1'].indexOf(kind)+1;
      if(!label(id)||seen.has(id)||(!codec&&kind!=='regional'&&kind!=='raw')||
         !reference||typeof reference!=='object'||typeof lease!=='function'||ready!==true||
         !valid(maxError)||maxError>255||!bounded(work)||!bounded(operations)||
         !valid(resources?.observedMs)||resources.observedMs>now||
         !valid(resources.expiresMs)||resources.expiresMs<=now||
         (item.width!==undefined&&item.width!==width)||(item.height!==undefined&&item.height!==height))return false;
      seen.add(id);
      let profile;
      if(codec){
        const {profile:p=0,error=0,corrected=false}=item.profile??{};
        if(item.profile?.codec!==codec||!valid(p)||p>1||!valid(error)||error>255||typeof corrected!=='boolean')return false;
        profile={codec,profile:p,error,corrected};
      }
      // A resource refresh preserves prediction. Removal, expiry or a change
      // of representation invalidates history even if a caller reuses a handle.
      const old=entries.get(id);
      const same=old?.reference===reference&&old.kind===kind&&old.profile?.profile===profile?.profile&&
        old.profile?.corrected===profile?.corrected&&old.profile?.error===profile?.error;
      staged.set(id,{id,kind,reference,profile,width,height,lease,maxError,networkMs,ready,compatible,site:item.site,
        work:work.slice(),operations:operations.slice(),resources:{...resources},generation:same?old.generation:{}});
    }
    if(staged.size>capacity)return false;
    entries=staged;revision=next;return true;
  }

  // Bind all candidates to the same authenticated target. prepare(once) must
  // stage a receiver result without advancing visible state. The digest covers
  // packed RGBA8, including for regional reconstruction (not a tile hash tree).
  async function deliver({sequence,digest,limits,frames}){
    if(closed||!tick(sequence)||!bounded(frames)||frames.length>capacity||
       typeof digest!=='string'||!/^[0-9a-f]{64}$/.test(digest))return null;
    prune(clock());
    const offers=[],seen=new Set();
    for(const f of frames){
      if(!label(f?.id)||seen.has(f.id))return null;
      const {id,reference,base,prepare}=f,r=entries.get(id);
      seen.add(id);
      if(!r||reference!==r.reference||typeof prepare!=='function'||
         (base!==null&&(!tick(base)||base>=sequence||r.kind==='raw')))continue;
      const current=()=>!closed&&entries.get(id)===r&&clock()<r.resources.expiresMs;
      offers.push({...r,base,reference:r.generation,lease:()=>current()&&r.lease()===true&&current(),
        async prepare(once){
          const frame=await prepare(once);
          if(!current()||frame?.epoch!==epoch||frame.sequence!==sequence||frame.missing||
             !(frame.pixels instanceof Uint8Array)||frame.pixels.length!==size)return null;
          const pixels=new Uint8Array(frame.pixels);
          const hash=new Uint8Array(await crypto.subtle.digest('SHA-256',pixels));
          if(!hash.every((b,i)=>b===parseInt(digest.slice(i*2,i*2+2),16)))return null;
          return {id,kind:r.kind,epoch,sequence,pixels,digest};
        }});
    }
    return offers.length?stream.deliver({epoch,sequence,offers,limits}):null;
  }
  function close(){closed=true;entries.clear();stream.close();}
  return Object.freeze({apply,deliver,close});
}
