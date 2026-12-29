// SPDX-License-Identifier: AGPL-3.0-only
// Drop before the first fragment rather than queuing an obsolete access unit.
export function pacedChannel(transport, {bps, burstBytes, clock = () => performance.now()}) {
  if (!Number.isSafeInteger(burstBytes) || burstBytes <= 0) throw RangeError('burstBytes');
  let available=burstBytes, last=clock(), sentBytes=0, rejected=0, rate=0;
  if (!Number.isFinite(last)) throw RangeError('clock');
  function refill() {
    const now=clock();
    if (!Number.isFinite(now) || now<last) throw RangeError('clock');
    available=Math.min(burstBytes,available+(now-last)*rate/8000);
    last=now;
  }
  function setRate(value) {
    if (!Number.isSafeInteger(value) || value<0) throw RangeError('bps');
    refill(); rate=value;
    if (!rate) available=0;
  }
  setRate(bps);
  return {
    listen:(...args)=>transport.listen(...args), setRate,
    send(packets) {
      refill();
      const size=packets.reduce((n,p)=>n+p.byteLength,0);
      if (!rate || size>available || !Number.isSafeInteger(size) || size<=0) {
        rejected++; return false;
      }
      available-=size;
      if (transport.send(packets)!==true) {rejected++;return false;}
      sentBytes+=size;return true;
    },
    stats:()=>({bps:rate,sentBytes,rejected})
  };
}
