// SPDX-License-Identifier: AGPL-3.0-only
// Dedicated ordered OVT1 channel. A failed confirmation requests a seed on
// the next window; never promote unverified deltas to the visible output.
export function motionLink({link,TemporalReceiver,ProgressiveReceiver,width,height,epoch,revision,canView,onFrame,onClose,onError,onPreview,tolerance,windowSize=1,adaptive=false,wireReceiver,windowLimit}) {
  if(!Number.isInteger(windowSize)||windowSize<1||windowSize>8||
     windowSize*(width*height*4+1024)>68*1024*1024)throw RangeError('motion window');
  if(tolerance!==undefined && (!Number.isInteger(tolerance)||tolerance<0||tolerance>255))throw RangeError('tolerance');
  if(![width,height].every(n=>Number.isInteger(n)&&n>0&&n<=8192)||width*height>16777216 ||
     typeof canView!=='function'||typeof onFrame!=='function')throw TypeError('motion configuration');
  let partial,header,pass=0;
  const receiver=wireReceiver??new TemporalReceiver(width,height,epoch,revision);
  let closed=false, busy=false, last=0n, needsSeed=true;
  const queue=[];
  let remaining=0,first=true;
  const stats={pictures:0,seeds:0,losses:0,bytes:0,suppressed:0,reports:0,peakPending:0,invalid:0};
  function close() {
    if(closed)return;
    closed=true;
    queue.length=0;
    link.removeEventListener('message',message);
    link.removeEventListener('close',close);
    link.removeEventListener('error',close);
    partial?.free();if(wireReceiver)receiver.close();else receiver.free();link.close();onClose?.();
  }
  function permitted() {
    if(!closed && canView()===true && !closed)return true;
    close();return false;
  }
  async function message(event) {
    try {
      if(!permitted())return;
      if(!(event.data instanceof ArrayBuffer)||event.data.byteLength>width*height*4+1024)throw Error('motion size');
      if(busy) {
        if(queue.length>=windowSize-1)throw Error('motion window overflow');
        queue.push(event);
        stats.peakPending=Math.max(stats.peakPending,queue.length);
        return;
      }
      busy=true;
      while(event && permitted()) {
        await consume(event);
        event=queue.shift();
      }
      busy=false;
    } catch(e) {close();onError?.(e);}
  }
  function report(data) {
      if(remaining)return;
      const ack=new Uint8Array(adaptive?41:40);
      ack.set(data.subarray(1,41));
      if(needsSeed)ack.fill(0,8,40);
      if(adaptive) {
        const limit=windowLimit?windowLimit():windowSize;
        if(!Number.isInteger(limit)||limit<0||limit>8)throw Error('invalid window limit');
        if(!limit){close();return;}
        if(!permitted())return;
        ack[40]=Math.min(windowSize,limit);
      }
      link.send(ack);stats.reports++;
  }
  async function consume(event) {
      let data=new Uint8Array(event.data),progressive;
      stats.bytes+=data.length;
      if(!partial) {
        first=remaining===0;
        if(adaptive) {
          const left=(data[0]>>4)&7;
          if(!(data[0]&128)||left>=windowSize||(!first && left!==remaining-1))throw Error('motion countdown');
          data[0]&=15;
          remaining=left;
        } else remaining=first?windowSize-1:remaining-1;
        if(first)stats.maxWindow=Math.max(stats.maxWindow??0,remaining+1);
      }
      if(partial) {
        if(data.length>width*height+22)throw Error('progressive size');
        progressive=partial.apply(data);
        if(++pass<4) {
          if(progressive && permitted())onPreview?.({pixels:progressive,maxError:[63,15,3][pass-1]});
          return;
        }
        partial.free();partial=undefined;data=header;data[0]=0;
      } else if(data[0]===2 || data[0]===3) {
        const stream=data[0]===3;
        if(last!==0n || data.length!==(stream?53:89) || new DataView(data.buffer).getBigUint64(1)!==1n)throw Error('progressive header');
        const geometry=new DataView(data.buffer,stream?45:41);
        if(geometry.getUint32(0,true)!==width||geometry.getUint32(4,true)!==height)throw Error('progressive geometry');
        partial=new ProgressiveReceiver(data.subarray(41),width*height*4+(stream?76:52),tolerance);
        header=data.slice(0,41);return;
      }
      if(data.length<41 || data.length>width*height*4+1024 || data[0]>1)throw Error('motion envelope');
      const sequence=new DataView(data.buffer).getBigUint64(1);
      if(sequence!==last+1n)throw Error('motion sequence');
      if(needsSeed && data[0]) {
        if(first)throw Error('motion dependency');
        last=sequence;stats.suppressed++;report(data);return;
      }
      const payload=progressive??data.subarray(41);
      const invalidate=()=>{
        needsSeed=true;last=sequence;stats.invalid++;stats.suppressed++;report(data);
      };
      let pixels;
      try { pixels=data[0]?await receiver.apply(sequence,payload):payload; }
      catch {if(permitted())invalidate();return;}
      if(!data[0]) {await receiver.seed(sequence,pixels);stats.seeds++;}
      const digest=new Uint8Array(await crypto.subtle.digest('SHA-256',pixels));
      if(!permitted())return;
      if(!digest.every((v,i)=>v===data[9+i])) {
        if(data[0])return invalidate();
        throw Error('motion digest mismatch');
      }
      stats.pictures++;last=sequence;
      const keep=await onFrame({sequence,pixels,seed:data[0]===0});
      if(!permitted())return;
      needsSeed=keep===false;
      if(needsSeed)stats.losses++;
      report(data);
  }
  link.binaryType='arraybuffer';
  link.addEventListener('message',message);
  link.addEventListener('close',close);
  link.addEventListener('error',close);
  return {close,stats:()=>({...stats,closed})};
}
