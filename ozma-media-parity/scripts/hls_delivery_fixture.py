# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Fixed in-process HLS oracle. stdin only acknowledges completed read phases."""
import hashlib
import json
import os
import subprocess
import sys
import tempfile
from dataclasses import replace
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest.mock import patch
from urllib.parse import unquote

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import shadow_controller_capture as fixture
from controller.media_hls import package_hls_vod

SESSION = 'a' * 32
LIMIT = 16 * 1024**2


def capture(root):
    os.chdir(root)
    os.environ['HOME'] = os.environ['TMPDIR'] = str(root)
    tempfile.tempdir = str(root)
    storage = root / 'hls'
    storage.mkdir(mode=0o700)
    harness = fixture.ControllerHarness(
        root, root / 'index.sqlite', fixture.IdentityKeyPair.from_seed(fixture.SEED), 'hls',
    )
    os.environ['OZMA_MEDIA_HLS_ROOT'] = str(storage)
    source = root / 'synthetic.mp4'
    subprocess.run([
        'ffmpeg', '-nostdin', '-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=size=1280x720:rate=24',
        '-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000', '-t', '4',
        '-c:v', 'libx264', '-threads', '2', '-preset', 'ultrafast', '-c:a', 'aac', str(source),
    ], check=True, timeout=30)
    digest = hashlib.sha256(source.read_bytes()).hexdigest()
    now = datetime.now(timezone.utc).replace(microsecond=123456) - timedelta(seconds=2)
    index = harness.index
    index.sync(fixture.PROVIDER, fixture.SCOPE, [fixture._item('fx-a', 'Synthetic', '1001')],
               cursor='hls', completed=True, full_scan=True, checked_at=now)
    offer = fixture._offer('fx-a', '1001', observed_at=now)
    offer = replace(offer, verified_readiness_evidence=replace(
        offer.verified_readiness_evidence, content_sha256=digest,
        destination_path_sha256=hashlib.sha256(os.fsencode(source)).hexdigest(),
    ))
    grant = fixture._grant(offer, now=now, valid_until=now + timedelta(minutes=30))
    index.put_delivery_offer(offer)
    index.put_offer_grant(grant)
    expires = now + timedelta(hours=1)
    index.reserve_hls_session(SESSION, fixture.SCOPE, offer.offer_id, grant.grant_id,
                              storage / SESSION, at=now, expires_at=expires, reserved_bytes=LIMIT)
    package = package_hls_vod(
        source, expected_source_sha256=digest, source_revision=offer.source_revision,
        staging_root=storage, package_id=SESSION, maximum_variants=1, segment_seconds=2,
        maximum_output_bytes=LIMIT, minimum_free_bytes=LIMIT, timeout_seconds=60,
    )
    index.publish_hls_session(SESSION, total_bytes=package.total_bytes)
    variant = package.variants[0].name
    assets = ['master.m3u8', f'{variant}/index.m3u8'] + [
        str(path.relative_to(package.root)) for path in sorted(package.root.glob('*/*.ts'))
    ]
    assert len(assets) >= 4
    headers = harness.auth()['headers']

    def phase(name, instant, paths, expected):
        class Clock(datetime):
            @classmethod
            def now(cls, tz=None):
                return instant.astimezone(tz)

        cases = []
        with patch('controller.media_index.datetime', Clock), patch('controller.api.datetime', Clock):
            for path in paths:
                response = harness.client.get(f'/api/v1/media/hls/{SESSION}/{path}', headers=headers)
                assert response.status_code == expected, (name, path, response.status_code, response.content[:200])
                cases.append(dict(
                    asset=unquote(path), status=response.status_code,
                    detail=response.json()['detail'] if expected != 200 else None,
                    mime=response.headers.get('content-type'), cache=response.headers.get('cache-control'),
                    sniff=response.headers.get('x-content-type-options'), length=int(response.headers['content-length']),
                    digest=hashlib.sha256(response.content).hexdigest(),
                ))
        print(json.dumps(dict(root=str(root), phase=name, now=instant.isoformat(), cases=cases)), flush=True)
        if sys.stdin.readline() != 'next\n':
            raise SystemExit(1)

    phase('ready', now, assets, 200)
    # Existing decoys make an accidental permissive open observable.
    (package.root / 'private.txt').write_bytes(b'private')
    (storage / 'master.m3u8').write_bytes(b'outside package')
    (package.root / '99p').symlink_to(storage, target_is_directory=True)
    (storage / 'index.m3u8').write_bytes(b'outside variant')
    directory = package.root / variant
    (directory / 'segment_99999.ts').symlink_to(package.root / assets[2])
    (directory / 'segment_99998.ts').write_bytes(b'public')
    (directory / 'segment_99998.ts').chmod(0o644)
    (directory / 'segment_99997.ts').touch()
    phase('unsafe', now, ['private.txt', '%2e%2e/master.m3u8', '99p/index.m3u8',
                          f'{variant}/segment_99999.ts', f'{variant}/segment_99998.ts',
                          f'{variant}/segment_99997.ts', f'{variant}/segment_99996.ts'], 404)
    phase('grant-expired', grant.valid_until, assets, 404)
    phase('session-expired', expires, assets, 404)
    # Return to the live window; a new grant must not revive the pinned session.
    instant = now + timedelta(seconds=1)
    segment = max(assets[2:], key=lambda path: (package.root / path).stat().st_size)
    assert (package.root / segment).stat().st_size > 65536
    phase('interrupt', instant, [segment], 200)
    assert index.revoke_offer_grant(fixture.SCOPE, grant.grant_id, at=instant)
    index.put_offer_grant(fixture._grant(offer, now=now, grant_id='replacement'))
    print('revocation committed', flush=True)
    phase('revoked', instant, assets, 404)


if __name__ == '__main__':
    if len(sys.argv) != 1:
        raise SystemExit('no arguments accepted')
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix='ozma-hls-') as directory:
        capture(Path(directory).resolve())
