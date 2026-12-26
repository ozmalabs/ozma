"""Build native Display snapshots without opening a connection or invoking actions.

Local example: python3 controller/tv_home.py mirror > mirror.json
Then run ozma-appliance-native --preview mirror.json > mirror.ppm.
"""

import argparse
import json
from collections.abc import Mapping
from pathlib import Path
from zlib import crc32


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
    version: int = 1,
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
    if profile == 'quiet' and invoked is not True:
        return None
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
    preset = spec['profiles'][profile]
    activities = spec['activities']
    if type(version) is not int or not 0 < version <= 0xFFFFFFFF:
        raise ValueError('expected a positive uint32 version')
    if any(type(i) is not int or not 0 < i <= 0xFFFFFFFF for i in action_ids.values()):
        raise ValueError('expected positive uint32 action IDs')
    if len(set(action_ids.values())) != len(action_ids):
        raise ValueError('action IDs must be unique')

    live = live or {}
    fields = []
    values = {}
    actions = []
    rows = []

    def field(key, value):
        # Stable across profile changes and privacy filtering. Values never
        # become receiver templates, even if they contain literal braces.
        if not isinstance(value, str):
            raise ValueError('expected text for ' + key)
        fields.append({'key': key, 'id': crc32(key.encode()), 'type': 'string'})
        values[key] = value[:80]
        return '{' + key + '}'

    start = start or preset['start']
    for row in preset['rows']:
        cards = []
        for key in row['items']:
            item = activities[key]
            state = live.get(key, {})
            if audience != 'solo' and (item.get('private') or state.get('private', False) is not False):
                continue
            available = state.get('available', True) is True
            # Keep the escape recognizable even with a custom live label.
            label = item['label'] if key == 'stock' else state.get('label', item['label'])
            detail = state.get('detail', '') if available else 'Unavailable'
            card = {
                'type': 'text',
                'label': field(key + '.label', label),
                'text': field(key + '.detail', detail),
            }
            if available and key in action_ids:
                actions.append({'key': key, 'id': action_ids[key]})
                card['action_id'] = action_ids[key]
            else:
                card['disabled'] = True
            cards.append(card)
        if cards:
            rows.append({'type': 'row', 'name': row['title'], 'children': cards})

    if not any(action['key'] == 'stock' for action in actions):
        raise ValueError('visible home requires an available stock action')
    definition = {
        'id': 'tv-home-' + profile,
        'version': version,
        'layout': {'name': preset['label'], 'type': 'column', 'children': rows,
                   'navigation':'spatial', 'start_action_id':next((a['id'] for a in actions if a['key']==start), actions[0]['id'])},
        'fields': fields,
        'actions': actions,
    }
    if profile == 'mirror' and invoked is not True:
        # The ambient page has one local link. No external action on wake.
        controls = definition['layout']
        glance = [dict(type='text', label=c['label'], text=c['text'], disabled=True)
                  for c in rows[0]['children']] if rows[0]['name'] == 'At a glance' else []
        time = live.get('clock', {})
        clock = time.get('detail', '') if time.get('private', False) is False else ''
        ambient = {'name':'Magic Mirror','type':'column','children':[
            {'type':'text','text':field('clock.detail',clock),'navigate':'controls'},
            {'type':'row','children':glance}]}
        definition['layout'] = {**controls, 'start_page':'ambient',
                                'pages':{'ambient':ambient,'controls':controls}}
    if len({f['id'] for f in fields}) != len(fields):
        raise ValueError('duplicate Display field ID')
    return {'definition': definition, 'values': values}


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
