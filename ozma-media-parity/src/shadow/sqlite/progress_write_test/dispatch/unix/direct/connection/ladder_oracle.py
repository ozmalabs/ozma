"""Follow the CPU controller's actual scoped links; export only raw playlists."""
from shadow_controller_capture import SCOPE


def exercise(client, runtime, index, ref, packages, item, body, headers):
    cases = []
    for prefix in ['', '/emby']:
        path = f'{prefix}/Items/{item}/PlaybackInfo'
        response = client.post(path, json=body, headers=headers)
        assert response.status_code == 200, response.status_code
        doc = response.json()
        play = doc.pop('PlaySessionId')
        source, = doc['MediaSources']
        master = source.pop('DirectStreamUrl')
        assert source.pop('Path') == source.pop('StreamUrl') == 'http://testserver' + master
        hls = runtime.hls_session_for_playback(play)
        base = f'/Videos/{item}/hls/{play}/{hls}/'
        ticket = master.split('api_key=')[1]
        assert master == f'{base}master.m3u8?PlaySessionId={play}&api_key={ticket}'
        root = packages / hls
        playlists = {}
        urls = [master]

        def playlist(url, name, children):
            r = client.get(prefix + url)
            assert r.status_code == 200 and r.headers['cache-control'] == 'private, no-store'
            raw = (root / name).read_bytes().decode('ascii')
            assert [s for s in raw.splitlines() if s and not s.startswith('#')] == children
            playlists[name] = raw
            links = [s for s in r.text.splitlines() if s and not s.startswith('#')]
            for child, link in zip(children, links, strict=True):
                asset = child if '/' in child else name.split('/')[0] + '/' + child
                assert link == f'{base}{asset}?api_key={ticket}&PlaySessionId={play}'
                urls.append(link)
                raw = raw.replace(child, link)
            assert raw.encode() == r.content
            return links

        variants = ['360p/index.m3u8', '240p/index.m3u8']
        for name, link in zip(variants, playlist(master, 'master.m3u8', variants), strict=True):
            children = [f'segment_{i:05}.ts' for i in range(3)]
            for file, target in zip(children, playlist(link, name, children), strict=True):
                r = client.get(prefix + target)
                assert r.status_code == 200 and r.content == (root / name.split('/')[0] / file).read_bytes()
        cases.append(dict(path=path, data=body, doc=doc, playlists=playlists))
        with ref:
            ref.execute("UPDATE media_offer_grants SET revoked_at=valid_from WHERE principal_scope=? AND grant_id='grant:fixture:fx-zero'", (SCOPE,))
        assert all(client.get(prefix + url).status_code == 404 for url in urls)
        stop = client.post(prefix+'/Sessions/Playing/Stopped', json=dict(ItemId=item, PlaySessionId=play), headers=headers)
        assert stop.status_code == 204 and not root.exists()
        assert runtime.hls_session_for_playback(play) is None and index.get_hls_session(hls, SCOPE) is None
        with ref:
            ref.execute("UPDATE media_offer_grants SET revoked_at=NULL WHERE principal_scope=? AND grant_id='grant:fixture:fx-zero'", (SCOPE,))
    return cases
