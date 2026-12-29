async manifests => {
  const {initialize,tiledReceiver,Reconstruction,referenceStore,TemporalReceiver}=await import('/pkg/index.js');
  await initialize();
  const link=new WebSocket(`ws://${location.host}/stream`);
  link.binaryType='arraybuffer';
  await new Promise((ok,err)=>{link.onopen=ok;link.onerror=err;});
  let allowed=true, refreshes=0, delivered=0, good, recovered, faultCount=0;
  const options={width:1920,height:1080,tile:128,Reconstruction,TemporalReceiver,revision:1n,canView:()=>allowed};
  const normal=tiledReceiver({...options,onFrame:f=>{good=f.pixels;delivered++},onRefresh:()=>{throw Error('unexpected refresh')}});
  const impaired=tiledReceiver({...options,onFrame:f=>{recovered=f.pixels;faultCount++},onRefresh:()=>refreshes++});
  const times=[];
  let partial=0,repaired=0,independent=0;
  const selective=manifests[0].repair && tiledReceiver({...options,onRefresh:()=>{throw Error('global refresh')},
    onFrame:({pixels})=>{repaired++;if(!pixels.every((p,i)=>good[i]===p))throw Error('repaired pixels');},
    onRegions:({missing,updates})=>{
      if(missing.length!==1||missing[0]!==1||!updates.length)throw Error('wrong dependency');
      partial++;
      for(const {id,x,y,width,pixels} of updates) {
        if(id===1 || !pixels.every((p,i)=>good[((y+Math.floor(i/(4*width)))*1920+x)*4+i%(width*4)]===p))throw Error('partial pixels');
        independent++;
      }
    }});
  let placed, placedFrames=0;
  const distributed=tiledReceiver({...options,onFrame:f=>{placed=f.pixels;placedFrames++},onRefresh:()=>{throw Error('unexpected distributed refresh')}});
  const store=referenceStore({publications:['live','replay'].map(id=>({id,scope:'fixture',epoch:1n,
    revision:1n,expiresAt:Date.now()+60000,canProduce:()=>allowed,canView:()=>allowed}))});
  async function check(pixels,expected) {
    const hash=Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',pixels)),b=>b.toString(16).padStart(2,'0')).join('');
    if(hash!==expected) throw Error('1080p digest mismatch');
  }
  for(const m of manifests) {
    const got=new Promise((ok,err)=>{link.onmessage=e=>ok(e.data);link.onerror=err;});
    link.send('next');
    const bytes=new DataView(await got),records=[];
    for(let i=0;i<bytes.byteLength;) {
      const size=bytes.getUint32(i);i+=4;
      if(size<45 || i+size>bytes.byteLength)throw Error('record boundary');
      records.push(new Uint8Array(bytes.buffer,i,size));i+=size;
    }
    const frame={epoch:1n,sequence:BigInt(m.frame),count:m.count,refresh:m.refresh};
    const start=performance.now();
    if(!normal.receive(frame,records))throw Error(`rejected frame ${m.frame}`);
    times.push(performance.now()-start);
    await check(good,m.sha256);
    if(selective) {
      const dropped=m.frame===5;
      const kept=dropped?records.filter(r=>new DataView(r.buffer,r.byteOffset).getUint32(0)!==1):records;
      if(!selective.receive({...frame,lost:dropped?[1]:[]},kept))throw Error('selective recovery');
      if((m.frame===5||m.frame===6) && partial!==m.frame-4)throw Error('exposed incomplete frame');
    }
    if(!distributed.receive(frame,await rebase(m.frame,records)))throw Error('rebased tile rejected');
    await check(placed,m.sha256);
    if(m.frame===1) {
      const meta={epoch:1n,sequence:1n,revision:1n,width:1920,height:1080};
      const target={...meta,id:'replay',digest:m.sha256};
      if(store.lookup(target))throw Error('unexpected initial hit');
      const ad=await store.advertise({...meta,id:'live',pixels:good});
      if(!ad || ad.digest!==m.sha256)throw Error('bad reference');
      await check(store.resolve(target,store.lookup(target)),m.sha256);
      store.revoke('live');
      if(store.resolve({...target,sequence:2n},ad))throw Error('revoked reference');
      store.close();
    }
    const corrupted=records.slice();
    if(m.frame===5) corrupted[corrupted.length-1]=records[0];
    const accepted=impaired.receive(frame,corrupted);
    if(accepted!==(m.frame<5 || m.frame>=13)) throw Error(`dependency fence ${m.frame}`);
    if(accepted) await check(recovered,m.sha256);
    if(normal.receive(frame,records))throw Error('duplicate accepted');
  }
  allowed=false;
  if(normal.receive({epoch:1n,sequence:BigInt(manifests.length+1),count:0,refresh:false},[]) || delivered!==manifests.length || faultCount!==delivered-8 || refreshes!==1)
    throw Error('authority or refresh count');
  normal.close();impaired.close();distributed.close();link.close();
  if(selective){selective.close();if(partial!==2||repaired!==delivered-2)throw Error('missing repair');}
  return {delivered,faultCount,refreshes,placedFrames,partial,repaired,independent,locations:stopTiles(),apply_ms:times};
}
