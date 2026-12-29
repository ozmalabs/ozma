async ([name,batch,port,token,operationKey,impaired]) => {
  const {channel, endpoint, compositor, observeResources, initialize, Reconstruction, executionGraph,
    encodeOperation,operationReceiver,createProcessor,createResidentProcessor,pacedChannel} = await import('/pkg/index.js');
  await initialize();
  const processor=await createProcessor({width:2,height:1});
  const seed=Uint8Array.of(9,8,7,6,0,0,0,0), patch=Uint8Array.of(255,0,12,255);
  const replaced=await processor.replace(seed,{x:1,y:0,width:1,height:1,data:patch});
  if(replaced.join()!=='9,8,7,6,255,0,12,255')throw Error('processor mismatch');
  processor.close();
  const resident=await createResidentProcessor({width:2,height:1});
  const residentBackend=resident.backend;
  try {
    await resident.seed(seed);
    for(const x of [0,1]) await resident.replace({x,y:0,width:1,height:1,data:patch});
    if((await resident.read()).join()!=='255,0,12,255,255,0,12,255') throw Error('resident mismatch');
  } finally {resident.close();}
  const wire=new WebSocket(`ws://${location.host}/operations/${name}?key=${operationKey}`);
  wire.binaryType='arraybuffer';
  await new Promise((resolve,reject)=>{wire.onopen=resolve;wire.onerror=reject;});
  let completed,epoch=0n,refreshes=0;
  let checkpoint=seed.slice();
  const op=(kind,epoch,base,next,data)=>encodeOperation({kind,epoch,base,next,data,
    x:kind==='seed'?0:1,y:0,width:kind==='seed'?2:1,height:1});
  const receiver=operationReceiver({Reconstruction,width:2,height:1,canView:()=>true,
    onRefresh:()=>refreshes++,onPicture:picture=>{
      if(name==='gallery') {
        if(picture.epoch===epoch && picture.sequence===4n) {
          checkpoint=picture.pixels.slice();
          completed([...checkpoint]);
        }
      } else if(picture.sequence===4n) {
        wire.send(op('seed',picture.epoch,0n,4n,picture.pixels));
      }
    }});
  wire.onmessage=e=>receiver.receive(new Uint8Array(e.data));
  function runAt(site) {
    epoch++;
    const target=['browser','relay','origin'].indexOf(site);
    const result=new Promise(resolve=>{completed=resolve;});
    const send=bytes=>{
      if(!target) return receiver.receive(bytes);
      const message=new Uint8Array(1+bytes.length);message[0]=target;message.set(bytes,1);wire.send(message);
    };
    const input=checkpoint.slice(); input[0]++;
    send(op('seed',epoch,0n,2n,input));
    send(op('replace',epoch,2n,3n,patch));
    send(op('residual',epoch,3n,4n,Uint8Array.of(79,86,68,49,119,193,191,145,100,219,82,105,0,2,1,255,97,56,16,195,192,182,98,8)));
    return result;
  }
  window.correct=()=>{
    const ref=new Reconstruction(2,1);
    try {
      ref.seed(2n,Uint8Array.of(9,8,7,6,0,0,0,0));
      ref.replace(2n,3n,1,0,1,1,Uint8Array.of(255,0,12,255));
      const packet=Uint8Array.of(79,86,68,49,119,193,191,145,100,219,82,105,0,2,1,255,97,56,16,195,192,182,98,8);
      ref.residual(3n,4n,1,0,1,1,packet);
      let rejected=false;
      try { ref.residual(4n,5n,1,0,1,1,packet); } catch { rejected=true; }
      if(!rejected || ref.pixels().join()!=='9,8,7,6,1,0,11,255') throw Error('reference mismatch');
      return [...ref.pixels()];
    } finally { ref.free(); }
  };
  window.benchmark=async()=>{
    const processMs=[];
    for(let i=0;i<32;i++) {
      const start=performance.now(); correct(); processMs.push(performance.now()-start);
    }
    return observeResources({codec:'vp8',width:2,height:1,samples:{processMs},ttlMs:30000});
  };
  window.plan=reports=>{
    let now=Date.now();
    const sites=['browser','relay','origin'];
    const graph=executionGraph({clock:()=>now,limits:{bps:10000,bytes:1024,exact:true,latencyMs:100},
      routes:sites.map((site,i)=>({candidate:{id:site,site,resources:reports[i],operations:['process'],
        networkMs:i*20,bps:5000,bytes:128,exact:true},authorized:()=>true,
        dispatch:()=>{window.result=runAt(site);return true;}}))});
    window.step=async i=>{
      if(i===1) {
        now++;
        const busy={...reports[0],observedMs:now,processMs:150};
        if(!graph.observe('browser',busy) || graph.observe('browser',reports[0])) throw Error('revision');
      }
      if(i===2) graph.revoke('relay');
      if(i===3) now=Math.max(...reports.map(r=>r.expiresMs));
      const id=graph.submit(null);
      if(id!==(sites[i]??null)) throw Error('wrong placement');
      if(!id) return null;
      const pixels=await window.result;
      if(receiver.receive(op('seed',epoch-1n,0n,5n,seed))) throw Error('late previous epoch');
      return {id,pixels};
    };
  };
  const errors=[], links=[], receivers=new Map(), visible=new Set();
  const sleep=ms=>new Promise(r=>setTimeout(r,ms));
  const output=document.createElement('canvas');
  output.width=320; output.height=96;
  const sources=name==='gallery'?['red','blue']:name==='red'?['blue']:[];
  const view=sources.length ? compositor({canvas:output,layout:sources.map((id,i)=>({
    id,x:i*160,y:0,width:160,height:96,canView:()=>visible.has(id)
  }))}) : null;
  let budget, stoppedAt;
  async function open(id,opts) {
    const host=port?`127.0.0.1:${port}`:location.host;
    const ws=new WebSocket(`ws://${host}/room/${name}/${id}`+(token?`?token=${encodeURIComponent(token)}`:''));
    ws.addEventListener('message',()=>{if(name==='gallery' && !visible.has(id))errors.push('unexpected post-revoke media');});
    links.push(ws);
    await new Promise((resolve,reject)=>{ws.onopen=resolve;ws.onerror=reject;});
    let transport=channel(ws);
    if(id===name) {
      budget=pacedChannel(transport,{bps:2000000,burstBytes:64000});
      transport=budget;
    }
    return endpoint({transport,...opts,onError:e=>errors.push(String(e))});
  }
  for(const id of sources) {
    visible.add(id);
    let sequence=0n;
    receivers.set(id,await open(id,{canReceive:()=>visible.has(id),
      onFrame:frame=>view.push(id,++sequence,frame)}));
  }
  const publisher=name==='gallery'?null:await open(name,{});
  const src=document.createElement('canvas');src.width=160;src.height=96;
  const ctx=src.getContext('2d');
  window.publishBatch=async start=>{
    for(let n=start;n<start+batch;n++) {
      if(impaired && name==='blue' && n===batch+2) {
        stoppedAt=publisher.stats().sent;
        budget.setRate(0);
      }
      if(impaired && name==='blue' && n===batch+5) {
        if(stoppedAt!==batch+2 || publisher.stats().sent!==stoppedAt || budget.stats().rejected!==3)
          throw Error('pause did not discard three whole pictures');
        budget.setRate(2000000);
        await sleep(50);
      }
      ctx.fillStyle=name;ctx.fillRect(0,0,160,96);
      ctx.fillStyle='white';ctx.fillRect(5+(n%30)*5,20,5,32);
      const frame=new VideoFrame(src,{timestamp:n*50000});
      try { if (!publisher.publish(frame)) throw Error('rejected input'); } finally {frame.close();}
      await sleep(50);
    }
  };
  window.withdraw=()=>{visible.delete('blue');view.revoke('blue');receivers.get('blue').revoke();};
  window.verify=async n=>{
    const expectedFor=id=>!visible.has(id)?batch:n-(impaired && n>batch && id==='blue'?3:0);
    for(let i=0;i<500 && [...visible].some(id=>receivers.get(id).stats().rendered<expectedFor(id));i++) await sleep(10);
    sources.forEach((id,i)=>{
      const pixel=output.getContext('2d').getImageData(160*i+2,2,1,1).data;
      const expected=expectedFor(id);
      if(receivers.get(id).stats().rendered!==expected || (visible.has(id)?pixel[id==='red'?0:2]<180:pixel[2]>10))
        throw Error(`${name}/${id} ${pixel} ${JSON.stringify(receivers.get(id).stats())}`);
    });
  };
  window.finish=async()=>{
    if(errors.length)throw Error(errors.join(';'));
    const samples=publisher?.takeSamples(90000)??{};
    const rendered=Object.fromEntries([...receivers].map(([id,r])=>[id,r.stats().rendered]));
    for(const receiver of receivers.values()) {
      const part=receiver.takeSamples(90000);
      for(const k of ['decodeMs','processMs']) (samples[k]??=[]).push(...part[k]);
      receiver.close();
    }
    const sent=publisher?.stats().sent;
    publisher?.close();view?.close();links.forEach(l=>l.close());
    const report=await observeResources({codec:'vp8',width:160,height:96,samples});
    if((publisher && (sent!==2*batch-(impaired && name==='blue'?3:0) || report.encodeMs===null)) || (view && (report.decodeMs===null || report.processMs===null)))
      throw Error('missing workload observations');
    receiver.close();wire.close();
    return {name,sent,rendered,report,residentBackend,refreshes,budget:budget?.stats()};
  };
}
