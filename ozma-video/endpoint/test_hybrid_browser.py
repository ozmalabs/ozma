"""Verify independently encoded OVC1 units in the installed WebAssembly package."""
import asyncio
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from aiohttp import web
from playwright.async_api import async_playwright


async def main(folder):
    folder = Path(folder).resolve()
    here = Path(__file__).resolve().parent
    archive, = (here/'dist').glob('*.tgz')
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(['npm','install','--offline','--ignore-scripts','--no-audit','--no-fund',str(archive)],cwd=tmp,check=True)
        async def home(_):
            return web.Response(text='<!doctype html>',content_type='text/html')
        async def sample(request):
            name = request.match_info['name']
            if name not in {'target.rgba',*(c+ext for c in ('avc','hevc','av1') for ext in ('.ovc1','.rgba','.canonical','.base','.refine'))}:
                raise web.HTTPNotFound()
            return web.Response(body=(folder/name).read_bytes())
        app = web.Application()
        app.router.add_get('/',home)
        app.router.add_get('/sample/{name}',sample)
        app.router.add_static('/pkg',Path(tmp)/'node_modules/@ozmalabs/ozmavideo')
        runner = web.AppRunner(app)
        await runner.setup()
        try:
            await web.TCPSite(runner,'127.0.0.1',0).start()
            async with async_playwright() as pw:
                chromium=os.getenv('OZMA_CHROMIUM')
                browser = await pw.chromium.launch(executable_path=chromium) if chromium else await pw.firefox.launch()
                page = await browser.new_page()
                await page.goto(f'http://127.0.0.1:{runner.addresses[0][1]}/')
                print(json.dumps(await asyncio.wait_for(page.evaluate('''async()=>{
                  const {hybridReceiver,Reconstruction,initialize,encodeOperation,decoderProfiles,tiledReceiver,codecStartup,startPicture,deliverStartup}=await import('/pkg/index.js');
                  await initialize();
                  const profiles=decoderProfiles({Reconstruction});
                  const {batchDispatcher,representationJob}=await import('/pkg/index.js');
                  const capacity={bytes:262144,bps:8000000,computeUs:500000,decodes:1,encodes:0};
                  const graph=batchDispatcher({capacity});
                  const load=async name=>new Uint8Array(await (await fetch('/sample/'+name)).arrayBuffer());
                  const target=await load('target.rgba'), results={};
                  for(const codec of ['avc','hevc','av1']) {
                    const bytes=await load(codec+'.ovc1'), pixels=await load(codec+'.rgba');
                    for(const mode of ['webcodecs','sender','canonical']) {
                      let output, refresh=0, reason;
                      const receiver=hybridReceiver({Reconstruction,width:128,height:128,canView:()=>true,
                        decode: mode==='sender'? async()=>pixels:undefined,
                        onRefresh:e=>{refresh++;reason=String(e);},onFrame:f=>output=f});
                      const sample=mode==='canonical'?await load(codec+'.canonical'):bytes;
                      const accepted=await receiver.receive(sample);
                      if(mode==='canonical') {
                        const base=await load(codec+'.base'),refine=await load(codec+'.refine');
                        const now=Date.now(),raw={kind:'raw',ready:true,exact:true,decodeMs:0,scratchBytes:0,bytes:target.length};
                        const offer={...raw,kind:'codec',bytes:base.length+refine.length,decodeMs:10,
                          profile:{codec:base[4],profile:1,error:base[5]},observedMs:now,expiresMs:now+5000,
                          preview:{bytes:base.length,error:base[5],decodeMs:5}};
                        const choose=()=>startPicture({frame:{width:128,height:128},profiles,canView:()=>true,
                          offers:[raw,offer],linkBps:8000000,deadlineMs:100,maxBytes:65536,memoryBytes:262144});
                        if(choose().kind!=='raw')throw Error('unknown codec selected');
                        const verified=await profiles.probe({bytes:base,width:128,height:128,maxError:base[5]});
                        if(choose().kind!==(verified?'codec':'raw')||choose().preview)throw Error('startup selection');
                        results[codec+'_selection']=choose().kind;
                        const digest=Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',target)),v=>v.toString(16).padStart(2,'0')).join('');
                        let committed=0;
                        const dispatch=records=>deliverStartup({frame:{width:128,height:128,epoch:1n,sequence:1n,digest},
                          profiles,Reconstruction,raw:target,canView:()=>true,representations:[{records,cost:offer}],
                          linkBps:8000000,deadlineMs:500,maxBytes:65536,memoryBytes:262144,
                          onFrame:({pixels})=>{if(!pixels.every((p,i)=>p===target[i]))throw Error('wrong startup');committed++;}});
                        const selected=await dispatch([base,refine]);
                        if(selected!==(verified?'codec':'raw'))throw Error('catalogue dispatch');
                        const bad=refine.slice();bad[bad.length-1]^=1;
                        if(await dispatch([base,bad])!=='raw'||committed!==2)throw Error('catalogue recovery');
                        results[codec+'_dispatch']=selected;
                        for(const tolerance of [0,255]) {
                          let exact,preview;
                          const start=codecStartup({Reconstruction,width:128,height:128,epoch:1n,sequence:1n,tolerance,
                            canView:()=>true,onPreview:p=>preview=p,onFrame:f=>exact=f});
                          if(await start.receive(base)!==accepted||exact||!!preview!==(accepted&&tolerance>0))throw Error('preview gate');
                          if(preview&&!preview.pixels.every((p,i)=>Math.abs(p-target[i])<=preview.maxError))throw Error('preview error');
                          if(accepted && (!await start.receive(refine)||!exact.pixels.every((p,i)=>p===target[i])))throw Error('refinement');
                          start.close();
                        }
                        results[codec+'_startup']={accepted,base:base.length,error:base[5],total:base.length+refine.length};
                        let shown=0,requested=0;
                        const tiles=tiledReceiver({Reconstruction,width:256,height:128,tile:128,canView:()=>true,
                          onFrame:({pixels})=>{
                            for(let i=0;i<pixels.length;i++) {
                              const expected=i%1024<512?target[Math.floor(i/1024)*512+i%512]:77;
                              if(pixels[i]!==expected)throw Error('mixed pixels');
                            }
                            shown++;
                          },onRefresh:()=>requested++});
                        function wrap(id,data){const r=new Uint8Array(data.length+4);r[3]=id;r.set(data,4);return r;}
                        const ui=encodeOperation({kind:'seed',width:128,height:128,epoch:1n,next:1n,data:new Uint8Array(65536).fill(77)});
                        const manifest={epoch:1n,sequence:1n,refresh:true,count:2};
                        const ok=await tiles.receiveMixed(manifest,[wrap(1,ui),wrap(0,sample)]);
                        if(ok!==accepted||shown!==Number(ok)||requested!==Number(!ok))throw Error('mixed commit');
                        if(!ok && !tiles.receive(manifest,[wrap(1,ui),wrap(0,encodeOperation({kind:'seed',width:128,height:128,epoch:1n,next:1n,data:target}))]))throw Error('mixed refresh');
                        results[codec+'_tiles']=ok?'exact':'reseeded';tiles.close();
                      }
                      if(mode!=='sender') {
                        const query={width:128,height:128,codec:sample[4],profile:sample[7],corrected:true};
                        const pending=profiles.probe({bytes:sample,width:128,height:128});
                        if(profiles.lookup(query)||await pending!==accepted||profiles.lookup(query)!==accepted)
                          throw Error('incorrect codec evidence');
                        if(mode==='canonical'){
                          const t=Date.now();let delivered=false;
                          const route={site:'browser',ready:true,maxError:0,base:null,lease:()=>true,
                            width:128,height:128,work:[capacity],resources:{observedMs:t,expiresMs:t+5000,decode:1,decodeMs:10}};
                          const job=representationJob({stream:{},epoch:1n,sequence:1n,profiles,
                            limits:{...capacity,latencyMs:500,maxError:0,exact:true},
                            offers:[{...route,kind:codec,profile:query,networkMs:sample.length/1000,operations:['decode'],
                              async prepare(){let p;const d=hybridReceiver({Reconstruction,width:128,height:128,canView:()=>true,
                                onRefresh:()=>{},onFrame:f=>p=f.pixels});
                                try{await d.receive(sample);return p;}finally{d.close();}}},
                              {...route,kind:'raw',networkMs:target.length/1000,operations:['decode'],prepare:()=>target.slice()}],
                            commit:p=>delivered=p.length===target.length&&p.every((x,i)=>x===target[i])});
                          const choice=await graph.submit([job]);
                          if(!delivered||choice?.[0]!==(accepted&&sample.length<target.length?codec:'raw'))throw Error('graph delivery');
                          results[codec+'_graph']=choice[0];
                          const {incrementalCatalogue}=await import('/pkg/index.js');
                          const commits=[],limits={...capacity,latencyMs:1000,maxError:0,exact:true};
                          const cat=incrementalCatalogue({dispatcher:graph,profiles,epoch:1n,width:128,height:128,
                            canView:()=>true,present:f=>!!commits.push(f.kind)});
                          const digest=Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',target)),v=>v.toString(16).padStart(2,'0')).join('');
                          const common={...route,networkMs:0,operations:['decode']};
                          const a={...common,id:'codec',kind:codec,profile:query,reference:{}},b={...common,id:'tiles',kind:'regional',reference:{},networkMs:100};
                          if(!cat.apply({revision:1,upsert:[a,b]}))throw Error('initial routes');
                          const offer=(r,sequence)=>({id:r.id,reference:r.reference,base:null,async prepare(){
                            let frame;
                            const d=hybridReceiver({Reconstruction,width:128,height:128,canView:()=>true,onRefresh:()=>{},onFrame:f=>frame=f});
                            try{await d.receive(r===a?sample:encodeOperation({kind:'seed',width:128,height:128,epoch:1n,next:sequence,data:target}));return frame;}
                            finally{d.close();}
                          }});
                          const next=sequence=>cat.deliver({sequence,limits,digest,frames:[offer(a,sequence),offer(b,sequence)]});
                          if(await next(1n)!==(accepted?codec:'regional')||!cat.apply({revision:2,withdraw:['codec']})||
                             await next(2n)!=='regional'||commits.length!==2)throw Error('incremental transition '+codec+' '+commits);
                          results[codec+'_transition']=commits;cat.close();
                        }
                        profiles.invalidate(query);
                        if(profiles.lookup(query))throw Error('stale evidence');
                      }
                      if(!accepted && (mode==='sender'||output||refresh!==1))throw Error(codec+' '+mode+' failed');
                      if(!accepted) {
                        const seed=encodeOperation({kind:'seed',width:128,height:128,epoch:1n,next:1n,data:target});
                        if(!await receiver.receive(seed))throw Error('refresh failed');
                      }
                      if(!output.pixels.every((p,i)=>p===target[i]))throw Error('wrong pixels');
                      const patch=encodeOperation({kind:'replace',width:1,height:1,epoch:1n,base:1n,next:2n,data:Uint8Array.of(3,2,1,0)});
                      if(!await receiver.receive(patch)||output.pixels[0]!==3||output.sequence!==2n)throw Error('continuation');
                      results[codec+'_'+mode]=accepted?'exact':'refresh: '+reason;
                      receiver.close();
                    }
                  }
                  profiles.close();return results;
                }'''),30)))
                await browser.close()
        finally:
            await runner.cleanup()


if __name__=='__main__':
    asyncio.run(main(sys.argv[1]))
