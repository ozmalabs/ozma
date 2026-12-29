# SPDX-License-Identifier: AGPL-3.0-only
"""Exercise actual loopback requests through an independent rebroadcast process."""
import hashlib
import http.client
import json
import subprocess
import tempfile
import unittest
from contextlib import contextmanager
from pathlib import Path
from unittest.mock import patch

import origin
from test_cdn import serving, CMD


@contextmanager
def relayed(path):
    with serving(path) as upstream:
        with subprocess.Popen([*CMD, 'relay', str(upstream)], stdout=subprocess.PIPE) as proc:
            try:
                yield int(proc.stdout.readline())
            finally:
                proc.terminate()


class Rebroadcast(unittest.TestCase):
    def test_delivery(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'media.db'
            db = origin.connect(path)
            self.addCleanup(db.close)
            origin.initialize(db)
            subprocess.check_output([*CMD, 'record', path, '3', '1', '1000000'])
            a, b = [origin.issue(db, 1, 180, codecs=origin.CODECS) for _ in range(2)]
            source_only = origin.issue(db, 1, 180)
            avc_only = origin.issue(db, 1, 180, codecs=['avc'])
            results = {}

            def get(token, codec, mode=None, status=200):
                client = http.client.HTTPConnection('127.0.0.1', port, timeout=30)
                try:
                    client.request('GET', '/1/'+codec+'.mp4', headers={'Authorization': 'Bearer '+token})
                    res = client.getresponse()
                    body = res.read()
                    self.assertEqual((res.status, res.getheader('X-Representation')), (status, mode))
                    self.assertEqual(res.getheader('Cache-Control'), 'private, no-store')
                    if status != 200:
                        self.assertFalse(body)
                    return body
                finally:
                    client.close()

            with relayed(path) as port:
                get(avc_only, 'av1', status=401)
                for codec in origin.CODECS:
                    get(source_only, codec, status=401)
                    first = get(a, codec, 'computed')
                    self.assertEqual(get(b, codec, 'retained'), first)
                    pixels = subprocess.check_output(['ffmpeg','-v','error','-nostdin','-threads','1',
                        '-i','pipe:0','-threads','1','-pix_fmt','yuv420p','-f','rawvideo','pipe:1'],
                        input=first, timeout=10)
                    self.assertEqual(len(pixels), 50*160*90*3//2)
                    results[codec] = dict(bytes=len(first), decoded=50, sha256=hashlib.sha256(first).hexdigest())
                origin.revoke(db, a)
                get(a, 'avc', status=401)
                get(avc_only, 'hevc', status=401)
            with relayed(path) as port:
                for codec in origin.CODECS:
                    self.assertEqual(hashlib.sha256(get(b, codec, 'retained')).hexdigest(), results[codec]['sha256'])
                with db:
                    db.execute("UPDATE variants SET body=x'00' WHERE codec='avc'")
                get(b, 'avc', 'computed')
                with db:
                    db.execute('DELETE FROM variants')
                def withdrawn(*_):
                    origin.revoke(db, b)
                    return b'not deliverable'
                with patch('derivatives.derive', withdrawn):
                    self.assertIsNone(origin.encoded(db, '/1/avc.mp4', origin.digest(b), 'avc'))
                self.assertEqual(db.execute('SELECT count(*) FROM variants').fetchone()[0], 0)
                get(avc_only, 'avc', 'computed')
                origin.archive(db, {'next': b'placeholder'}, 1, 1000000)
                self.assertEqual(db.execute('SELECT count(*) FROM variants').fetchone()[0], 0)
                get(avc_only, 'avc', status=401)
            print(json.dumps(results))


if __name__ == '__main__':
    unittest.main()
