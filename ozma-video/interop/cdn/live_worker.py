# SPDX-License-Identifier: AGPL-3.0-only
"""Bounded synthetic worker. The session owner passes its grant on stdin."""
import hashlib
import json
import subprocess
import sys
import time
from pathlib import Path

import av
from av.video.reformatter import Interpolation
import origin
from stream_encode import encode_stream


def run(path, pkg, clip, count, codecs, grant):
    if not 16 <= count <= 120 or not codecs or not set(codecs)<=set(origin.CODECS):
        raise ValueError('stream limits')
    db=origin.connect(path)
    deadline=time.monotonic()+45
    report={'ticks':[], 'roots':[], 'sourceBytes':0, 'rawSpoolBytes':0}
    start=time.monotonic()
    def check():
        if time.monotonic()>=deadline:
            raise TimeoutError('encoding deadline')
        if not db.execute('''SELECT 1 FROM grants JOIN regional_access ON digest=grant_id
                 WHERE digest=? AND clip=? AND expires>?''',(grant,clip,time.time())).fetchone() or not all(
                origin.authorized_clip(db,f'/{clip}/{c}.mp4',grant,c) for c in codecs):
            raise PermissionError('worker grant')

    def frames(proc):
        canvas=bytearray(1920*1080*4)
        report['tileBytes']=0
        for n in range(1,count+1):
            while True:
                check()
                row=db.execute('''SELECT body,checksum FROM objects JOIN source_hash USING(path)
                    WHERE clip=? AND path=?''',(clip,f'/{clip}/{n}.ovr')).fetchone()
                if row:
                    break
                time.sleep(.004)  # Wait only for a not-yet-published picture.
            data,checksum=row
            report['sourceBytes']+=len(data)
            if (report['sourceBytes']>24*1024*1024 or hashlib.sha256(data).digest()!=checksum or
                    int.from_bytes(data[:8],'big')!=n):
                raise ValueError('source verification')
            proc.stdin.write(len(data).to_bytes(4,'big'))
            proc.stdin.write(data);proc.stdin.flush()
            def read(length):
                data=proc.stdout.read(length)
                if len(data)!=length:
                    raise ValueError('truncated reconstruction')
                return data
            changed=int.from_bytes(read(4),'big')
            if changed>135 or (n==1 and changed!=135):
                raise ValueError('invalid tile count')
            ids=[int.from_bytes(read(4),'big') for _ in range(changed)]
            if len(set(ids))!=changed or any(i>=135 for i in ids):
                raise ValueError('invalid tile index')
            for i in ids:
                x,y=i%15*128,i//15*128
                height=min(128,1080-y)
                tile=read(height*512)
                report['tileBytes']+=len(tile)
                for row in range(height):
                    offset=((y+row)*1920+x)*4
                    canvas[offset:offset+512]=tile[row*512:(row+1)*512]
            rgba=bytes(canvas)
            check()
            tick=int.from_bytes(data[48:56],'big')
            report['ticks'].append(tick);report['roots'].append(data[8:40].hex())
            if n==1:
                report['firstDigest']=hashlib.sha256(rgba).hexdigest()
                report['firstReconstructionMs']=round((time.monotonic()-start)*1000,2)
            # Independent quality reference for the qualification harness only.
            f=av.VideoFrame(1920,1080,'rgba');f.planes[0].update(rgba)
            ref=f.reformat(640,360,'yuv420p',interpolation=Interpolation.AREA)
            for plane in ref.planes:
                for y in range(plane.height):
                    sys.stdout.buffer.write(memoryview(plane)[y*plane.line_size:y*plane.line_size+plane.width])
            yield tick,rgba
        proc.stdin.close()
        if proc.wait(timeout=5):
            raise RuntimeError('decoder exit')

    try:
        check()
        with subprocess.Popen(['node',Path(__file__).with_name('stream_reconstruct.mjs'),pkg],
                              stdin=subprocess.PIPE,stdout=subprocess.PIPE) as proc:
            try:
                outputs=encode_stream(frames(proc),codecs,check)
            finally:
                if proc.poll() is None:
                    proc.kill()
        check()
        if set(outputs)!=set(codecs) or len(report['ticks'])!=count:
            raise ValueError('incomplete variants')
        report['workerMs']=round((time.monotonic()-start)*1000,2)
        for c in codecs:
            data=outputs[c]
            if not 0<len(data)<=origin.VARIANT_LIMIT:
                raise ValueError('output budget')
            sys.stdout.buffer.write(len(data).to_bytes(4,'big'));sys.stdout.buffer.write(data)
        sys.stdout.buffer.write(json.dumps(report).encode())
    finally:
        db.close()


if __name__=='__main__':
    run(sys.argv[1],sys.argv[2],int(sys.argv[3]),int(sys.argv[4]),sys.argv[5:],bytes.fromhex(input()))
