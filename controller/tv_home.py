"""Build native Display snapshots without opening a connection or invoking actions.

Local example: python3 controller/tv_home.py mirror > mirror.json
Then run ozma-appliance-native --preview mirror.json > mirror.ppm.
"""

import argparse
import json
from collections.abc import Mapping
from pathlib import Path
if __package__:
    from .mesh_hci import appearance_from_vibe, build_surface
else:
    from mesh_hci import appearance_from_vibe, build_surface


SPEC = Path(__file__).resolve().parents[1] / 'web/display/tv-home/profiles.json'
AUDIENCES = ('shared', 'guest', 'solo')


def build_tv_home(
    profile: str,
    *,
    action_ids: Mapping[str, int],
    live: Mapping[str, Mapping[str, object]] | None = None,
    audience: str = 'shared',
    invoked: bool = False,
    sections: tuple[str, ...] = ('mirror','gaming'),
    start: str | None = None,
    visibility=None, adaptation='adaptive', activity=None, occupied=False, admitted=None,
    version: int = 1, reduced_motion: bool = False, look: str | None = None,
    composition: str | None = None, allow_feature: bool = True, artwork: bool = True,
    media_for=None,
) -> dict | None:
    """Return {definition, values}, or None to leave quiet mode off screen.

    action_ids is the trusted activity -> admitted Display action ID table.
    A visible home requires a dedicated stock launcher action. Live entries
    may provide label, detail, private and available; they cannot bind actions.
    Regenerate with a new version on layout, audience or admission changes.
    The host must still authorize actions at invocation time.
    """
    if audience not in AUDIENCES:
        raise ValueError('unknown audience')
    spec = json.loads(SPEC.read_text(encoding='utf-8'))
    if profile == 'combine':
        seen = {'stock', 'custom'}
        combined = []
        for name in sections[:2]:
            row = spec['profiles'][name]['rows'][0]
            items = [key for key in row['items'] if key not in seen]
            seen.update(items)
            if items:
                combined.append(dict(title=row['title'],items=items))
        combined.append(dict(title='Controls',items=['stock','custom']))
        spec['profiles']['combine'] = dict(label='My mix',rows=combined,start=combined[0]['items'][0])
    if profile not in spec['profiles']:
        raise ValueError('unknown profile')
    snapshot = build_surface(spec,profile,action_ids=action_ids,live=live,version=version,
                         composition=composition,allow_feature=allow_feature,artwork=artwork,media_for=media_for,
                         escape='stock',prefix='tv-home-',audience=audience,invoked=invoked,
                         start=start,visibility=visibility,adaptation=adaptation,activity=activity,
                         occupied=occupied,admitted=admitted,reduced_motion=reduced_motion)
    if snapshot and look in spec['looks']:
        source = spec['profiles'][spec['looks'][look]['from']]
        snapshot['definition']['meta']['ozma_ir']['appearance'] = appearance_from_vibe(source['vibe'])
    return snapshot


class HomeSession:
    """Local integration point after transport authorization and replay checks.

    The host maps activity keys to async no-argument operations. Never resolve
    a URL, executable, or command from a Display payload.
    """
    def __init__(self, operations, admitted, *, foreground=None):
        self.operations = dict(operations)
        self.admitted = admitted
        self.foreground = foreground
        self.generation = 0
        self._keys = {}
        self._busy = False

    def show(self, profile, **options):
        self.generation += 1
        self._keys.clear()
        ids = {key: i for i, key in enumerate(self.operations, 1) if self.admitted(key) is True}
        snapshot = build_tv_home(profile, action_ids=ids, version=self.generation, **options)
        if snapshot:
            self._keys = {a['id']: a['key'] for a in snapshot['definition']['actions']}
        return snapshot

    async def invoke(self, generation, action_id):
        if type(generation) is not int or generation != self.generation or type(action_id) is not int:
            return 'denied'
        key = self._keys.get(action_id)
        if key is None or self.admitted(key) is not True:
            return 'denied'
        if self._busy:
            return 'busy'
        self._busy = True
        try:
            result = await self.operations[key]()
            if generation != self.generation:
                return 'unknown'
            if result is not True:
                return 'rejected' if result is False else 'unknown'
            if key.startswith('app:') and self.foreground and await self.foreground() == key:
                return 'confirmed' if generation == self.generation else 'unknown'
            return 'acknowledged'
        except Exception:
            return 'unknown'
        finally:
            self._busy = False


def main():
    spec = json.loads(SPEC.read_text(encoding='utf-8'))
    parser = argparse.ArgumentParser(description='Print a local native preview with synthetic action IDs.')
    parser.add_argument('profile', choices=[*spec['profiles'],'combine'])
    parser.add_argument('--audience', choices=AUDIENCES, default='shared')
    parser.add_argument('--invoked', action='store_true', help='explicitly show quiet home; otherwise no output')
    args = parser.parse_args()
    activities = spec['activities']
    preview = build_tv_home(
        args.profile, audience=args.audience, invoked=args.invoked,
        live={**activities, 'clock':{'detail':'10:19'}}, action_ids={key: i for i, key in enumerate(activities, 1)},
    )
    if preview is not None:
        print(json.dumps(preview, ensure_ascii=False, indent=2))


if __name__ == '__main__':
    main()
