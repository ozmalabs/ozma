# SPDX-License-Identifier: AGPL-3.0-only
"""Single-host synthetic recording and loopback playback fixture."""
import hashlib
import secrets
import sqlite3
import subprocess
import sys
import tempfile
import time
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
    ''')


def digest(token):
    return hashlib.sha256(token.encode()).digest()


def issue(db, clip, seconds):
    token = secrets.token_urlsafe(32)
    with db:
        db.execute('INSERT INTO grants VALUES(?,?,?)',
                   (digest(token), clip, time.time() + seconds))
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


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        values = self.headers.get_all('Authorization', [])
        row = None
        if len(values) == 1 and values[0].startswith('Bearer '):
            db = connect(self.server.file)
            try:
                row = db.execute('''SELECT body FROM objects JOIN grants USING(clip)
                                    WHERE path=? AND digest=? AND expires>?''',
                                 (self.path, digest(values[0][7:]), time.time())).fetchone()
            finally:
                db.close()
        self.send_response(200 if row else 401)
        self.send_header('Cache-Control', 'private, no-store')
        if row:
            mime = {'.mpd': 'application/dash+xml', '.m3u8': 'application/vnd.apple.mpegurl',
                    '.mp4': 'video/mp4', '.m4s': 'video/iso.segment'}
            self.send_header('Content-Type', mime[Path(self.path).suffix])
        else:
            self.send_header('WWW-Authenticate', 'Bearer')
        self.send_header('Content-Length', str(len(row[0]) if row else 0))
        self.end_headers()
        if row:
            self.wfile.write(row[0])


if __name__ == '__main__':
    action, path, *args = sys.argv[1:]
    if action == 'record':
        record(Path(path), *map(int, args))
    elif action == 'serve':
        with ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server:
            server.file = path
            print(server.server_port, flush=True)
            server.serve_forever()
