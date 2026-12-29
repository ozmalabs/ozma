#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Offline release preflight for the actual locally packed endpoint."""
import hashlib
import json
from pathlib import Path, PurePosixPath
import subprocess
import tarfile
import tempfile


def verify(archive):
    package = Path(__file__).resolve().parent
    source = json.loads((package/'package.json').read_text())
    hashes = {}
    total = 0
    with tarfile.open(archive, 'r:gz') as tar:
        for member in tar:
            name = PurePosixPath(member.name)
            if (not member.isfile() or name.parts[:1] != ('package',) or '..' in name.parts
                    or len(name.parts)<2 or str(name)!=member.name):
                raise ValueError(f'unexpected archive entry: {name}')
            key = str(name.relative_to('package'))
            total += member.size
            if key in hashes or total>32*1024*1024:
                raise ValueError('duplicate or oversized archive')
            data = tar.extractfile(member).read()
            if key=='package.json':
                if json.loads(data)!=source:
                    raise ValueError('package metadata drift')
            elif key.endswith('.wasm'):
                if not data.startswith(b'\0asm\x01\0\0\0'):
                    raise ValueError('invalid WASM header')
            elif len(name.parts)==2 and key.endswith('.js'):
                if data!=(package/key).read_bytes():
                    raise ValueError(f'stale module: {key}')
            hashes[key] = hashlib.sha256(data).hexdigest()
    missing = {'package.json','COPYING','core/ozma_video_wasm_bg.wasm','session/ozma_web_bg.wasm',
               *(f for f in source['files'] if f.endswith(('.js','.md')))} - hashes.keys()
    if missing:
        raise ValueError(f'missing entries: {missing}')
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(['npm','install','--offline','--ignore-scripts','--no-fund','--no-audit',
                        str(archive.resolve())],cwd=tmp,check=True,stdout=subprocess.DEVNULL,timeout=45)
        subprocess.run(['node','--input-type=module','-e', '''
          import * as api from '@ozmalabs/ozmavideo';
          import * as session from '@ozmalabs/ozmavideo/session';
          import {readFile} from 'node:fs/promises';
          for (const key of ['endpoint','regionalLink','incrementalCatalogue','publicationCatalogue',
            'durableRecording','residentCompositor','batchDispatcher','catchupReceiver'])
            if(typeof api[key]!=='function')throw Error(key);
          for(const key of ['captureLedger','continuousCapture','connectOzmaSession'])
            if(typeof session[key]!=='function')throw Error(key);
          const dir='node_modules/@ozmalabs/ozmavideo/';
          const core=await readFile(dir+'core/ozma_video_wasm_bg.wasm');
          await api.initialize({module_or_path:core});
          await WebAssembly.compile(await readFile(dir+'session/ozma_web_bg.wasm'));
          const d=new api.Reconstruction(1,1);
          try{d.seed(1n,Uint8Array.of(5,6,7,255));if(String(d.pixels())!=='5,6,7,255')throw Error('pixels');}
          finally{d.free();}
        '''],cwd=tmp,check=True,timeout=20)
    return dict(name=source['name'],version=source['version'],sha256=hashlib.sha256(archive.read_bytes()).hexdigest(),
                bytes=archive.stat().st_size,unpackedBytes=total,files=hashes,offlineInstall=True)


if __name__=='__main__':
    archive, = (Path(__file__).resolve().parent/'dist').glob('*.tgz')
    print(json.dumps(verify(archive),indent=2,sort_keys=True))
