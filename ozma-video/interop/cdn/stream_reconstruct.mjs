// SPDX-License-Identifier: AGPL-3.0-only
// Single-credit bridge: deliver only verified dirty tiles, in raster order.
import {readFile} from 'node:fs/promises';
import {pathToFileURL} from 'node:url';
import {once} from 'node:events';
import {webcrypto} from 'node:crypto';
globalThis.crypto??=webcrypto;
const pkg=process.argv[2];
const {initialize,regionalLink,Reconstruction,TemporalReceiver}=await import(pathToFileURL(pkg+'/index.js'));
await initialize({module_or_path:await readFile(pkg+'/core/ozma_video_wasm_bg.wasm')});
let receive,failed,delivered=0;
const link={addEventListener(k,fn){if(k==='message')receive=fn;},removeEventListener(){},send(){},close(){}};
const decoder=regionalLink({link,width:1920,height:1080,tile:128,epoch:1n,revision:1n,Reconstruction,TemporalReceiver,
  canView:()=>true,onError:e=>{failed=e;},onRegions(){throw Error('incomplete source');},
  updatesOnly:true,async onFrame({updates}){
    const header=Buffer.alloc(4+4*updates.length);
    header.writeUInt32BE(updates.length);
    updates.forEach(({id},i)=>header.writeUInt32BE(id,4+4*i));
    if(!process.stdout.write(header))await once(process.stdout,'drain');
    for(const {pixels} of updates)if(!process.stdout.write(pixels))await once(process.stdout,'drain');
    delivered++;
  }});
let buffer=Buffer.alloc(4),offset=0,header=true;
try{
  for await(const chunk of process.stdin){
    let i=0;
    while(i<chunk.length){
      const n=Math.min(buffer.length-offset,chunk.length-i);
      chunk.copy(buffer,offset,i,i+n);offset+=n;i+=n;
      if(offset!==buffer.length)continue;
      offset=0;
      if(header){
        const length=buffer.readUInt32BE(0);
        if(length<56||length>9*1024*1024)throw Error('source size');
        buffer=Buffer.alloc(length);header=false;
      }else{
        if(!(buffer.readUInt32BE(40)&0x40000000))throw Error('missing source clock');
        const before=delivered;
        await receive({data:buffer.buffer});
        if(failed||delivered!==before+1)throw failed??Error('missing output');
        buffer=Buffer.alloc(4);header=true;
      }
    }
  }
  if(!header||offset||!delivered)throw Error('truncated input');
}finally{decoder.close();}
