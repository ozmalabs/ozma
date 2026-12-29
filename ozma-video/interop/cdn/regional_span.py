# SPDX-License-Identifier: AGPL-3.0-only
"""Local qualification: one verified reconstruction, several retained MP4s."""
from concurrent.futures import ThreadPoolExecutor
import hashlib
import http.client
import math
import json
import os
from fractions import Fraction
import subprocess
import tempfile
import time
from pathlib import Path

import origin
from dispatch_plan import plan


def mse_yuv(decoded, reference):
    try:
        import numpy as np
    except ImportError:
        return sum((a-b)**2 for a,b in zip(decoded,reference))/len(decoded)
    # Bound scratch allocations to one picture even during extended trials.
    size=640*360*3//2
    total=0
    for pos in range(0,len(decoded),size):
        a=np.frombuffer(decoded,dtype=np.uint8,count=size,offset=pos)
        b=np.frombuffer(reference,dtype=np.uint8,count=size,offset=pos)
        total+=int(np.square(np.subtract(a,b,dtype=np.int32)).sum(dtype=np.int64))
    return total/len(decoded)


def streamed(path, pkg, clip, token, count, codecs):
    command=[os.environ['OV_PYAV'],'-B',Path(__file__).with_name('live_worker.py'),path,pkg,
             str(clip),str(count),*codecs]
    result=subprocess.check_output(command,input=(origin.digest(token).hex()+'\n').encode(),timeout=55)
    pos=count*640*360*3//2
    reference=result[:pos]
    bodies={}
    for c in codecs:
        length=int.from_bytes(result[pos:pos+4],'big');pos+=4
        if not 0<length<=origin.VARIANT_LIMIT:
            raise ValueError('worker output')
        bodies[c]=result[pos:pos+length];pos+=length
    report=json.loads(result[pos:])
    if len(report['ticks'])!=count or len(report['roots'])!=count:
        raise ValueError('worker positions')
    return report,reference,bodies


