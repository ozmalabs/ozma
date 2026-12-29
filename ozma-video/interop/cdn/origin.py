# SPDX-License-Identifier: AGPL-3.0-only
"""Single-host synthetic recording and loopback playback fixture."""
import hashlib
import json
import http.client
import secrets
import sqlite3
import subprocess
import sys
import tempfile
import time
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


def connect(file):
    db = sqlite3.connect(file)
    db.execute('PRAGMA foreign_keys=ON')
    return db


def initialize(db):
    db.executescript('''
        CREATE TABLE clips(id INTEGER PRIMARY KEY AUTOINCREMENT, size INTEGER NOT NULL);
        CREATE TABLE objects(clip INTEGER REFERENCES clips ON DELETE CASCADE,
                             path TEXT PRIMARY KEY, body BLOB NOT NULL);
        CREATE TABLE grants(digest BLOB PRIMARY KEY, clip INTEGER REFERENCES clips
                            ON DELETE CASCADE, expires REAL NOT NULL);
        CREATE TABLE transforms(grant_id BLOB PRIMARY KEY REFERENCES grants ON DELETE CASCADE);
        CREATE TABLE compact(clip INTEGER PRIMARY KEY REFERENCES clips ON DELETE CASCADE,
                             body BLOB NOT NULL, checksum BLOB NOT NULL);
        CREATE TABLE variants(clip INTEGER REFERENCES clips ON DELETE CASCADE,
            codec TEXT NOT NULL, body BLOB NOT NULL, checksum BLOB NOT NULL,
            PRIMARY KEY(clip,codec));
        CREATE TABLE variant_access(grant_id BLOB REFERENCES grants ON DELETE CASCADE,
            codec TEXT NOT NULL, PRIMARY KEY(grant_id,codec));
        CREATE TABLE source_hash(path TEXT PRIMARY KEY REFERENCES objects ON DELETE CASCADE,
            checksum BLOB NOT NULL);
        CREATE TABLE regional_access(grant_id BLOB PRIMARY KEY REFERENCES grants ON DELETE CASCADE);
        CREATE TABLE manifests(clip INTEGER PRIMARY KEY REFERENCES clips ON DELETE CASCADE,
                               publication TEXT NOT NULL, observations TEXT NOT NULL);
    ''')


def digest(token):
    return hashlib.sha256(token.encode()).digest()


CODECS = ('avc', 'hevc', 'av1')
VARIANT_LIMIT = 256 * 1024


def issue(db, clip, seconds, *, allow_compact=False, codecs=(), regional=False):
    if any(codec not in CODECS for codec in codecs):
        raise ValueError('unsupported profile')
    token = secrets.token_urlsafe(32)
    with db:
        db.execute('INSERT INTO grants VALUES(?,?,?)',
                   (digest(token), clip, time.time() + seconds))
        if allow_compact:
            db.execute('INSERT INTO transforms VALUES(?)', (digest(token),))
        if regional:
            db.execute('INSERT INTO regional_access VALUES(?)', (digest(token),))
        db.executemany('INSERT INTO variant_access VALUES(?,?)',
                       [(digest(token), c) for c in codecs])
    return token


def revoke(db, token):
    with db:
        db.execute('DELETE FROM grants WHERE digest=?', (digest(token),))


def archive(db, files, count, budget):
    size = sum(map(len, files.values()))
    if size > budget or count < 1:
        raise ValueError('recording exceeds capacity')
    with db:
        clip = db.execute('INSERT INTO clips(size) VALUES(?)', (size,)).lastrowid
        db.executemany('INSERT INTO objects VALUES(?,?,?)',
                       [(clip, f'/{clip}/{name}', body) for name, body in files.items()])
        db.executemany('INSERT INTO source_hash VALUES(?,?)',
                       [(f'/{clip}/{name}', hashlib.sha256(body).digest()) for name,body in files.items()])
        while True:
            n, used, oldest = db.execute('SELECT count(*),sum(size),min(id) FROM clips').fetchone()
            if n <= count and used <= budget:
                return clip
            db.execute('DELETE FROM clips WHERE id=?', (oldest,))


