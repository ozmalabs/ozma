// SPDX-License-Identifier: AGPL-3.0-only
import {captureLedger} from './ledger.js';

const valid=n=>Number.isSafeInteger(n)&&n>=0;
function fresh(r,scope,workload,now){
  return r&&[r.observedMs,r.linkBps,r.audioBps,r.freeBytes].every(valid)&&
    r.observedMs<=now&&now-r.observedMs<5000&&r.linkBps>r.audioBps&&
    (r.scope===undefined||r.scope===scope)&&(r.workload===undefined||r.workload===workload);
}

// Start once HD camera + microphone are running. currentScope must return the
// same opaque scope object only while this track, workload and grant are live.
// Host callbacks are synchronous. Stop before replacing capture or on teardown.
export function continuousCapture(client,{scope,workload,currentScope,canReduce,resources,bytes,
  ledger=captureLedger(),intervalMs=1000,onError=console.error}={}){
  if(!scope||typeof scope!=='object'||!workload||!valid(bytes)||!bytes||
     ![currentScope,canReduce,resources,onError].every(f=>typeof f==='function')||
     !Number.isInteger(intervalMs)||intervalMs<250||intervalMs>10000)
    throw TypeError('invalid continuous capture policy');

  let timer,active=true,strikes=0;
  function stop(){active=false;clearInterval(timer);}
  function live(){
    if(!active||currentScope()!==scope||!active)return false;
    const state=client.capture_state();
    // status() also reports the latest nonterminal event (e.g. keyframe_request).
    return state?.video===true&&state.audio===true&&!state.error&&!state.errorCode&&
      !['closing','closed','bye','error'].includes(client.status?.());
  }
  const hd=s=>s&&!s.closed&&s.cameraWidth===1280&&s.cameraHeight===720;
  if(!live())return stop;
  let start=client.stats(),last=performance.now(),wall=Date.now();
  if(!hd(start))return stop;
  timer=setInterval(check,intervalMs);
  return stop;

  async function check(){
    if(!active)return;
    try{
      if(!live())return stop();
      const end=client.stats(),time=performance.now(),now=Date.now(),elapsedMs=time-last;
      const timely=elapsedMs>=intervalMs*0.9&&elapsedMs<=intervalMs*2&&now>wall&&now-wall<=intervalMs*2;
      const p=ledger.observe({scope,workload,start,end:timely?end:null,elapsedMs,bytes,now});
      start=end;last=time;wall=now;
      if(!hd(end))return stop();
      // A failed admission alone is not pressure (e.g. too few samples).
      // Drops are usable signals only alongside continued A/V progress.
      if(!timely||!p||p.cameraErrors||p.micErrors||!valid(p.bps)||!valid(p.audioBps)||
         ![p.cameraFrames,p.cameraEncoded,p.cameraSent,p.cameraBytes,p.micPackets,p.micBytes,p.samples]
           .every(n=>n>0)){
        strikes=0;return;
      }
      const r={...resources()};
      if(!fresh(r,scope,workload,Date.now())||canReduce()!==true){strikes=0;return;}
      const pressure=p.bps>r.linkBps-Math.max(r.audioBps,p.audioBps)||bytes>r.freeBytes||
        p.micDrops>0||p.cameraDropped>=2||p.cameraFrames-p.cameraEncoded>=4;
      strikes=pressure?strikes+1:0;
      if(strikes<2)return;
      // Fence synchronous host callbacks and disarm before issuing the one
      // in-place request. Never retry a rejected or pending encoder change.
      if(!live()||!hd(client.stats())||!fresh(r,scope,workload,Date.now()))return stop();
      stop();
      await client.reduce_camera_load();
    }catch(error){stop();onError(error);}
  }
}
