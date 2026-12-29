"""Synthetic stereo input through AudioWorklet, Worker Opus and a transferred sink."""
import asyncio
import os
from pathlib import Path

from playwright.async_api import async_playwright


async def main():
    source = Path(__file__).resolve().parents[1] / 'src/mic_worker.js'
    async with async_playwright() as pw:
        browser = await pw.chromium.launch(executable_path=os.environ['OZMA_CHROMIUM'],
                                          args=['--autoplay-policy=no-user-gesture-required'])
        page = await browser.new_page()
        await page.route('http://127.0.0.1/', lambda route: route.fulfill(body='<!doctype html>', content_type='text/html'))
        await page.goto('http://127.0.0.1/')
        print(await page.evaluate('''async src=>{
          const {startMicWorker}=await import(URL.createObjectURL(new Blob([src],{type:'text/javascript'})));
          const context=new AudioContext({sampleRate:48000});
          await context.resume();
          const source=context.createOscillator(), processor=context.createScriptProcessor(1024,2,2);
          let packets=0, reported=0, errors=0, aborted=false, lost=0;
          globalThis.ozmaMicWritable=channel=>{
            if(channel!==42)throw Error('channel');
            return new WritableStream({write(packet){
              if(!(packet instanceof Uint8Array)||!packet.length)throw Error('empty packet');
              packets++;
            },abort(){aborted=true;}});
          };
          source.start();
          const handle=await startMicWorker({codec:'opus',sampleRate:48000,numberOfChannels:2,bitrate:96000},
            ()=>errors++,(pcm,depth,drops,peak,age,late,failed)=>{lost+=pcm+drops;errors+=Number(failed);},
            8,source,processor,42,(sent,size,expired,peak,failed,dropped)=>{
              reported+=sent;errors+=Number(failed);lost+=expired+dropped;
            });
          if(!handle)throw Error('worker unavailable');
          await new Promise(resolve=>setTimeout(resolve,2000));
          handle.stop();source.stop();await context.close();
          await new Promise(resolve=>setTimeout(resolve,550));
          const result={packets,reported,lost,errors,aborted};
          if(reported<80||reported>packets||lost||errors||!aborted)throw Error(JSON.stringify(result));
          return result;
        }''', source.read_text()))
        await browser.close()


if __name__ == '__main__':
    asyncio.run(main())