def transform(path, pkg, port, clip, token, count):
    from regional_encode import encode
    from test_derivatives import decode
    streaming=bool(os.getenv('OV_PYAV'))
    if not 16 <= count <= (120 if streaming else 60):
        raise ValueError('span length')
    db = origin.connect(path)
    try:
        def check():
            row = db.execute('''SELECT 1 FROM grants JOIN regional_access ON digest=grant_id
                WHERE digest=? AND clip=? AND expires>?''', (origin.digest(token), clip, time.time())).fetchone()
            if not row or not all(origin.authorized_clip(db, f'/{clip}/{c}.mp4', origin.digest(token), c)
                                  for c in origin.CODECS):
                raise PermissionError('transformation withdrawn')

        check()
        start = time.monotonic()
        with tempfile.TemporaryDirectory(dir=path.parent) as tmp:
            ticks, roots = [], []
            total = 0
            for i in range(1, 1 if streaming else count+1):
                check()
                data, checksum = db.execute('''SELECT body,checksum FROM objects JOIN source_hash USING(path)
                    WHERE clip=? AND path=?''', (clip, f'/{clip}/{i}.ovr')).fetchone()
                total += len(data)
                if total > 16*1024*1024 or hashlib.sha256(data).digest() != checksum:
                    raise ValueError('invalid source')
                (Path(tmp)/f'{i}.ovr').write_bytes(data)
                ticks.append(int.from_bytes(data[48:56], 'big'))
                roots.append(data[8:40].hex())
            raw = Path(tmp)/'span.rgba'
            size = 1920*1080*4
            requested=origin.CODECS
            stats={'rawSpoolBytes':size*count}
            if streaming:
                adaptive=os.getenv('OV_JOINT_PLAN')=='1'
                viewers=[dict(authorized=True,compatible=allowed,bytes=262144) for allowed in
                         ([['avc'],['avc','av1'],['av1','hevc']] if adaptive else [[c] for c in origin.CODECS])]
                costs={c:(us*count,bytes_) for c,us,bytes_ in [('avc',3000,220000),('hevc',6000,180000),('av1',8000,125000)]}
                choice=plan(viewers,costs,compute_us=20000*count,storage=600000,egress=620000,slots=2 if adaptive else 3)
                if choice is None:
                    raise ValueError('no admissible batch')
                requested=choice['encoders']
                stats,reference,bodies=streamed(path,pkg,clip,token,count,requested)
                stats['plan']=choice
                ticks,roots,total,first_digest=(stats.pop(k) for k in ('ticks','roots','sourceBytes','firstDigest'))
            else:
                with raw.open('wb') as out:
                    subprocess.run(['node', Path(__file__).with_name('reconstruct.mjs'), pkg, tmp, str(count)],
                                   stdout=out, timeout=20, check=True)
                if raw.stat().st_size != count*size:
                    raise ValueError('truncated reconstruction')
                reference=subprocess.check_output(['ffmpeg','-v','error','-nostdin','-filter_threads','1','-threads','1',
                    '-f','rawvideo','-pixel_format','rgba','-video_size','1920x1080','-i',raw,
                    '-vf','scale=640:360:flags=area','-threads','1','-pix_fmt','yuv420p','-f','rawvideo','-'],timeout=10)
                with raw.open('rb') as src:
                    first_digest=hashlib.sha256(src.read(size)).hexdigest()
            def frames():
                with raw.open('rb') as src:
                    for _ in range(count):
                        check()
                        yield src.read(size)
            outputs,quality = {},{}
            for codec in requested:
                check()
                body = bodies[codec] if streaming else encode(frames(), codec, count, ticks=ticks)
                if not 0 < len(body) <= origin.VARIANT_LIMIT:
                    raise ValueError('variant size')
                decoded = decode(body)
                probe=json.loads(subprocess.check_output(['ffprobe','-v','error','-threads','1',
                    '-show_entries','stream=time_base,width,height,codec_name:frame=pts','-of','json','pipe:0'],
                    input=body,timeout=10))
                stream,=probe['streams']
                pts=[f['pts'] for f in probe['frames']]
                if (stream['width']!=640 or stream['height']!=360 or
                    stream['codec_name']!=('h264' if codec=='avc' else codec) or
                    [p*Fraction(stream['time_base'])*60 for p in pts]!=[t-ticks[0] for t in ticks]):
                    raise ValueError(f'{codec} timing mismatch: {pts}, {stream}')
                if len(decoded) != count*640*360*3//2 or len(decoded)!=len(reference):
                    raise ValueError('wrong decode length')
                mse=mse_yuv(decoded,reference)
                quality[codec]=round(10*math.log10(255**2/max(mse,1e-12)),2)
                if quality[codec]<30:
                    raise ValueError('quality floor')
                outputs[codec] = (body, hashlib.sha256(body).digest())
            if streaming:
                stats['actualStorageBytes']=sum(len(b) for b,_ in outputs.values())
                stats['actualEgressBytes']=sum(len(outputs[c][0]) for c in choice['routes'])
                if stats['actualStorageBytes']>600000 or stats['actualEgressBytes']>620000:
                    raise ValueError('actual payload exceeds admission')
            with db:
                db.execute('BEGIN IMMEDIATE')
                check()
                db.executemany('INSERT INTO variants VALUES(?,?,?,?)',
                               [(clip,c,*pair) for c,pair in outputs.items()])
                observations={'epoch':1,'observation':'mirror','timebase':60,'ticks':ticks,'roots':roots,
                              'width':640,'height':360,'contract':'approximate'}
                db.execute('INSERT INTO manifests VALUES(?,?,?)',(clip,'desktop',json.dumps(dict(observations,psnrDb=quality))))
        # Independent read grants; neither viewer receives the source grant.
        first,second = [origin.issue(db,clip,60,codecs=requested) for _ in range(2)]
        def get(pair):
            viewer,codec = pair
            conn = http.client.HTTPConnection('127.0.0.1',port,timeout=10)
            try:
                conn.request('GET',f'/{clip}/{codec}.mp4',headers={'Authorization':'Bearer '+viewer})
                r=conn.getresponse();data=r.read()
                if r.status==401 and not data:
                    return False
                if r.status!=200 or r.getheader('X-Representation')!='retained' or data!=outputs[codec][0]:
                    raise ValueError('fanout mismatch')
                return True
            finally:
                conn.close()
        try:
            if streaming:
                grants=[]
                try:
                    for c in choice['routes']:
                        grants.append((origin.issue(db,clip,60,codecs=[c]),c))
                    with ThreadPoolExecutor(len(grants)) as pool:
                        stats['plannedDeliveries']=sum(pool.map(get,grants))
                    if stats['plannedDeliveries']!=len(grants):
                        raise ValueError('planned dispatch failed')
                finally:
                    for grant,_ in grants:
                        origin.revoke(db,grant)
            limited=origin.issue(db,clip,60,codecs=['avc'])
            try:
                conn=http.client.HTTPConnection('127.0.0.1',port,timeout=5)
                try:
                    conn.request('GET',f'/{clip}/catalogue.json',headers={'Authorization':'Bearer '+limited})
                    info=json.loads(conn.getresponse().read())
                    if (info['publication']!='desktop' or info['observations']!=observations or
                        list(info['variants'])!=['avc'] or info['variants']['avc']['sha256']!=outputs['avc'][1].hex()):
                        raise ValueError('scoped catalogue mismatch')
                finally:
                    conn.close()
            finally:
                origin.revoke(db,limited)
            with ThreadPoolExecutor(2) as pool:
                hits=sum(pool.map(get,[(v,c) for c in outputs for v in (first,second)]))
            origin.revoke(db,first)
            if hits!=2*len(outputs) or get((first,'avc')) or not get((second,'avc')):
                raise ValueError('independent withdrawal')
        finally:
            origin.revoke(db,first);origin.revoke(db,second)
        return {**stats,'ticks':ticks,'verifiedTimestamps':count*len(outputs),'roots':roots,'firstDigest':first_digest,'psnrDb':quality,'sourceBytes':total,'decodedPerCodec':count,'hits':hits,
                'elapsedMs':round(1000*(time.monotonic()-start)),
                'variants':{c:{'bytes':len(b),'sha256':h.hex()} for c,(b,h) in outputs.items()}}
    finally:
        db.close()
