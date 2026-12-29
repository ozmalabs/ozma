// Nearest-rank p95 of measured durations. Never sort the caller's sample window.
function p95(values) {
  if (!Array.isArray(values)) return null;
  const valid = values.filter(ms => Number.isFinite(ms) && ms >= 0);
  valid.sort((a, b) => a - b);
  return valid.length ? valid[Math.ceil(valid.length * 0.95) - 1] : null;
}

// Host supplies available incremental budgets after reserving capture, audio,
// display and resident references. A zero result requires stopping admission.
export function mediaWindow({freeBytes,packetBytes,linkBps,audioBps,deadlineMs,
  processMs,micPending,micAgeMs,observedMs,expiresMs},now=Date.now()) {
  if(![freeBytes,packetBytes,linkBps,audioBps,deadlineMs,processMs,micPending,micAgeMs,
    observedMs,expiresMs,now].every(v=>Number.isFinite(v)&&v>=0)||!packetBytes||!deadlineMs)
    throw RangeError('media budget');
  if(freeBytes<packetBytes || linkBps<=audioBps)return 0;
  const cost=processMs+8000*packetBytes/(linkBps-audioBps);
  if(cost>deadlineMs)return 0;
  if(now<observedMs || now>=expiresMs || micPending>=3 || micAgeMs>=50)return 1;
  return Math.min(8,Math.floor(freeBytes/packetBytes),Math.floor(deadlineMs/cost));
}

// Predict pressure from interval costs, never lifetime high-water marks. The
// admission gate in the transport remains authoritative for every packet.
export function audioPressure(){
  const stages=['Capture','PcmQueue','Encode','PacketQueue','TransportAdmission','TransportWrite'];
  let previous,at,mean=20,until=0,level=0;
  return (s,now)=>{
    if(!Number.isFinite(now)||now<0||now<=at)return level;
    const sample=stages.map(k=>[s['mic'+k+'Samples'],s['mic'+k+'TotalMs']]);
    const signals=s.micWorkerPressure+s.micWorkletPressure;
    if(!Number.isSafeInteger(signals)||!sample.flat().every(x=>Number.isFinite(x)&&x>=0))return 0;
    const prior=previous,interval=now-at;
    previous={sample,signals,drops:s.micQueueDrops};at=now;
    if(!prior||sample.some(([n,t],i)=>n<prior.sample[i][0]||t<prior.sample[i][1])){
      mean=20;until=0;return level=0;
    }
    let age=0;
    sample.forEach(([n,t],i)=>{
      const [pn,pt]=prior.sample[i];
      if(n>pn)age+=(t-pt)/(n-pn);
    });
    const projected=age+Math.max(0,age-mean);
    if(age)mean=.75*mean+.25*age;
    const stalled=sample[0][0]>prior.sample[0][0]&&sample[4][0]===prior.sample[4][0];
    const next=s.micQueueDrops>prior.drops||projected>=75||stalled||interval>=150?2:
      signals>prior.signals||projected>=42||interval>=80?1:0;
    if(next>=level||now>=until){level=next;until=now+(level===2?500:200);}
    return level;
  };
}

async function supported(name, config) {
  try {
    const result = await globalThis[name]?.isConfigSupported?.(config);
    return result?.supported === true;
  } catch {
    return false;
  }
}

async function gpuAvailable() {
  try {
    const adapter = await globalThis.navigator?.gpu?.requestAdapter?.();
    return adapter === undefined ? null : adapter !== null;
  } catch {
    return null;
  }
}

function memoryGiB() {
  try {
    const value = globalThis.navigator?.deviceMemory;
    return Number.isFinite(value) && value > 0 ? value : null;
  } catch {
    return null;
  }
}

/**
 * Snapshot for one codec and frame size. Pass only recent samples for this workload.
 * Fresh while observedMs <= nowMs < expiresMs. Codec flags mean confirmed support;
 * a WebGPU adapter says nothing about hardware codec acceleration. Memory is the
 * browser's approximate device capacity, not currently available memory.
 */
export async function observeResources({ codec, width, height, samples,
  nowMs = Date.now(), ttlMs = 5000 }) {
  const expiresMs = nowMs + ttlMs;
  if (!Number.isFinite(nowMs) || !Number.isFinite(ttlMs) || ttlMs < 0 || !Number.isFinite(expiresMs)) {
    throw new RangeError('Expected finite timestamps and a nonnegative TTL');
  }
  const valid = typeof codec === 'string' && codec.trim().length > 0 &&
    [width, height].every(n => Number.isInteger(n) && n > 0 && n <= 0xffffffff);
  const snapshot = {
    observedMs: nowMs, expiresMs,
    encodeMs: p95(samples?.encodeMs), decodeMs: p95(samples?.decodeMs),
    processMs: p95(samples?.processMs), memoryGiB: memoryGiB(),
  };
  const [encode, decode, gpu] = await Promise.all([
    valid && supported('VideoEncoder', { codec, width, height, bitrate: 2_000_000,
      framerate: 30, latencyMode: 'realtime',
      ...(codec.startsWith('avc1') ? { avc: { format: 'annexb' } } : {}) }),
    valid && supported('VideoDecoder', { codec, codedWidth: width, codedHeight: height,
      optimizeForLatency: true }),
    gpuAvailable(),
  ]);
  return { ...snapshot, encode, decode, gpu };
}
