"""Live browser composition with selective repair and source withdrawal."""
import asyncio
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import secrets
import http.client
import hashlib
import time
from contextlib import ExitStack

from aiohttp import web
from playwright.async_api import async_playwright
from pressure import Pressure


async def run(binary):
    full=os.getenv('OV_STUDIO_FULL')=='1'
    record=os.getenv('OV_RECORD_MIRROR')=='1'
    edge=os.getenv('OV_REBROADCAST')=='1'
    same=os.getenv('OV_SAME_PUBLICATION')=='1'
    streaming=same and bool(os.getenv('OV_PYAV'))
    if same and not edge:raise ValueError('same-publication test requires rebroadcast')
    cdn=os.getenv('OV_CDN_PLAYBACK')=='1'
    if cdn and not edge:raise ValueError('CDN playback requires rebroadcast')
    if edge and (not record or os.getenv('OV_DURABLE')!='1'):raise ValueError('edge requires durable recording')
    if record and not full:raise ValueError('recording requires full studio')
    frames=int(os.getenv('OV_STUDIO_FRAMES','240'))
    assert 120<=frames<=1200 and frames%4==0
    here=Path(__file__).resolve().parent
    archive,=(here/'dist').glob('*.tgz')
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        subprocess.run(['npm','install','--offline','--ignore-scripts','--no-audit','--no-fund',str(archive)],cwd=tmp,check=True)
        async def home(_):
            return web.Response(text='<!doctype html><canvas width="1024" height="512"></canvas>',content_type='text/html')
        app=web.Application(client_max_size=9*1024*1024)
        if edge:
            sys.path.insert(0,str(here.parent/'interop/cdn'))
            import origin
            from test_rebroadcast import relayed
            path=Path(tmp)/'regional.db'
            db=origin.connect(path);stack.callback(db.close);origin.initialize(db)
            port=stack.enter_context(relayed(path))
            if cdn:
                from test_derivatives import decode
                subprocess.check_output([sys.executable,'-B',origin.__file__,'record',path,'2','2','1000000'],timeout=15)
                viewer=origin.issue(db,1,180,codecs=origin.CODECS)
                def play():
                    start=time.monotonic()
                    results={}
                    for mode in ('computed','retained'):
                        for codec in origin.CODECS:
                            conn=http.client.HTTPConnection('127.0.0.1',port,timeout=15)
                            try:
                                conn.request('GET',f'/1/{codec}.mp4',headers={'Authorization':'Bearer '+viewer})
                                response=conn.getresponse();body=response.read()
                                assert response.status==200 and response.getheader('X-Representation')==mode
                            finally:conn.close()
                            pixels=decode(body)
                            assert len(pixels)==1080000
                            item={'bytes':len(body),'decodedSha256':hashlib.sha256(pixels).hexdigest()}
                            if mode=='computed':results[codec]=item
                            else:assert item==results[codec]
                    return {'codecs':results,'pictures':300,'elapsedMs':round((time.monotonic()-start)*1000)}
            prefix='/archive/'+secrets.token_urlsafe(24)
            span=int(os.getenv('OV_STREAM_FRAMES','120')) if streaming else 16 if same else min(16,frames-(frames-1)//300*300)
            if streaming and not 16<=span<=120:raise ValueError('stream span')
            staged={};access={}
            async def upload(request):
                n=int(request.match_info['n'])
                if n!=access.get('received',len(staged))+1 or n>span:raise web.HTTPConflict()
                body=await request.read()
                if len(body)<56 or int.from_bytes(body[:8],'big')!=(0 if same else (frames-1)//300*300)+n:
                    raise web.HTTPBadRequest()
                if streaming and n>1:
                    clip=access['clip'];name=f'/{clip}/{n}.ovr'
                    with db:
                        if not db.execute('UPDATE clips SET size=size+? WHERE id=? AND size+?<=?',
                                          (len(body),clip,len(body),24*1024*1024)).rowcount:
                            raise web.HTTPConflict()
                        db.execute('INSERT INTO objects VALUES(?,?,?)',(clip,name,body))
                        db.execute('INSERT INTO source_hash VALUES(?,?)',(name,hashlib.sha256(body).digest()))
                    access['received']=n
                    return web.Response(status=204)
                staged[f'{n}.ovr']=body
                if n==span or streaming:
                    clip=origin.archive(db,staged,2,24*1024*1024);staged.clear()
                    access.update(clip=clip,token=origin.issue(db,clip,180,regional=True))
                    if streaming:access['received']=n
                return web.Response(status=204)
            def fetch(n):
                conn=http.client.HTTPConnection('127.0.0.1',port,timeout=5)
                try:
                    conn.request('GET',f"/{access['clip']}/{n}.ovr",headers={'Authorization':'Bearer '+access['token']})
                    res=conn.getresponse();return res.status,res.read()
                finally:conn.close()
            async def playback(request):
                if not access:raise web.HTTPForbidden()
                status,body=await asyncio.to_thread(fetch,int(request.match_info['n']))
                return web.Response(status=status,body=body,headers={'Cache-Control':'no-store'})
            app.router.add_post(prefix+'/{n}',upload);app.router.add_get(prefix+'/{n}',playback)
        app.router.add_get('/',home)
        app.router.add_static('/pkg',Path(tmp)/'node_modules/@ozmalabs/ozmavideo')
        runner=web.AppRunner(app)
        await runner.setup()
        await web.TCPSite(runner,'127.0.0.1',0).start()
        worker=await asyncio.create_subprocess_exec(binary,stdin=asyncio.subprocess.PIPE,stdout=asyncio.subprocess.PIPE)
        monitor=Pressure()
        monitor.start()
        media_task=None
        transform_task=None
        try:
            config=json.loads(await worker.stdout.readline())
            async with async_playwright() as pw:
                chrome=os.getenv('OZMA_CHROMIUM')
                media=os.getenv('OV_MEDIA_NODE')
                if media and (not full or chrome):raise ValueError('mixed media requires Firefox full studio')
                prefs={'media.navigator.streams.fake':True,'media.navigator.permission.disabled':True,'media.autoplay.default':0}
                gpu=os.getenv('OV_RESIDENT')=='1'
                if gpu and not (chrome and full):raise ValueError('resident mirror requires full Chromium studio')
                flags=['--enable-unsafe-webgpu','--use-angle=swiftshader','--enable-features=Vulkan','--disable-vulkan-surface','--use-vulkan=swiftshader']
                browser=await pw.chromium.launch(executable_path=chrome,args=flags if gpu else []) if chrome else await pw.firefox.launch(firefox_user_prefs=prefs)
                isolated=media and os.getenv('OV_SEPARATE_BROWSER')=='1'
                context=await browser.new_context()
                page=await context.new_page()
                await page.goto(f'http://127.0.0.1:{runner.addresses[0][1]}/')
                if media:
                    from test_browser import native
                    if isolated:
                        capture=await pw.firefox.launch(firefox_user_prefs=prefs)
                        session=await capture.new_page()
                    else:session=await context.new_page()
                    await session.goto(page.url)
                    await page.evaluate("()=>{window.channel=new BroadcastChannel('studio-test');channel.onmessage=e=>window.pressure=e.data}")
                    if isolated:
                        async def signal(data):
                            await page.evaluate('v=>{window.pressure=v;channel.postMessage(v)}',data)
                        await session.expose_function('signalPressure',signal)
                        await session.evaluate('''()=>{let busy=false;window.pressureChannel={postMessage(v){
                          if(!busy){busy=true;signalPressure(v).finally(()=>busy=false);}
                        }}}''')
                    else:await session.evaluate("()=>{window.pressureChannel=new BroadcastChannel('studio-test')}")
                if full:
                    second=await context.new_page()
                    await second.goto(page.url)
                    if media: await second.evaluate("()=>{window.channel=new BroadcastChannel('studio-test');channel.onmessage=e=>window.pressure=e.data}")
                    await second.evaluate('''async ([port,token,frames,record,gpu,durable,upload])=>{
                      const {initialize,regionalLink,Reconstruction,TemporalReceiver,regionalRecording,residentCompositor,durableRecording,catchupReceiver,publicationCatalogue}=await import('/pkg/index.js');
                      await initialize();
                      let renderer;
                      if(gpu){
                        const canvas=document.querySelector('canvas');canvas.width=1920;canvas.height=1080;
                        renderer=await residentCompositor({canvas,sources:[{id:'mirror',width:1920,height:1080,
                          profile:{primaries:'rec709',transfer:'srgb',whiteNits:100},canView:()=>true}],root:'screen',nodes:[
                            {id:'stage',width:1920,height:1080,layout:[{id:'mirror',x:0,y:0}]},
                            {id:'screen',width:1920,height:1080,layout:[{id:'stage',x:0,y:0}]}]});
                      }
                      let permitted=true;
                      const options={id:'studio-mirror',scope:'mirror',canView:s=>s==='mirror'&&permitted,expiresAt:Date.now()+300000,
                        width:1920,height:1080,tile:128,epoch:1n,revision:1n,Reconstruction,TemporalReceiver,
                        maxBytes:128*1024*1024,maxFrames:frames};
                      let archive=record&&(durable?await durableRecording(options):regionalRecording(options));
                      window.launch=()=>{
                      const link=new WebSocket(`ws://127.0.0.1:${port}/regions/mirror?token=${encodeURIComponent(token)}`);
                      window.report={};const start=performance.now();
                      const ticks=[];
                      const roots=[];
                      if(upload){
                        const binding={publication:'desktop',scope:'studio',epoch:1n,observation:'mirror',representation:'rgba',
                          width:1920,height:1080,contract:'exact',canProduce:()=>permitted,canView:()=>permitted};
                        const cat=publicationCatalogue({bindings:[binding]});
                        let historical=true,catchup,first,liveCount=0;
                        const prefix=[];
                        window.verifySource=async derived=>{
                          if(!await catchup||liveCount!==16||!first||first.digest!==derived.firstDigest)throw Error('source identity');
                          if(!cat.select(first)||cat.select({...first,epoch:2n}))throw Error('catalogue mismatch');
                          if(!derived.ticks.every((t,i)=>BigInt(t)===ticks[i+1]&&derived.roots[i]===roots[i+1]))throw Error('wrong span');
                          cat.withdraw(binding);if(cat.select(first))throw Error('stale catalogue');
                          return {prefix:8,live:liveCount,sourceTick:Number(first.sourceTick),firstDigest:first.digest};
                        };
                        const follower=catchupReceiver({...options,maxFrames:24,maxBytes:16*1024*1024,canView:()=>permitted,canReplay:()=>historical,
                          async onFrame(frame,live){
                            if(frame.sequence===1n)first=await cat.offer({...binding,sourceTick:frame.tick,pixels:frame.pixels});
                            if(live)liveCount++;
                          }});
                        link.addEventListener('message',({data})=>{
                          const n=Number(new DataView(data).getBigUint64(0));
                          if(n<=8)prefix.push(data.slice(0));
                          if(n===8){
                            for(const p of prefix)if(!follower.append(p))throw Error('prefix');
                            prefix.length=0;catchup=follower.drain().then(ok=>{historical=false;return ok;});
                          }else if(n>8&&n<=24){
                            const copy=data.slice(0);
                            catchup=catchup.then(async ok=>ok&&follower.append(copy)&&await follower.drain());
                            if(n===24)catchup=catchup.then(ok=>{follower.close();return ok;});
                          }
                        });
                        let tail=Promise.resolve();
                        link.addEventListener('message',({data})=>{
                          const n=Number(new DataView(data).getBigUint64(0));
                          if(n>upload.count)return;
                          tail=tail.then(async()=>{
                            if(!permitted)throw Error('withdrawn export');
                            const r=await fetch(upload.prefix+'/'+n,{method:'POST',body:data});
                            if(!r.ok)throw Error('source upload');
                            if(n===upload.start)report.uploaded=true;
                            if(n===upload.count)report.complete=true;
                          }).catch(e=>{report.error=String(e);});
                        });
                      }
                      if(record){
                        link.addEventListener('message',archive.record);
                        window.verifyReplay=async(edge)=>{
                          if(durable){await archive.flush();await archive.close();archive=await durableRecording({...options,reopen:true});}
                          const {anchors,bytes,last}=archive.stats();
                          if(last!==BigInt(frames)||anchors.length!==Math.ceil(frames/300))throw Error('archive coverage');
                          const begin=performance.now();let next=1n;
                          const delivered=await archive.replay({updatesOnly:true,onFrame:({sequence,tick})=>{
                            if(sequence!==next++||tick!==ticks[Number(sequence)])throw Error('replay position');
                          }});
                          const from=anchors.at(-1)+1n<=last?anchors.at(-1)+1n:last;
                          const seek=await archive.replay({from,to:from,onFrame:({sequence,tick,pixels})=>{
                            if(sequence!==from||pixels[0]!==((Number(tick)*3)&255))throw Error('seek pixels');
                          }});
                          let rebroadcast=0;
                          if(edge){
                            const start=upload?1n:anchors.at(-1),copy=regionalRecording(options);
                            if(!upload)await archive.exportSpan({from:start,to:start+BigInt(edge.span-1),canExport:()=>permitted,
                              async write(n,data){const res=await fetch(edge.prefix+'/'+(n-start+1n),{method:'POST',body:data});if(!res.ok)throw Error('archive upload');}});
                            for(let i=1;i<=edge.span;i++){
                              const r=await fetch(edge.prefix+'/'+i);if(!r.ok)throw Error('edge fetch');
                              const data=await r.arrayBuffer(),v=new DataView(data);
                              if(v.getBigUint64(0)!==start+BigInt(i-1))throw Error('edge position');
                              v.setBigUint64(0,BigInt(i));if(!copy.record({data}))throw Error('edge corrupt');
                            }
                            rebroadcast=await copy.replay({updatesOnly:true,onFrame:({sequence,tick})=>{
                              if(tick!==ticks[Number(start+sequence-1n)])throw Error('edge tick');
                            }});copy.withdraw();
                            if(rebroadcast!==edge.span)throw Error('edge count');
                          }
                          permitted=false;await archive.withdraw();const cleared=archive.stats();
                          if(!cleared.closed||cleared.bytes||seek!==1||delivered!==frames)throw Error('recording integrity');
                          return {durable,delivered,bytes,rebroadcast,anchors:anchors.map(Number),seek:Number(from),elapsedMs:performance.now()-begin};
                        };
                      }
                      window.client=regionalLink({link,width:1920,height:1080,tile:128,epoch:1n,revision:1n,Reconstruction,TemporalReceiver,updatesOnly:true,
                        pressure:()=>window.pressure && Date.now()-window.pressure.at<300?window.pressure.level:0,
                        canView:()=>true,onError:e=>report.error=String(e),onRegions:()=>{throw Error('peer contamination')},
                        onClose:()=>renderer?.close(),
                        async onFrame({sequence,tick,updates,digest}){
                          if(upload&&sequence<=BigInt(upload.count))roots[Number(sequence)]=digest;
                          if(renderer&&!renderer.push('mirror',sequence,updates))throw Error('GPU submission');
                          if(record)ticks[Number(sequence)]=tick;
                          if(sequence===1n)report.firstMs=performance.now()-start;
                          if(sequence===BigInt(frames)){if(renderer)report.gpu=renderer.stats();report.elapsedMs=performance.now()-start;client.close();}
                        }});};
                    }''',[config['port'],config['tokens']['mirror'],frames,record,gpu,os.getenv('OV_DURABLE')=='1',dict(prefix=prefix,count=span,start=1 if streaming else span) if same else None])
                await page.evaluate('''async()=>{const {initialize}=await import('/pkg/index.js');await initialize();}''')
                if media: media_task=asyncio.create_task(native(session,media,True))
                if full: await second.evaluate('launch()')
                await page.evaluate('''async ([port,token,full,frames])=>{
                  const {initialize,regionalLink,Reconstruction,TemporalReceiver,nestedCompositor,batchDispatcher,representationJob}=await import('/pkg/index.js');
                  await initialize();
                  const canvas=document.querySelector('canvas'),ctx=canvas.getContext('2d');
                  const live={desktop:true,camera:true};
                  if(full){canvas.width=1920;canvas.height=1080;}
                  const layout=[{id:'desktop',x:0,y:0,width:canvas.width,height:canvas.height,canView:()=>live.desktop},
                    {id:'camera',x:768,y:256,width:256,height:256,canView:()=>live.camera}];
                  const mix=nestedCompositor({canvas,root:'studio',sources:layout,nodes:[
                    ...layout.map(({id,width,height})=>({id:id+'-stage',width,height,layout:[{id,x:0,y:0}]})),
                    {id:'studio',width:canvas.width,height:canvas.height,layout:layout.map(({id,x,y})=>({id:id+'-stage',x,y}))}
                  ]});
                  const start=performance.now();
                  window.log={errors:[],partial:[],independent:0,commits:0};
                  const capacity={computeUs:50000,bytes:64*1024*1024,bps:0,encodes:0,decodes:0};
                  const dispatcher=batchDispatcher({capacity});
                  window.clients={};
                  const pixel=(x,y)=>Array.from(ctx.getImageData(x,y,1,1).data);
                  for(const {id,width,height} of layout){
                    const surface=document.createElement('canvas');surface.width=width;surface.height=height;
                    const draw=surface.getContext('2d');
                    const stream={};let processMs=1;
                    async function present(sequence,updates,dirty,missing=[]){
                      const now=Date.now(),bytes=updates.reduce((n,u)=>n+u.pixels.byteLength,0);
                      const job=representationJob({stream,epoch:1n,sequence,
                        limits:{...capacity,latencyMs:50,maxError:0,exact:true},
                        offers:[{kind:'regional',ready:true,maxError:0,base:sequence===1n?null:sequence-1n,
                          lease:()=>live[id],site:'browser',operations:['process'],networkMs:0,
                          resources:{observedMs:now,expiresMs:now+1000,processMs},
                          work:[{...capacity,computeUs:Math.ceil(processMs*1000),bytes}],prepare:()=>updates}],
                        commit:tiles=>{
                          const t=performance.now();
                          for(const region of missing)draw.clearRect(region%Math.ceil(width/128)*128,Math.floor(region/Math.ceil(width/128))*128,128,128);
                          tiles.forEach(put);
                          const ok=mix.push(id,sequence,surface,0n,dirty);
                          processMs=.9*processMs+.1*(performance.now()-t);
                          return ok;
                        }});
                      const result=await dispatcher.submit([job]);
                      if(result?.[0]!=='regional')throw Error('composition admission');
                      log.commits++;
                    }
                    const source=full&&id==='desktop'?'full':id;
                    const link=new WebSocket(`ws://127.0.0.1:${port}/regions/${source}?token=${encodeURIComponent(token)}`);
                    if(id==='desktop')link.addEventListener('message',({data})=>{
                      const view=new DataView(data);
                      if(view.getBigUint64(0)!==17n)return;
                      for(let offset=full?56:48;offset<data.byteLength;offset+=40+view.getUint32(offset+4)) {
                        if(view.getUint32(offset)===1 || (full&&view.getUint32(offset)===134))new Uint8Array(data)[offset+40]^=1;
                      }
                    });
                    function put({pixels,x=0,y=0,width:w=width,height:h=height}) {
                      draw.putImageData(new ImageData(new Uint8ClampedArray(pixels.buffer,pixels.byteOffset,pixels.length),w,h),x,y);
                    }
                    const times=[],prep=[];
                    log[id]={times,prep};
                    clients[id]=regionalLink({link,width,height,tile:128,epoch:1n,revision:1n,Reconstruction,TemporalReceiver,
                      updatesOnly:full&&id==='desktop',
                      pressure:()=>window.pressure && Date.now()-window.pressure.at<300?window.pressure.level:0,
                      canView:()=>live[id],onError:e=>log.errors.push(String(e)),
                      onClose(){live[id]=false;dispatcher.revoke(stream);mix.revoke(id);surface.width=0;},
                      async onRegions({sequence,tick,missing,updates}){
                        if(id!=='desktop'||missing.join()!==(full?'1,134':'1'))throw Error('unexpected gap');
                        await present(sequence,updates,undefined,missing);
                        if(pixel(128,0)[3]!==0||pixel(0,0)[0]!==((Number(tick)*3)&255))throw Error('partial output');
                        if(full&&pixel(1919,1079)[3]!==0)throw Error('edge not cleared');
                        log.partial.push(Number(sequence));log.independent+=updates.length;
                      },
                      async onFrame(frame){
                        const dirty=frame.dirty.length>0&&frame.dirty.length<=32?frame.dirty:undefined;
                        await present(frame.sequence,frame.updates??[frame],dirty);
                        const n=Number(frame.sequence);
                        times.push(performance.now()-start);prep.push(frame.prepareUs);
                        if(n===21 && id==='desktop' && pixel(128,0)[3]!==255)throw Error('repair missing');
                        if(id==='camera' && n===60){
                          if(pixel(768,256)[0]!==45)throw Error('camera absent');
                          log.cameraReady=true;await new Promise(resolve=>window.releaseCamera=resolve);
                        }
                        if(id==='desktop' && n===frames){
                          log.done=true;await new Promise(resolve=>window.releaseDesktop=resolve);
                        }
                      }});
                  }
                  window.finish=()=>{
                    if(pixel(768,256).join()!=='96,64,100,255')throw Error('camera not cleared');
                    if(log.commits!==frames+60||Object.values(dispatcher.usage()).some(Boolean))throw Error('dispatch leak');
                    dispatcher.close();
                    const result={partial:log.partial,independent:log.independent,commits:log.commits};
                    for(const id of Object.keys(clients)){
                      const {times,prep}=log[id];
                      const p95=a=>a.sort((x,y)=>x-y)[Math.ceil(.95*a.length)-1];
                      result[id]={...clients[id].stats(),firstMs:times[0],elapsedMs:times.at(-1),prepareP95us:p95(prep),
                        gapP95ms:p95(times.slice(1).map((t,i)=>t-times[i]))};
                      clients[id].close();
                    }
                    releaseCamera();releaseDesktop();mix.close();
                    if(pixel(0,0)[3])throw Error('display not cleared');
                    return result;
                  };
                }''',[config['port'],config['tokens']['studio'],full,frames])
                async def wait(condition):
                    await page.wait_for_function(f'log.errors.length || ({condition})',timeout=90000)
                    errors=await page.evaluate('log.errors')
                    assert not errors,errors
                if same:
                    from regional_span import transform
                    await second.wait_for_function('report.uploaded||report.error',timeout=15000)
                    assert await second.evaluate('report.uploaded===true')
                    compute=origin.issue(db,access['clip'],60,regional=True,codecs=origin.CODECS)
                    transform_task=asyncio.create_task(asyncio.to_thread(transform,path,Path(tmp)/'node_modules/@ozmalabs/ozmavideo',port,access['clip'],compute,span))
                await wait('log.cameraReady')
                worker.stdin.write(b'withdraw-camera\n')
                assert await worker.stdout.readline()==b'withdrawn\n'
                if cdn:
                    playback=await asyncio.to_thread(play)
                    origin.revoke(db,viewer)
                await wait('clients.camera.stats().closed && log.done')
                result=await page.evaluate('finish()')
                if cdn:result['cdn']=playback
                if same:
                    try:result['derived']=await transform_task
                    finally:origin.revoke(db,compute)
                    await second.wait_for_function('report.complete&&report.elapsedMs||report.error',timeout=90000)
                    result['handoff']=await second.evaluate('v=>verifySource(v)',result['derived'])
                desktop=result['desktop']
                assert result['partial']==[17,18,19,20] and result['independent']>=4,result
                assert desktop['repairs']==desktop['requests']==1 and desktop['damaged']==1+int(full),result
                assert desktop['frames']==frames-4 and result['camera']['frames']==60,result
                if full:
                    assert desktop['fullCopyBytes']==0 and desktop['tileBytes']<frames*1920*1080*4,result
                    await second.wait_for_function('report.elapsedMs||report.error',timeout=90000)
                    result['mirror']=await second.evaluate('()=>({...report,...client.stats()})')
                    assert result['mirror']['frames']==frames and not result['mirror']['damaged'],result
                    if gpu:assert result['mirror']['gpu']['uploadBytes']==result['mirror']['tileBytes'],result
                failure=None
                if media:
                    result['separateBrowser']=isolated
                    try: result['session']=await media_task
                    except Exception as error:
                        result['session_error']=str(error).splitlines()[0]
                        failure=error
                result['pressure']=monitor.stop()
                monitor=None
                if media:
                    events=await session.evaluate('window.mediaEvents??[]')
                    rows=result['pressure']['samples']
                    for event in events:
                        matches=[i for i,row in enumerate(rows) if row['wallMs']-row['intervalMs']<event['at']<=row['wallMs']]
                        event['sampleIndex']=matches[0] if len(matches)==1 else None
                    result['mediaEvents']=events
                if record:result['replay']=await second.evaluate('edge=>verifyReplay(edge)',dict(prefix=prefix,span=span) if edge else None)
                if edge:
                    origin.revoke(db,access['token'])
                    assert await asyncio.to_thread(fetch,1)==(401,b'')
                print(json.dumps({k:v for k,v in result.items() if k!='pressure'}))
                if os.getenv('OV_STUDIO_REPORT'):
                    with open(os.environ['OV_STUDIO_REPORT'],'x') as out:
                        json.dump(result,out,indent=2)
                if isolated:await capture.close()
                await browser.close()
                worker.stdin.write(b'done\n')
                assert await worker.wait()==0
                if failure: raise failure
        finally:
            if transform_task:await asyncio.gather(transform_task,return_exceptions=True)
            if monitor:monitor.stop()
            if media_task and not media_task.done():
                media_task.cancel()
                await asyncio.gather(media_task,return_exceptions=True)
            if worker.returncode is None:
                worker.kill()
                await worker.wait()
            await runner.cleanup()


if __name__=='__main__':
    asyncio.run(asyncio.wait_for(run(sys.argv[1]),150))
