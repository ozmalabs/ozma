"""Local, offline component recognition. No code loading or operation grants."""

from hashlib import sha256
import json
from pathlib import Path

from fixture import COMPONENTS


HERE = Path(__file__).resolve().parent
PROFILES = {
    'message-list': ('rows-v1', ('/components/message-list.js', '/components/message-list.css')),
    'channel-controls': ('channel-buttons-v1', ('/components/channel-controls.css',)),
}


def digest(data):
    return 'sha256:' + sha256(data).hexdigest()


def definition(name, assets):
    contract, paths = PROFILES[name]
    return {'profile': name, 'contract': contract,
            'resources': {Path(path).suffix[1:]: digest(assets[path]) for path in paths}}


def key(record):
    return digest(json.dumps(record, sort_keys=True, separators=(',', ':')).encode())


def build():
    """Explicit review artifact generation. Never invoked during matching."""
    assets = {path: (HERE / path[1:]).read_bytes() for path in COMPONENTS}
    catalog = {}
    pins = {}
    for name in PROFILES:
        entry = definition(name, assets)
        pins[name] = key(entry)
        catalog[pins[name]] = entry
    site = json.loads((HERE / 'rust/package.json').read_text())
    return {'version': 1, 'site': {'identity': site['identity'],
                                   'binding': site['binding'], 'pins': pins}, 'catalog': catalog}


def match(manifest, site, resources):
    """Return evidence per component. Missing evidence always stays in the engine."""
    result = dict.fromkeys(PROFILES, 'engine')
    scope = manifest['site']
    if (manifest['version'] != 1 or scope['identity'] != site['identity']
            or scope['binding'] != site['binding']):
        return result
    for name, (_, paths) in PROFILES.items():
        pin = scope['pins'].get(name)
        if not pin or not all(path in resources for path in paths):
            continue
        observed = definition(name, resources)
        if key(observed) == pin and manifest['catalog'].get(pin) == observed:
            result[name] = 'offline-candidate'
    return result


def observed_resources(responses, origin):
    """Require exactly one successful same-origin response per asset path."""
    assets = {}
    for path, mime in COMPONENTS.items():
        matches = [r for r in responses if r.url == origin + path]
        if len(matches) == 1:
            response = matches[0]
            if (response.status == 200 and response.request.redirected_from is None
                    and response.headers.get('content-type') == mime):
                assets[path] = response.body()
    return assets


if __name__ == '__main__':
    print(json.dumps(build(), indent=2, sort_keys=True))
