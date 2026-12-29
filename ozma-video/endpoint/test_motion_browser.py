"""Replay native QUIC worker output through the installed WASM temporal receiver."""
import asyncio
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from aiohttp import web
from playwright.async_api import async_playwright


async def main(path):
    archive, = (Path(__file__).resolve().parent/'dist').glob('*.tgz')
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(['npm','install','--offline','--ignore-scripts','--no-audit','--no-fund',str(archive)],cwd=tmp,check=True)
        async def home(_):
            return web.Response(text='<!doctype html>',content_type='text/html')
        async def sample(_):
            return web.Response(body=Path(path).read_bytes())
        app=web.Application()
        app.router.add_get('/',home)
        app.router.add_get('/sample',sample)
        app.router.add_static('/pkg',Path(tmp)/'node_modules/@ozmalabs/ozmavideo')
        runner=web.AppRunner(app)
        await runner.setup()
        try:
            await web.TCPSite(runner,'127.0.0.1',0).start()
            async with async_playwright() as pw:
                chrome=os.environ.get('OZMA_CHROMIUM')
                browser=await pw.chromium.launch(executable_path=chrome) if chrome else await pw.firefox.launch()
                page=await browser.new_page()
                await page.goto(f'http://127.0.0.1:{runner.addresses[0][1]}/')
                print(json.dumps(await page.evaluate('''async()=>{
                  const {initialize,TemporalReceiver}=await import('/pkg/index.js');
                  await initialize();
                  const receiver=new TemporalReceiver(64,64,1n,1n);
                  const data=await (await fetch('/sample')).arrayBuffer();
                  const view=new DataView(data);
                  let exact=0,delta=0,rejected=0;
                  try {
                    for(let offset=0;offset<data.byteLength;) {
                      const size=view.getUint32(offset);offset+=4;
                      const digest=new Uint8Array(data,offset,32);offset+=32;
                      const mode=view.getUint8(offset),bytes=new Uint8Array(data,offset+1,size-1);
                      offset+=size;
                      const seq=BigInt(exact+1);
                      let pixels;
                      if(mode===0) {receiver.seed(seq,bytes);pixels=bytes;}
                      else {
                        if(mode!==1)throw Error('unknown mode');
                        const invalid=bytes.slice();invalid[invalid.length-1]^=1;
                        try {receiver.apply(seq,invalid);} catch {rejected++;}
                        pixels=receiver.apply(seq,bytes);delta++;
                        try {receiver.apply(seq,bytes);} catch {rejected++;}
                      }
                      const actual=new Uint8Array(await crypto.subtle.digest('SHA-256',pixels));
                      if(!actual.every((v,i)=>v===digest[i]))throw Error('motion digest mismatch');
                      exact++;
                    }
                    if(exact!==33 || delta<1 || rejected!==2*delta)throw Error('missing checks');
                    return {exact,delta,rejected};
                  } finally {receiver.free();}
                }''')))
                await browser.close()
        finally:
            await runner.cleanup()


if __name__=='__main__':
    asyncio.run(main(sys.argv[1]))