def record(file, seed, count, budget):
    with tempfile.TemporaryDirectory(dir=file.parent) as tmp:
        work = Path(tmp)
        # Keep the source only until we have an independent decoded reference.
        subprocess.run(['ffmpeg', '-v', 'error', '-f', 'lavfi', '-i',
                        f'testsrc2=size=320x180:rate=25:duration=2,hue=h={seed * 45}',
                        '-c:v', 'libx264', '-threads', '1', '-g', '25', '-bf', '0',
                        '-sc_threshold', '0', 'source.mp4'], cwd=work, check=True)
        pixels = subprocess.check_output(['ffmpeg', '-v', 'error', '-i', 'source.mp4',
                                          '-pix_fmt', 'yuv420p', '-f', 'rawvideo', '-'], cwd=work)
        subprocess.run(['ffmpeg', '-v', 'error', '-i', 'source.mp4', '-c', 'copy',
                        '-f', 'dash', '-seg_duration', '1', '-hls_playlist', '1',
                        '-init_seg_name', 'init.mp4', '-media_seg_name', 'part$Number$.m4s',
                        'video.mpd'], cwd=work, check=True)
        names = ('video.mpd', 'media_0.m3u8', 'init.mp4', 'part1.m4s', 'part2.m4s')
        files = {name: (work / name).read_bytes() for name in names}
        clip = archive(connect(file), files, count, budget)
        print(clip, hashlib.sha256(pixels).hexdigest())


def compact(db, path, grant):
    # Only the fixture's immutable, fixed-duration clips are accepted. One
    # derivative per clip, independently bounded by the clip-count policy.
    def authorized():
        return db.execute('''SELECT clip FROM grants JOIN transforms ON digest=grant_id
            WHERE digest=? AND expires>? AND '/'||clip||'/compact.yuv'=?''',
            (grant, time.time(), path)).fetchone()
    clip = authorized()
    if not clip:
        return None
    if not compact_slot.acquire(blocking=False):
        return False
    try:
        row = db.execute('SELECT body,checksum FROM compact WHERE clip=?', clip).fetchone()
        if row and hashlib.sha256(row[0]).digest() == row[1]:
            return (row[0], 'retained') if authorized() else None
        parts = [db.execute('SELECT body FROM objects WHERE clip=? AND path=?',
                 (clip[0], f'/{clip[0]}/{name}')).fetchone()
                 for name in ('init.mp4','part1.m4s','part2.m4s')]
        if not all(parts) or not authorized():
            return None
        try:
            body = subprocess.check_output(['ffmpeg','-v','error','-nostdin','-threads','1',
                '-protocol_whitelist','pipe','-f','mov','-i','pipe:0','-vf','scale=160:90:flags=area',
                '-frames:v','50','-threads','1','-pix_fmt','yuv420p','-f','rawvideo','pipe:1'],
                input=b''.join(p[0] for p in parts), timeout=5)
        except (subprocess.SubprocessError, OSError):
            return False
        if len(body)!=50*160*90*3//2:
            return False
        with db:
            db.execute('BEGIN IMMEDIATE')
            if not authorized():
                return None
            db.execute('INSERT OR REPLACE INTO compact VALUES(?,?,?)',
                       (clip[0],body,hashlib.sha256(body).digest()))
        return (body,'computed') if authorized() else None
    finally:
        compact_slot.release()


compact_slot=threading.BoundedSemaphore(1)


def authorized_clip(db, path, grant, codec):
    return db.execute('''SELECT clip FROM grants JOIN variant_access ON digest=grant_id
        WHERE digest=? AND expires>? AND codec=? AND '/'||clip||'/'||codec||'.mp4'=?''',
        (grant, time.time(), codec, path)).fetchone()


def catalogue(db, path, grant):
    # Retained profiles only. No compute or capability query on this path.
    rows=db.execute('''SELECT publication, observations, v.codec, length(body), checksum
        FROM grants g JOIN variant_access a ON g.digest=a.grant_id
        JOIN manifests m ON g.clip=m.clip JOIN variants v ON v.clip=m.clip AND v.codec=a.codec
        WHERE g.digest=? AND g.expires>? AND '/'||g.clip||'/catalogue.json'=? ORDER BY v.codec''',
        (grant,time.time(),path)).fetchall()
    if not rows:
        return None
    data={'publication':rows[0][0], 'observations':json.loads(rows[0][1]),
          'variants':{codec:{'bytes':size,'sha256':digest_value.hex(),
                             'psnrDb':json.loads(meta)['psnrDb'][codec]}
                      for _,meta,codec,size,digest_value in rows}}
    del data['observations']['psnrDb']
    return (json.dumps(data).encode(),'retained')


