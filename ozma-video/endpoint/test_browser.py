"""Test the actual npm archive in Firefox on loopback. No live camera required."""
import asyncio
import base64
import json
import os
import sys
from pathlib import Path
import subprocess
import tempfile
import time

from aiohttp import web, WSMsgType
from playwright.async_api import async_playwright
from conference import Conference


async def native(page, binary, revoke):
    if not os.environ.get('OV_TEST_XVFB'):
        raise RuntimeError('use the disposable Xvfb wrapper')
    process = await asyncio.create_subprocess_exec(binary, stdin=asyncio.subprocess.PIPE,
                                                   stdout=asyncio.subprocess.PIPE)
    try:
        config = json.loads(await asyncio.wait_for(process.stdout.readline(), 10))
        config['certificateDerBase64'] = base64.b64encode(bytes(config.pop('der'))).decode()
        seconds = int(os.environ.get('OV_BROWSER_SECONDS', '3'))
        if not 1 <= seconds <= 40:
            raise ValueError('expected a 1–40 second window')
        isolated = os.getenv('OV_ISOLATED_MIC') == '1'
        low = os.getenv('OV_SMALL_CAMERA') == '1'
        profile_path=os.getenv('OV_CAPTURE_OBSERVATIONS')
        if profile_path:
            snapshot=json.loads(Path(profile_path).read_text())
            if low or os.getenv('OV_ADAPT_CAMERA')=='1':raise ValueError('choose one capture policy')
            admission=await page.evaluate('''async snapshot=>{
              const {captureAdmission}=await import('/pkg/session.js');
              return captureAdmission({...snapshot,now:Date.now(),canReduce:()=>snapshot.allowCompact===true});
            }''',snapshot)
            if not admission:raise RuntimeError('no qualified capture profile')
            low=admission=='compact'
        continuous=os.getenv('OV_CONTINUOUS')=='1'
        if continuous and (low or profile_path or os.getenv('OV_LIVE_ADMISSION')=='1'):
            raise ValueError('continuous test requires HD startup without restart')
        await page.evaluate('v=>{window.continuous=v}',continuous)
        adapt = os.getenv('OV_ADAPT_CAMERA') == '1' or continuous
        priority = os.getenv('OV_AUDIO_PRIORITY') == '1'
        direct = os.getenv('OV_DIRECT_MIC') == '1'
        worker_transport=os.getenv('OV_WORKER_TRANSPORT')=='1'
        await page.evaluate('v=>{window.liveAdmission=v}',os.getenv('OV_LIVE_ADMISSION')=='1')
        await page.evaluate('v=>{globalThis.ozmaAudioIsolation=v}',os.getenv('OV_AUDIO_ISOLATION')=='1')
        await page.evaluate('v=>{globalThis.ozmaPredictPressure=v}',os.getenv('OV_PREDICT_PRESSURE')=='1')
        await page.evaluate('v=>{globalThis.ozmaAdaptiveCadence=v}',os.getenv('OV_ADAPTIVE_CADENCE')=='1')
        await page.evaluate('v=>{globalThis.ozmaWorkerCamera=v}',os.getenv('OV_WORKER_CAMERA')=='1')
        await page.evaluate('v=>{globalThis.ozmaCaptureDeadline=v}',os.getenv('OV_CAPTURE_DEADLINE')=='1')
        await page.evaluate('v=>{globalThis.ozmaWorkerTransport=v}',worker_transport)
        await page.evaluate('v=>{globalThis.ozmaDirectMic=v}',direct)
        await page.evaluate('v=>{globalThis.ozmaAudioDeadlines=v}',os.getenv('OV_AUDIO_DEADLINES')=='1')
        result = await asyncio.wait_for(page.evaluate('''async ([config,seconds,isolated,low,adapt,priority]) => {
            globalThis.ozmaIsolatedMic=isolated;
            globalThis.ozmaAudioPriority=priority;
            const {connectOzmaSession,adaptCamera,captureLedger,continuousCapture} = await import('/pkg/session.js');
            const {initialize,Reconstruction,operationReceiver,observeResources}=await import('/pkg/index.js');
            await initialize();
            let pictures=0, refreshes=0;
            const received=new Uint8Array(12*3072);
            const ops=operationReceiver({Reconstruction,width:32,height:24,canView:()=>!window.ended,
              onRefresh:()=>refreshes++,onPicture:({pixels})=>received.set(pixels,pictures++*3072)});
            const canvas = document.createElement('canvas');
            document.body.append(canvas);
            window.ended=false;
            window.alpha=()=>canvas.getContext('2d').getImageData(1,1,1,1).data[3];
            const start=performance.now();
            const client = await connectOzmaSession({...config,canvas,onStatus:e=>{
              if(e.type==='closed') {window.ended=true;ops.close();}
              if(e.type==='video_operation') ops.receive(Uint8Array.from(atob(e.detail),c=>c.charCodeAt(0)));
            }});
            window.sessionForTest = client;
            if(window.pressureChannel||globalThis.ozmaAdaptiveCadence){
              const predict=globalThis.ozmaPredictPressure?(await import('/pkg/index.js')).audioPressure():null;
              window.pressureCounts=[0,0,0];
              let drops=0,ageTotal=0,samples=0,holdUntil=0,signals=0;
              const timer=window.studioPressureTimer=setInterval(()=>{
                if(ended){clearInterval(timer);return;}
                const stats=client.stats();
                const next=stats.micQueueDrops+stats.cameraDropped;
                const now=Date.now();
                const mean=(stats.micLatencyTotalMs-ageTotal)/Math.max(1,stats.micLatencySamples-samples);
                if(next>drops||mean>40)holdUntil=now+1000;
                const count=stats.micWorkletPressure+stats.micWorkerPressure;
                const level=predict?predict(stats,performance.now()):now<holdUntil?2:mean>25||count>signals?1:0;
                if(window.pressureChannel&&(level||next>drops)){
                  const events=window.mediaEvents??=[];
                  if(events.length<800)events.push({at:now,level,drops:stats.micQueueDrops,cameraDrops:stats.cameraDropped,
                    meanMs:mean,pcmPeakMs:stats.micPcmQueueMaxMs,encodePeakMs:stats.micEncodeMaxMs});
                }
                window.pressureCounts[level]++;
                signals=count;globalThis.ozmaMediaPressure=level;
                window.pressureChannel?.postMessage({level,at:now});drops=next;
                ageTotal=stats.micLatencyTotalMs;samples=stats.micLatencySamples;
              },predict?50:100);
            }
            if(low) await client.start_compact_capture(true);
            else await client.start_capture(true,true);
            let firstSubmit, firstOutput;
            for(let i=0;i<300;i++) {
              const s=client.stats();
              if(s.cameraFrames) firstSubmit ??= performance.now();
              if(s.cameraEncoded) firstOutput ??= performance.now();
              if(s.videoFrames>=3 && s.cameraEncoded>=3 && s.micPackets>=3 && alpha()===255) {
                const ready=performance.now();
                let adaptationError;
                if(window.continuous){
                  const scope={},workload={};window.currentCapture=scope;
                  window.stopControl=continuousCapture(client,{scope,workload,currentScope:()=>ended?null:window.currentCapture,
                    intervalMs:500,bytes:1280*720*16,canReduce:()=>true,
                    resources:()=>({observedMs:Date.now(),linkBps:410000,audioBps:160000,freeBytes:32000000}),
                    onError:e=>{adaptationError=String(e);}});
                }else if(adapt) {
                  if(s.cameraWidth<=640)throw Error('expected initial HD camera');
                  adaptCamera(client,{canReduce:()=>true,intervalMs:250,bandwidthBps:()=>250000,
                    onError:e=>{adaptationError=String(e);}});
                }
                const dst=document.createElement('canvas'); dst.width=canvas.width; dst.height=canvas.height;
                const ctx=dst.getContext('2d'), processMs=[];
                for(let n=0;n<10;n++) {
                  const t=performance.now();
                  ctx.drawImage(canvas,0,0);ctx.getImageData(0,0,1,1);
                  processMs.push(performance.now()-t);
                }
                const report=await observeResources({codec:'avc1.42E01E',width:canvas.width,height:canvas.height,
                  samples:{processMs}});
                client.report_video_resources(JSON.stringify(report));
                let observation;
                if(window.liveAdmission){
                  const ledger=captureLedger(),scope={},workload={};
                  const start=client.stats(),t=performance.now();
                  await new Promise(r=>setTimeout(r,2500));
                  const end=client.stats();
                  const measurement=ledger.observe({scope,workload,start,end,elapsedMs:performance.now()-t,
                    bytes:start.cameraWidth*start.cameraHeight*16});
                  const resources={observedMs:Date.now(),linkBps:8000000,audioBps:160000,freeBytes:32000000};
                  const choice=ledger.choose({scope,workload,resources,canReduce:()=>low});
                  if(choice!==(low?'compact':'hd')||pictures!==12||ended)throw Error(`capture admission: ${JSON.stringify(measurement)}`);
                  client.stop_capture();
                  if(choice==='compact')await client.start_compact_capture(true);else await client.start_capture(true,true);
                  observation={choice,measurement};
                }
                const begin=performance.now(), initial=client.stats();
                await new Promise(r=>setTimeout(r,seconds*1000));
                const last=client.stats();
                window.currentCapture=null;window.stopControl?.();
                const elapsed=performance.now()-begin;
                if(adaptationError)throw Error(adaptationError);
                if(pictures!==12 || refreshes)throw Error(`reconstruction: ${pictures} pictures, ${refreshes} refreshes ${JSON.stringify(last)}`);
                const sha256=Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256',received)),
                  v=>v.toString(16).padStart(2,'0')).join('');
                const counts={display:last.videoFrames-initial.videoFrames,camera:last.cameraFrames-initial.cameraFrames,
                  encoded:last.cameraEncoded-initial.cameraEncoded,sent:last.cameraSent-initial.cameraSent,
                  microphone:last.micPackets-initial.micPackets};
                if(ended || Math.min(...Object.values(counts))<=0 || last.micErrors || last.cameraErrors || last.videoErrors)
                  throw Error(`stream failed: ${JSON.stringify({...last,pressureCounts:window.pressureCounts,cadenceDeferrals:globalThis.ozmaCameraCadenceDeferrals})}`);
                return {...counts,sha256,pictures,observation,continuous:window.continuous,initial_width:s.cameraWidth,
                  worker_packets:last.micWorkerPackets-initial.micWorkerPackets,
                  worker_camera:globalThis.ozmaWorkerCameraActive===true,
                  worklet_pressure:last.micWorkletPressure,worker_pressure:last.micWorkerPressure,
                  pressure_peak_ms:last.micPressureMaxMs,
                  cadence_deferrals:globalThis.ozmaCameraCadenceDeferrals,
                  pressure_counts:window.pressureCounts,
                  stages:Object.fromEntries(Object.entries(last).filter(([k])=>/^mic(Capture|PcmQueue|Encode|PacketQueue|Transport).*(Samples|Ms)$/.test(k))),
                  direct_packets:last.micDirectPackets-initial.micDirectPackets,
                  transport_active:last.workerTransportActive,transport_errors:last.workerTransportErrors,
                  transport_mic:last.workerTransportMicPackets-initial.workerTransportMicPackets,
                  transport_camera:last.workerTransportCameraFragments-initial.workerTransportCameraFragments,
                  priority,deferrals:last.cameraAudioDeferrals,mic_encode_peak:last.micEncodeHighWater,
                  packet_peak:last.micPacketHighWater,latency_samples:last.micLatencySamples,
                  latency_mean:last.micLatencyMeanMs,latency_max:last.micLatencyMaxMs,
                  mic_send_peak:last.micSendHighWater,camera_peak:last.cameraQueueHighWater,
                  worklet_packets:last.micWorkletPackets-initial.micWorkletPackets,
                  window_ms:elapsed,ready_ms:ready-start,process_ms:report.processMs,
                  camera_bytes:last.cameraBytes-initial.cameraBytes,total_sent:last.cameraSent,total_dropped:last.cameraDropped,
                  first_output_lag_ms:firstOutput-firstSubmit, outstanding:last.cameraFrames-last.cameraEncoded};
              }
              await new Promise(r=>setTimeout(r,5));
            }
            throw Error(`media timeout: ${JSON.stringify(client.stats())} ${client.last_error()}`);
        }''',[config, seconds, isolated, low, adapt, priority]), 25+seconds)
        if profile_path:result['captureAdmission']=admission
        if direct and (not result['direct_packets'] or result['direct_packets']!=result['microphone']):
            raise AssertionError(('direct microphone path inactive',result))
        if os.getenv('OV_WORKER_CAMERA')=='1' and not result['worker_camera']:
            raise AssertionError(('camera worker inactive',result))
        if os.getenv('OV_CAPTURE_DEADLINE')=='1' and not result['latency_samples']:
            raise AssertionError(('missing capture timing',result))
        if os.getenv('OV_AUDIO_ISOLATION')=='1' and not result['stages'].get('micCaptureToCompleteSamples'):
            raise AssertionError(('missing stage timing',result))
        if worker_transport and not (result['transport_active'] and not result['transport_errors'] and
                                     result['transport_mic'] and result['transport_camera'] and result['direct_packets']):
            raise AssertionError(('worker transport inactive',result))
        if await asyncio.wait_for(process.stdout.readline(), 8) != b'camera and microphone decoded\n':
            raise ValueError('native camera or microphone decode missing')
        live = json.loads(await asyncio.wait_for(process.stdout.readline(), 10))
        if result['sha256'] != live.pop('sha256') or sum(live['operations']) != result['pictures']:
            raise ValueError('camera reconstruction mismatch')
        start = time.monotonic()
        if not revoke:
            await page.evaluate('sessionForTest.close()')
            await page.wait_for_function('ended', timeout=5000)
        process.stdin.write(b'revoke\n')
        decoded = json.loads(await asyncio.wait_for(process.stdout.readline(), 5))
        if (low or adapt) and (decoded['width']>640 or decoded['height']>360):
            raise ValueError('compact resolution exceeded')
        if await asyncio.wait_for(process.stdout.readline(), 5) != b'revoked\n':
            raise ValueError('authority still active')
        await page.wait_for_function('ended && !sessionForTest.capture_state().video && !sessionForTest.capture_state().audio && alpha()===0', timeout=5000)
        if worker_transport and await page.evaluate('sessionForTest.stats().workerTransportActive===true'):
            raise AssertionError('worker still active at teardown')
        if await page.evaluate('globalThis.ozmaWorkerCameraActive===true'):
            raise AssertionError('camera worker still active at teardown')
        elapsed = (time.monotonic() - start)*1000
        process.stdin.write(b'done\n')
        if await asyncio.wait_for(process.wait(), 10):
            raise ValueError('native shutdown failed')
        print(json.dumps(dict(result, **decoded, **live, isolated_requested=isolated, shutdown='revoke' if revoke else 'close',
                              observed_shutdown_ms=round(elapsed,2))))
        return dict(result, **decoded, **live, observed_shutdown_ms=round(elapsed,2))
    finally:
        if process.returncode is None:
            process.kill()
            await process.wait()
        if not page.is_closed():
            await page.evaluate('''()=>{
              clearInterval(window.studioPressureTimer);
              window.currentCapture=null;window.stopControl?.();
              window.pressureChannel?.postMessage({level:0,at:Date.now()});
              globalThis.ozmaMediaPressure=0;
              if(window.sessionForTest&&!window.ended)window.sessionForTest.close();
            }''')


