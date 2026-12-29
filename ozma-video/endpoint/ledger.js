// SPDX-License-Identifier: AGPL-3.0-only
import {captureAdmission} from './adaptation.js';

const valid=n=>Number.isSafeInteger(n)&&n>=0;
const progress=['cameraFrames','cameraEncoded','cameraSent','cameraBytes','micPackets','micBytes','micLatencySamples'];
const failures=['cameraErrors','cameraDropped','micErrors','micQueueDrops'];
const dimensions=s=>(s?.cameraWidth===1280||s?.cameraWidth===640)&&s.cameraHeight===s.cameraWidth*9/16;
const rate=(bytes,ms)=>Math.ceil(bytes*8000/ms);

// One instance per session. Scope and workload are opaque identity tokens.
// now and resource observedMs are wall-clock milliseconds; elapsedMs is the
// monotonic duration between two client.stats() calls on the same capture.
export function captureLedger(){
  const entries=[];
  function observe({scope,workload,start,end,elapsedMs,bytes,now=Date.now()}={}){
    if(!scope||!workload||!valid(now)||!valid(now+60000))return null;
    const same=p=>p.scope===scope&&p.workload===workload;
    if(!dimensions(start)){
      // No trustworthy profile identity: invalidate both sizes in this context.
      for(const p of entries)if(same(p)&&p.observedMs<=now)
        Object.assign(p,{compatible:false,observedMs:now,expiresMs:now+60000});
      return null;
    }
    const width=start.cameraWidth, height=start.cameraHeight;
    const index=entries.findIndex(p=>same(p)&&p.width===width);
    const previous=entries[index];
    if(previous?.observedMs>now)return null;
    // Replace even on failure: an expired failure must never uncover an older pass.
    if(previous)entries.splice(index,1);
    if(entries.length===16)entries.shift();
    const p={scope,workload,width,height,observedMs:now,expiresMs:now+60000,compatible:false};
    entries.push(p);
    if(previous?.observedMs===now||!end||start.closed||end.closed||
       end.cameraWidth!==width||end.cameraHeight!==height||!valid(bytes)||!bytes||
       !Number.isFinite(elapsedMs)||elapsedMs<=0||elapsedMs>60000||
       ![...progress,...failures].every(k=>valid(start[k])&&valid(end[k])&&end[k]>=start[k])||
       !Number.isFinite(start.micLatencyMaxMs)||start.micLatencyMaxMs<0||
       !Number.isFinite(end.micLatencyMaxMs)||end.micLatencyMaxMs<start.micLatencyMaxMs)return {...p};
    const delta=k=>end[k]-start[k];
    // The peak is cumulative, so retain it as an upper bound, never subtract it.
    // micQueueDrops already includes the per-stage drop counters.
    Object.assign(p,{bytes,elapsedMs,cameraBytes:delta('cameraBytes'),micBytes:delta('micBytes'),
      cameraFrames:delta('cameraFrames'),cameraEncoded:delta('cameraEncoded'),
      cameraErrors:delta('cameraErrors'),micErrors:delta('micErrors'),
      bps:rate(delta('cameraBytes'),elapsedMs),audioBps:rate(delta('micBytes'),elapsedMs),
      samples:delta('micLatencySamples'),micDrops:delta('micQueueDrops'),maxAgeMs:Math.ceil(end.micLatencyMaxMs),
      cameraSent:delta('cameraSent'),cameraDropped:delta('cameraDropped'),micPackets:delta('micPackets')});
    p.compatible=progress.every(k=>delta(k)>0)&&failures.every(k=>delta(k)===0)&&
      valid(p.bps)&&valid(p.audioBps);
    return {...p};
  }
  function choose({scope,workload,resources,canReduce,now=Date.now()}={}){
    const {observedMs,linkBps,audioBps,freeBytes}=resources??{};
    if(!valid(now)||!valid(observedMs)||observedMs>now||now-observedMs>=5000||!valid(audioBps)||
       (resources.scope!==undefined&&resources.scope!==scope)||
       (resources.workload!==undefined&&resources.workload!==workload))return null;
    // Keep the host's audio reservation, increasing it per profile if measured
    // microphone traffic exceeded that reservation.
    const profiles=entries.map(p=>({...p,bps:p.bps+Math.max(0,p.audioBps-audioBps)}));
    return captureAdmission({scope,workload,profiles,now,linkBps,audioBps,freeBytes,
      canReduce:typeof canReduce==='function'?canReduce:undefined});
  }
  return {observe,choose,profiles:()=>entries.map(p=>({...p}))};
}
