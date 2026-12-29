# SPDX-License-Identifier: AGPL-3.0-only
import hashlib
import http.client
import os
import subprocess
import sys
import tempfile
import time
import unittest
from contextlib import contextmanager
from pathlib import Path

import origin

HERE = Path(__file__).resolve().parent
CMD = [sys.executable, '-B', str(HERE / 'origin.py')]


@contextmanager
def serving(file):
    with subprocess.Popen([*CMD, 'serve', file], stdout=subprocess.PIPE) as proc:
        try:
            yield int(proc.stdout.readline())
        finally:
            proc.terminate()


class Delivery(unittest.TestCase):
    def test_computational_replay(self):
        with tempfile.TemporaryDirectory(dir=HERE) as tmp:
            path=Path(tmp)/'archive.db'
            db=origin.connect(path)
            self.addCleanup(db.close)
            origin.initialize(db)
            subprocess.check_output([*CMD,'record',path,'2','1','1000000'])
            a,b=[origin.issue(db,1,120,allow_compact=True) for _ in range(2)]
            plain=origin.issue(db,1,120)
            def get(port,token,status,mode=None):
                client=http.client.HTTPConnection('127.0.0.1',port,timeout=10)
                client.request('GET','/1/compact.yuv',headers={'Authorization':'Bearer '+token})
                r=client.getresponse();body=r.read();client.close()
                self.assertEqual((r.status,r.getheader('X-Representation')),(status,mode))
                if status!=200:self.assertFalse(body)
                return body
            with serving(path) as port:
                get(port,plain,401)
                pixels=get(port,a,200,'computed')
                self.assertEqual(len(pixels),1080000)
                self.assertEqual(get(port,b,200,'retained'),pixels)
                origin.revoke(db,a);get(port,a,401);get(port,plain,401)
            with serving(path) as port:
                self.assertEqual(get(port,b,200,'retained'),pixels)
                with db:db.execute("UPDATE compact SET body=x'00'")
                self.assertEqual(get(port,b,200,'computed'),pixels)
                origin.archive(db,{'other':b'x'},1,1000000)
                self.assertEqual(db.execute('SELECT COUNT(*) FROM compact').fetchone()[0],0)
                get(port,b,401)

    def check_objects(self, port, token, expected, allowed):
        for path, body in expected.items():
            client = http.client.HTTPConnection('127.0.0.1', port, timeout=5)
            headers = {} if token is None else {'Authorization': 'Bearer ' + token}
            client.request('GET', path, headers=headers)
            response = client.getresponse()
            self.assertEqual(response.status, 200 if allowed else 401, path)
            self.assertEqual(response.getheader('Cache-Control'), 'private, no-store')
            self.assertEqual(response.read(), body if allowed else b'')
            client.close()

    def decode(self, port, clip, reference, viewers):
        players = []
        try:
            for manifest, token in viewers:
                url = f'http://127.0.0.1:{port}/{clip}/{manifest}'
                players.append(subprocess.Popen([
                    'ffmpeg', '-v', 'error', '-nostdin', '-headers',
                    f'Authorization: Bearer {token}\r\n', '-i', url, '-threads', '1',
                    '-pix_fmt', 'yuv420p', '-f', 'rawvideo', '-'], stdout=subprocess.PIPE,
                    env={**os.environ, 'http_proxy': '', 'no_proxy': '127.0.0.1'}))
            for player in players:
                pixels, _ = player.communicate(timeout=15)
                self.assertEqual(player.returncode, 0)
                self.assertEqual(len(pixels), 50 * 320 * 180 * 3 // 2)
                self.assertEqual(hashlib.sha256(pixels).hexdigest(), reference)
        finally:
            for player in players:
                if player.poll() is None:
                    player.kill()
                    player.communicate()

    def test_restart(self):
        with tempfile.TemporaryDirectory(dir=HERE) as tmp:
            path = Path(tmp) / 'archive.db'
            db = origin.connect(path)
            self.addCleanup(db.close)
            origin.initialize(db)

            def record(seed, count=2, budget=1_000_000):
                result = subprocess.check_output([*CMD, 'record', path, str(seed),
                                                  str(count), str(budget)], text=True)
                clip, reference = result.split()
                return int(clip), reference

            def objects(clip):
                return dict(db.execute('SELECT path,body FROM objects WHERE clip=?', (clip,)))

            first, _ = record(1)
            old = objects(first)
            old_token = origin.issue(db, first, 120)
            second, _ = record(2)
            other = origin.issue(db, second, 120)
            with serving(path) as port:
                self.check_objects(port, old_token, old, True)
                clip, reference = record(3)
                self.assertFalse(objects(first))
                self.assertTrue(objects(second))
                self.check_objects(port, old_token, old, False)
                expected = objects(clip)
                self.assertEqual(len(expected), 5)
                a, b = [origin.issue(db, clip, 120) for _ in range(2)]
                for token in (None, 'invalid', other):
                    self.check_objects(port, token, expected, False)
                self.check_objects(port, a, expected, True)
                self.decode(port, clip, reference, [('media_0.m3u8', a), ('video.mpd', b)])
                short = origin.issue(db, clip, 1)
                self.check_objects(port, short, expected, True)
                time.sleep(1.05)
                self.check_objects(port, short, expected, False)
                origin.revoke(db, a)
                self.check_objects(port, a, expected, False)
                self.check_objects(port, b, expected, True)
            db.close()
            db = origin.connect(path)
            self.addCleanup(db.close)
            with serving(path) as port:
                for token in (short, a):
                    self.check_objects(port, token, expected, False)
                self.check_objects(port, b, expected, True)
                c = origin.issue(db, clip, 120)
                self.decode(port, clip, reference, [('media_0.m3u8', b), ('video.mpd', c)])
                size = sum(map(len, expected.values()))
                with self.assertRaises(ValueError):
                    origin.archive(db, {'x': b'12'}, 2, 1)
                self.assertEqual(objects(clip), expected)
                newest, repeat = record(3, count=10, budget=size + 1024)
                self.assertEqual(reference, repeat)
                self.assertEqual(db.execute('SELECT id FROM clips').fetchall(), [(newest,)])
                self.assertLessEqual(sum(map(len, objects(newest).values())), size + 1024)
                self.assertFalse(objects(clip))
                self.assertEqual(db.execute('SELECT count(*) FROM grants').fetchone()[0], 0)
                self.check_objects(port, b, expected, False)
                print(f'50 frames, {size} archived bytes, YUV SHA256 {reference}')
            db.close()


if __name__ == '__main__':
    unittest.main()