def encoded(db, path, grant, codec):
    from derivatives import derive
    clip = authorized_clip(db, path, grant, codec)
    if not clip:
        return None
    key = (clip[0], codec)

    def cached():
        row = db.execute('SELECT body,checksum FROM variants WHERE clip=? AND codec=?', key).fetchone()
        if row and hashlib.sha256(row[0]).digest() == row[1]:
            return (row[0], 'retained') if authorized_clip(db, path, grant, codec) else None

    ready = cached()
    if ready:
        return ready
    if not compact_slot.acquire(blocking=False):
        return False
    try:
        ready = cached()
        if ready:
            return ready
        parts = []
        for name in ('init.mp4','part1.m4s','part2.m4s'):
            row = db.execute('''SELECT body,checksum FROM objects JOIN source_hash USING(path)
                                WHERE clip=? AND path=?''', (clip[0], f'/{clip[0]}/{name}')).fetchone()
            if not row or hashlib.sha256(row[0]).digest() != row[1]:
                return False
            parts.append(row[0])
        if not authorized_clip(db, path, grant, codec):
            return None
        try:
            body = derive(parts, codec)
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError):
            return False
        if not 0 < len(body) <= VARIANT_LIMIT:
            return False
        with db:
            db.execute('BEGIN IMMEDIATE')
            if not authorized_clip(db, path, grant, codec):
                return None
            db.execute('INSERT OR REPLACE INTO variants VALUES(?,?,?,?)',
                       (*key, body, hashlib.sha256(body).digest()))
        return (body, 'computed') if authorized_clip(db, path, grant, codec) else None
    finally:
        compact_slot.release()


class Relay(BaseHTTPRequestHandler):
    """Independent loopback edge; no authority or stored objects of its own."""
    def log_message(self, *args):
        pass

    def do_GET(self):
        values = self.headers.get_all('Authorization', [])
        if len(values)!=1 or not values[0].startswith('Bearer ') or not self.path.startswith('/'):
            self.send_error(401)
            return
        client = http.client.HTTPConnection('127.0.0.1', self.server.origin, timeout=20)
        try:
            client.request('GET', self.path, headers={'Authorization': values[0]})
            response=client.getresponse()
            limit=9*1024*1024 if self.path.endswith('.ovr') else VARIANT_LIMIT
            body=response.read(limit+1)
            if len(body)>limit:
                self.send_error(502)
                return
            self.send_response(response.status)
            for name in ('Content-Type','Cache-Control','X-Representation','WWW-Authenticate'):
                if response.getheader(name):
                    self.send_header(name,response.getheader(name))
            self.send_header('Content-Length',str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        finally:
            client.close()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        values = self.headers.get_all('Authorization', [])
        row = None
        if len(values) == 1 and values[0].startswith('Bearer '):
            db = connect(self.server.file)
            try:
                if self.path.endswith('/catalogue.json'):
                    row=catalogue(db,self.path,digest(values[0][7:]))
                elif self.path.endswith('/compact.yuv'):
                    row=compact(db,self.path,digest(values[0][7:]))
                elif self.path.endswith(tuple('/'+c+'.mp4' for c in CODECS)):
                    row=encoded(db,self.path,digest(values[0][7:]),Path(self.path).stem)
                elif self.path.endswith('.ovr'):
                    found=db.execute('''SELECT body,checksum FROM objects JOIN source_hash USING(path)
                            JOIN grants USING(clip) JOIN regional_access ON digest=grant_id
                            WHERE path=? AND digest=? AND expires>?''',
                            (self.path,digest(values[0][7:]),time.time())).fetchone()
                    if found and hashlib.sha256(found[0]).digest()==found[1]:
                        row=(found[0],'retained')
                else:
                    row = db.execute('''SELECT body FROM objects JOIN grants USING(clip)
                                    WHERE path=? AND digest=? AND expires>?''',
                                 (self.path, digest(values[0][7:]), time.time())).fetchone()
            finally:
                db.close()
        self.send_response(200 if row else 503 if row is False else 401)
        self.send_header('Cache-Control', 'private, no-store')
        if row:
            mime = {'.json':'application/json','.ovr':'application/octet-stream','.mpd': 'application/dash+xml', '.m3u8': 'application/vnd.apple.mpegurl',
                    '.mp4': 'video/mp4', '.m4s': 'video/iso.segment','.yuv':'application/octet-stream'}
            self.send_header('Content-Type', mime[Path(self.path).suffix])
            if len(row)>1:
                self.send_header('X-Representation',row[1])
        elif row is None:
            self.send_header('WWW-Authenticate', 'Bearer')
        self.send_header('Content-Length', str(len(row[0]) if row else 0))
        self.end_headers()
        if row:
            self.wfile.write(row[0])


if __name__ == '__main__':
    action, path, *args = sys.argv[1:]
    if action == 'record':
        record(Path(path), *map(int, args))
    elif action == 'relay':
        with ThreadingHTTPServer(('127.0.0.1', 0), Relay) as server:
            server.origin=int(path)
            print(server.server_port, flush=True)
            server.serve_forever()
    elif action == 'serve':
        with ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server:
            server.file = path
            print(server.server_port, flush=True)
            server.serve_forever()
