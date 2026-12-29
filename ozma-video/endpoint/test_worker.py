"""Two independent browser consumers sharing native OVT1 worker outputs."""
import asyncio
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

from aiohttp import web
from playwright.async_api import async_playwright


async def run(binary):
    window=int(os.getenv('OV_WINDOW','1'))
    delay=int(os.getenv('OV_FEEDBACK_MS','0'))
    corrupt=os.getenv('OV_CORRUPT')=='1'
    adaptive=os.getenv('OV_ADAPT_WINDOW')=='1'
    anchor=int(os.getenv('OV_ANCHOR','0'))
    chromium=os.getenv('OZMA_CHROMIUM')
    end=int(os.getenv('OV_WORKER_FRAMES','48'))
    assert window in (1,2,4,8) and 0<=delay<=100 and 48<=end<=2400 and end%window==0
    assert anchor in (0,4,8) and (not adaptive or end%24==0)
    here=Path(__file__).resolve().parent
    archive,=(here/'dist').glob('*.tgz')
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(['npm','install','--offline','--ignore-scripts','--no-audit','--no-fund',str(archive)],cwd=tmp,check=True)
        app=web.Application()
        async def home(_):
            return web.Response(text='<!doctype html>',content_type='text/html')
        app.router.add_get('/',home)
        app.router.add_static('/pkg',Path(tmp)/'node_modules/@ozmalabs/ozmavideo')
        runner=web.AppRunner(app)
        await runner.setup()
        await web.TCPSite(runner,'127.0.0.1',0).start()
        worker=await asyncio.create_subprocess_exec(binary,stdin=asyncio.subprocess.PIPE,stdout=asyncio.subprocess.PIPE)
        try:
            config=json.loads(await worker.stdout.readline())
            async with async_playwright() as pw:
                browsers=[await pw.chromium.launch(executable_path=chromium,args=['--enable-unsafe-webgpu','--use-angle=swiftshader','--enable-features=Vulkan','--disable-vulkan-surface','--use-vulkan=swiftshader']) if chromium else await pw.firefox.launch() for _ in range(2)]
                pages=[await b.new_page() for b in browsers]
                async def launch(page,role):
                    await page.goto(f'http://127.0.0.1:{runner.addresses[0][1]}/')
                    await page.evaluate('''async ([port,role,token,windowSize,delay,end,corrupt,adaptive,anchor,gpu])=>{
                      const {initialize,TemporalReceiver,ProgressiveReceiver,motionLink,motionWireReceiver,mediaWindow}=await import('/pkg/index.js');
                      await initialize();
                      const wireReceiver=gpu?await motionWireReceiver({width:320,height:192,epoch:1n,revision:1n,canView:()=>true}):undefined;
                      if(gpu && wireReceiver.backend!=='webgpu')throw Error('GPU unavailable');
                      const canvas=document.createElement('canvas');canvas.width=320;canvas.height=192;
                      document.body.append(canvas);
                      const ws=new WebSocket(`ws://127.0.0.1:${port}/motion/${role}?window=${windowSize}&adaptive=${adaptive}&anchor=${anchor}&token=${encodeURIComponent(token)}`);
                      const send=ws.send.bind(ws);
                      if(corrupt && role==='gallery')ws.addEventListener('message',({data})=>{
                        const view=new DataView(data);
                        if(view.byteLength>41 && (view.getUint8(0)&15)===1 && view.getBigUint64(1)===9n)
                          new Uint8Array(data)[data.byteLength-1]^=1;
                      });
                      if(delay)ws.send=data=>setTimeout(()=>send(data),delay);
                      const start=performance.now();
                      window.log={previews:[],seedSequences:[],error:null,pressureReports:0,presented:0};
                      window.client=motionLink({link:ws,wireReceiver,windowSize,adaptive,TemporalReceiver,ProgressiveReceiver,width:320,height:192,epoch:1n,revision:1n,
                        canView:()=>true,tolerance:role==='gallery'?15:undefined,
                        windowLimit:()=>{
                          const pressure=log.position>=24 && client.stats().pictures<36;
                          if(pressure)log.pressureReports++;
                          return mediaWindow({freeBytes:4<<20,packetBytes:246784,linkBps:500000000,audioBps:128000,
                            deadlineMs:100,processMs:4,micPending:pressure?4:0,micAgeMs:2,observedMs:Date.now(),expiresMs:Date.now()+500});
                        },
                        onPreview:({pixels,maxError})=>{
                          for(let i=0;i<pixels.length;i++) {
                            const x=(i>>>2)%320,y=Math.floor(i/1280)+4;
                            const expected=[x^y,y*3,x*7+y,255][i%4]&255;
                            if(Math.abs(pixels[i]-expected)>maxError)throw Error('invalid tolerance');
                          }
                          log.previews.push(maxError);
                        },
                        async onFrame({sequence,seed}) {
                          if(gpu){await wireReceiver.present(canvas);log.presented++;}
                          if(sequence===1n){log.firstMs=performance.now()-start;log.seedBytes=client.stats().bytes;}
                          if(seed)log.seedSequences.push(Number(sequence));
                          if(sequence===24n || sequence===BigInt(end)) {
                            log.elapsedMs=performance.now()-start;
                            log.position=Number(sequence);
                            await new Promise(resolve=>window.resume=resolve);
                          }
                          return !(!corrupt && role==='gallery' && sequence===9n);
                        },onError:e=>log.error=String(e)});
                    }''',[config['port'],role,config['tokens'][role],window,delay,end,corrupt,adaptive,anchor,bool(chromium)])
                await asyncio.gather(*(launch(p,role) for p,role in zip(pages,['gallery','red'])))
                gallery,red=pages
                await asyncio.gather(*(p.wait_for_function('log.position===24 || log.error',timeout=5000) for p in pages))
                worker.stdin.write(b'withdraw-motion\n')
                assert await worker.stdout.readline()==b'withdrawn\n'
                await gallery.wait_for_function('client.stats().closed')
                await red.evaluate('resume()')
                await red.wait_for_function('n=>log.position===n || log.error',arg=end,timeout=60000)
                reports=[await p.evaluate('()=>({...log,...client.stats()})') for p in pages]
                assert not any(r['error'] for r in reports),reports
                if chromium: assert all(r['presented']==r['pictures'] for r in reports),reports
                assert reports[0]['previews']==[15,3] and reports[1]['previews']==[],reports
                recovery=next(n for n in reports[0]['seedSequences'] if n>9)
                assert 10<=recovery<=min(9+window,8+anchor if anchor else 17),reports
                if not adaptive: assert recovery==min(9+window,8+anchor if anchor else 17),reports
                assert reports[1]['seedSequences']==[1]+(list(range(anchor,end+1,anchor)) if anchor else []),reports
                assert [r['pictures'] for r in reports]==[34-recovery-int(corrupt),end],reports
                assert reports[0]['invalid']==int(corrupt) and not reports[1]['invalid'],reports
                assert reports[0]['suppressed']==recovery-10+int(corrupt) and not reports[1]['suppressed'],reports
                if not adaptive: assert [r['reports'] for r in reports]==[24//window-1,end//window-1],reports
                assert all(r['maxWindow']<=window for r in reports)
                if adaptive: assert reports[1]['pressureReports']==12,reports
                worker.stdin.write(b'stats\n')
                stats=json.loads(await worker.stdout.readline())
                extra=int(not anchor or recovery%anchor!=0)
                assert stats['hits']==24-extra and stats['prepared']==end+extra,stats
                assert stats['bytes']==sum(r['bytes'] for r in reports),stats
                print(json.dumps(dict(window=window,delay=delay,receivers=reports,worker=stats)))
                await red.evaluate('client.close()')
                await asyncio.gather(*(b.close() for b in browsers))
                worker.stdin.write(b'done\n')
                assert await worker.wait()==0
        finally:
            if worker.returncode is None:
                worker.kill()
                await worker.wait()
            await runner.cleanup()


if __name__=='__main__':
    asyncio.run(asyncio.wait_for(run(sys.argv[1]),75))
