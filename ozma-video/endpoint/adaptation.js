// SPDX-License-Identifier: AGPL-3.0-only
// Explicitly opt in only when the session permits a reduction in resolution.
export function adaptCamera(client, {canReduce, bandwidthBps=()=>Infinity, onError=console.error,
  intervalMs=1000}={}) {
  if(typeof canReduce!=='function'||!Number.isInteger(intervalMs)||intervalMs<250||intervalMs>10000)
    throw TypeError('invalid camera policy');
  let previous=client.stats(), last=performance.now(), strikes=0, active=true, pending=false;
  const timer=setInterval(check,intervalMs);
  function stop(){active=false;clearInterval(timer);}
  async function check(){
    if(!active || pending) return;
    try {
      if(!client.capture_state().video) return stop();
      const next=client.stats(), now=performance.now(), elapsed=now-last;
      if(elapsed<intervalMs*0.9)return;
      const bps=(next.cameraBytes-previous.cameraBytes)*8000/elapsed;
      const limit=bandwidthBps();
      const stressed=next.micQueueDrops>previous.micQueueDrops || next.cameraDropped-previous.cameraDropped>=2 ||
          next.cameraFrames-next.cameraEncoded>=4 || bps>limit;
      previous=next;last=now;
      strikes=bps>2*limit ? 2 : stressed?strikes+1:0;
      if(strikes<2 || next.cameraWidth<=640 && next.cameraHeight<=360 || canReduce()!==true)return;
      pending=true;
      await client.reduce_camera_load();
      stop();
    } catch(e) {stop();onError(e);}
  }
  return stop;
}
