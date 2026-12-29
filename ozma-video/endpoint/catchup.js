// SPDX-License-Identifier: AGPL-3.0-only
import {regionalLink} from './regional.js';

// One continuously verified decoder for a recorded prefix followed by its
// original live suffix. The live subscription owns feedback independently.
export function catchupReceiver({canReplay,canView,onFrame,maxBytes=32*1024*1024,maxFrames=64,...config}){
  if(![canReplay,canView,onFrame].every(f=>typeof f==='function')||
     !Number.isSafeInteger(maxBytes)||maxBytes<1||maxBytes>128*1024*1024||
     !Number.isSafeInteger(maxFrames)||maxFrames<1||maxFrames>600)throw TypeError('catchup');
  let receive,closed=false,live=false,playing=false,bytes=0,sequence=0n,shown=0;
  const queue=[];
  const link={addEventListener(k,f){if(k==='message')receive=f;},removeEventListener(){},send(){},close(){}};
  const allowed=()=>!closed&&canView()===true&&(live||canReplay()===true)&&!closed;
  const decoder=regionalLink({...config,link,canView:allowed,onClose:()=>{closed=true;queue.length=bytes=0;},
    onRegions(){throw Error('catchup gap');},onError(){},async onFrame(frame){
      if(!allowed())throw Error('catchup denied');
      await onFrame(frame,live);shown++;
    }});
  function close(){decoder.close();}
  function append(data){
    try{
      if(!allowed()||!(data instanceof ArrayBuffer)||data.byteLength<56||
         bytes+data.byteLength>maxBytes||queue.length>=maxFrames)throw Error('catchup capacity');
      const v=new DataView(data);
      if(!(v.getUint32(40)&0x40000000)||v.getBigUint64(0)!==sequence+1n)throw Error('catchup position');
      sequence++;queue.push(data.slice(0));bytes+=data.byteLength;return true;
    }catch{close();return false;}
  }
  async function drain(){
    if(playing||closed)return false;
    playing=true;
    try{
      while(queue.length){
        if(!allowed())throw Error('catchup grant');
        const data=queue.shift();await receive({data});
        if(!allowed())throw Error('catchup stopped');
        bytes-=data.byteLength;
      }
      if(!shown||!allowed())throw Error('missing prefix');
      live=true;return true;
    }catch{close();return false;}finally{playing=false;}
  }
  return {append,drain,close,stats:()=>({closed,live,shown,bytes})};
}
