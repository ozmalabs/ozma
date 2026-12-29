// SPDX-License-Identifier: AGPL-3.0-only
// Run the installed receiver in a separate process against an authorized span.
import {readFile} from 'node:fs/promises';
import {pathToFileURL} from 'node:url';
import {once} from 'node:events';
import {webcrypto} from 'node:crypto';
globalThis.crypto??=webcrypto;
const [pkg,dir,countArg]=process.argv.slice(2),count=Number(countArg);
if(!Number.isInteger(count)||count<16||count>60)throw Error('span');
const {initialize,regionalRecording,Reconstruction,TemporalReceiver}=await import(pathToFileURL(pkg+'/index.js'));
await initialize({module_or_path:await readFile(pkg+'/core/ozma_video_wasm_bg.wasm')});
const archive=regionalRecording({scope:'studio',canView:()=>true,width:1920,height:1080,tile:128,
  epoch:1n,revision:1n,Reconstruction,TemporalReceiver,maxFrames:count,maxBytes:16*1024*1024});
let base;
for(let i=1;i<=count;i++){
  const bytes=await readFile(`${dir}/${i}.ovr`),data=bytes.buffer.slice(bytes.byteOffset,bytes.byteOffset+bytes.length);
  const view=new DataView(data),seq=view.getBigUint64(0);
  base??=seq-1n;
  if(seq!==base+BigInt(i))throw Error('sequence');
  view.setBigUint64(0,BigInt(i));
  if(!archive.record({data}))throw Error('record');
}
const n=await archive.replay({async onFrame({pixels}){
  if(!process.stdout.write(pixels))await once(process.stdout,'drain');
}});
archive.withdraw();
if(n!==count)throw Error('incomplete');