async def main():
    here = Path(__file__).resolve().parent
    archive, = (here/'dist').glob('*.tgz')
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(['npm', 'install', '--offline', '--ignore-scripts', '--no-audit', '--no-fund',
                        str(archive)], cwd=tmp, check=True)
        root = Path(tmp)/'node_modules/@ozmalabs/ozmavideo'
        app = web.Application()
        links = {}

        async def socket(request):
            name = int(request.match_info['name'])
            ws = web.WebSocketResponse(max_msg_size=1115)
            await ws.prepare(request)
            links[name] = ws
            async for msg in ws:
                if msg.type == WSMsgType.BINARY:
                    await links[1-name].send_bytes(msg.data)
            return ws

        async def home(_):
            return web.Response(text='<!doctype html><title>OzmaVideo</title>',content_type='text/html')

        app.router.add_get('/', home)
        app.router.add_get('/ws/{name}', socket)
        room = Conference()
        app.router.add_get('/room/{who}/{source}', room.socket)
        app.router.add_get('/operations/{role}', room.operations)
        app.router.add_static('/pkg', root)
        runner = web.AppRunner(app)
        await runner.setup()
        try:
            site = web.TCPSite(runner, '127.0.0.1', 0)
            await site.start()
            async with async_playwright() as playwright:
                prefs = {
                    'media.peerconnection.ice.loopback': True,
                    'media.peerconnection.ice.force_interface': 'lo',
                    'media.peerconnection.ice.obfuscate_host_addresses': False,
                    'media.navigator.streams.fake': True,
                    'media.navigator.permission.disabled': True,
                    'media.autoplay.default': 0,
                }
                browser = await playwright.firefox.launch(firefox_user_prefs=prefs)
                page = await browser.new_page()
                page.on('pageerror', lambda e: print('page error:', e))
                await page.goto(f'http://127.0.0.1:{runner.addresses[0][1]}/')
                print(await asyncio.wait_for(page.evaluate((here/'browser.js').read_text()), 50))
                await asyncio.wait_for(room.run(playwright, page, page.url), 120)
                await browser.close()
                if len(sys.argv)>1:
                    for revoke in (True, False):
                        browser = await playwright.firefox.launch(firefox_user_prefs=prefs)
                        try:
                            page = await browser.new_page()
                            page.on('console',lambda message: print(message.text) if message.text.startswith('Mic Worker') else None)
                            await page.goto(f'http://127.0.0.1:{runner.addresses[0][1]}/')
                            await native(page,sys.argv[1],revoke)
                        finally:
                            await browser.close()
        finally:
            await runner.cleanup()


if __name__ == '__main__':
    asyncio.run(main())
