async ([role,key])=>{
  const {initialize,Reconstruction,operationReceiver,encodeOperation,executionGraph}=await import('/pkg/index.js');
  await initialize();
  const ws=new WebSocket(`ws://${location.host}/transform/${role}?key=${key}`);
  ws.binaryType='arraybuffer';
  await new Promise((resolve,reject)=>{ws.onopen=resolve;ws.onerror=reject;});
  if(role!=='viewer') {
    // Transform a sparse dependency into a standalone picture for a receiver
    // without the residual operation. Retain the tile's sequence and epoch.
    const worker=operationReceiver({Reconstruction,width:128,height:128,canView:()=>true,
      onPicture:({epoch,sequence,pixels})=>ws.send(encodeOperation({kind:'seed',epoch,next:sequence,
        width:128,height:128,data:pixels}))});
    ws.onmessage=e=>{if(!worker.receive(new Uint8Array(e.data)))ws.close();};
    ws.onclose=()=>worker.close();
    return;
  }
  const counts={origin:0,relay:0,browser:0};
  let pending, site;
  ws.onmessage=e=>pending(new Uint8Array(e.data));
  const graph=executionGraph({limits:{latencyMs:100,bytes:262144,bps:20000000,exact:true},
    routes:['browser','origin','relay'].map((id,i)=>({candidate:{id,site:id,operations:['process'],
      networkMs:i*5,bps:16000000,bytes:131072,exact:true,
      resources:{observedMs:Date.now(),expiresMs:Date.now()+60000,processMs:5}},
      authorized:()=>site===id,dispatch:packet=>{
        counts[id]++;
        if(!i)pending(packet);
        else {const msg=new Uint8Array(packet.length+1);msg[0]=i;msg.set(packet,1);ws.send(msg);}
        return true;
      }}))});
  window.rebase=async (number,records)=>{
    const tile=records.find(p=>new DataView(p.buffer,p.byteOffset).getUint32(0)===0);
    if(!tile) throw Error('missing moving tile');
    site=number<=12?'origin':number<=18?'relay':'browser';
    const reply=new Promise(resolve=>{pending=resolve;});
    if(!graph.submit(tile.subarray(4)))throw Error('dispatch rejected');
    const output=await reply;
    const changed=new Uint8Array(4+output.length);changed.set(output,4);
    return records.map(p=>p===tile?changed:p);
  };
  window.stopTiles=()=>{ws.close();graph.close();return counts;};
}
