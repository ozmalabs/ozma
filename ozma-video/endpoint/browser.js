async () => {
  const {endpoint, channel} = await import('/pkg/index.js');
  const {initOzmaSession, OzmaClient} = await import('/pkg/session.js');
  await initOzmaSession();
  if (typeof OzmaClient.prototype.start_capture !== 'function') throw Error('session bridge');
  const once = (obj, type) => new Promise(resolve => obj.addEventListener(type, resolve, {once:true}));
  const ready = async link => {
    if (![1,'open'].includes(link.readyState)) await once(link, 'open');
    return link;
  };
  const wait = async condition => {
    for(let i=0;i<500;i++) {
      if(condition()) return;
      await new Promise(resolve=>setTimeout(resolve,10));
    }
    throw Error(`timeout: ${condition}`);
  };
  const canvas = color => {
    const c = document.createElement('canvas'); c.width=160; c.height=96;
    const ctx=c.getContext('2d');ctx.fillStyle=color;ctx.fillRect(0,0,160,96);return c;
  };
  const exercise = async (links,codec='vp8') => {
    const errors=[], receivers=[canvas('black'),canvas('black')], sources=[canvas('red'),canvas('blue')];
    const peers=await Promise.all(links.map((link,i)=>endpoint({transport:channel(link),
      canvas:receivers[i],onError:e=>errors.push(String(e)),codec})));
    for(let seq=0;seq<6;seq++) {
      for(let i=0;i<2;i++) {
        const frame=new VideoFrame(sources[i],{timestamp:seq*33333});
        if(!peers[i].publish(frame))throw Error('unexpected drop');
        frame.close();
      }
      await wait(()=>errors.length||peers.every(p=>p.stats().rendered>seq));
      if(errors.length) throw Error(errors.join('; '));
    }
    const stats=peers.map(p=>p.stats());
    peers.forEach((p,i)=>{
      const pixel=()=>receivers[i].getContext('2d').getImageData(2,2,1,1).data;
      if(pixel()[i?0:2]<190 || pixel()[i?2:0]>50)throw Error(`wrong remote marker ${pixel()}`);
      p.revoke(); p.close();
      if(pixel()[3]!==0||p.publishEncoded(new Uint8Array([1]),true))throw Error('revoke');
      links[i].close();
    });
    return stats;
  };
  const direct=await exercise(await Promise.all([0,1].map(i=>ready(new WebSocket(`ws://${location.host}/ws/${i}`)))));
  const avc=await exercise(await Promise.all([0,1].map(i=>ready(new WebSocket(`ws://${location.host}/ws/${i}`)))), 'avc1.42E01E');
  const source=canvas('green');
  const video=document.createElement('video');
  video.muted=true; video.srcObject=source.captureStream(15); document.body.append(video);
  const receiverCanvas=canvas('black');
  const captured=await endpoint({transport:{send:()=>true,listen:()=>()=>{}},canvas:receiverCanvas});
  const camera=await endpoint({transport:{listen:()=>()=>{},send(parts){parts.forEach(captured.receive);return true;}}});
  const playing=video.play();
  const timer=setInterval(()=>{const ctx=source.getContext('2d');ctx.fillStyle='lime';ctx.fillRect(0,0,160,96);},40);
  await playing;
  const stop=camera.publishVideo(video);
  await wait(()=>captured.stats().rendered>=3);
  if(receiverCanvas.getContext('2d').getImageData(2,2,1,1).data[1]<180)throw Error('source marker');
  stop();clearInterval(timer);video.srcObject.getTracks().forEach(t=>t.stop());
  camera.close();captured.close();
  const a=new RTCPeerConnection({iceServers:[]}), b=new RTCPeerConnection({iceServers:[]});
  const tx=a.createDataChannel('ozma-video'); const got=once(b,'datachannel');
  async function signal(from,to,sdp){
    await from.setLocalDescription(sdp);
    await wait(()=>from.iceGatheringState==='complete');
    await to.setRemoteDescription(from.localDescription);
  }
  await signal(a,b,await a.createOffer());await signal(b,a,await b.createAnswer());
  const rtc=await exercise(await Promise.all([ready(tx),ready((await got).channel)]));
  a.close();b.close();
  // Exercise compressed relay and reverse-order reassembly without a decoder.
  const sink=()=>({listen(){return ()=>{};},send(){return true;}});
  let received, refresh=0;
  const end=await endpoint({transport:sink(),onEncoded:p=>{received=p;},onRefresh:()=>refresh++});
  const bridge=await endpoint({transport:{...sink(),send(parts){for(const p of parts.reverse())end.receive(p);return true;}}});
  const middle=await endpoint({transport:sink(),onEncoded:p=>bridge.publishEncoded(p.data,p.key)});
  const send=await endpoint({transport:{...sink(),send(parts){for(const p of parts)middle.receive(p);return true;}}});
  const bytes=Uint8Array.from({length:8091},(_,i)=>i%251);
  send.publishEncoded(bytes,true);
  if(!received?.key||received.data.length!==bytes.length||!received.data.every((v,i)=>v===bytes[i]))throw Error('relay');
  end.invalidate();end.invalidate();send.publishEncoded(bytes,false);
  if(refresh!==1 || end.stats().received!==1)throw Error('recovery fence');
  send.publishEncoded(bytes,true);
  if(end.stats().received!==2)throw Error('recovery');
  for(const p of [send,middle,bridge,end])p.close();
  return {direct,avc,rtc,videoSourceFrames:captured.stats().rendered,relayBytes:bytes.length,refresh};
}
