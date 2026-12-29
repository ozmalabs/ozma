"""Project an existing authorised media choice action onto a Display snapshot."""
import json
from copy import deepcopy

from .display_protocol import canonical_json_bytes


CHOICE_SCHEMA = {'edition_id':'string', 'representation_id':'string',
                 'audio_id':'string?', 'subtitle_id':'string?'}


def bind_choices(snapshot, action_id, projection):
    """Decorate an existing dedicated choice action. Never add or retarget one.

    Called by the authenticated host before publishing a fresh generation.
    The service producing projection must be the same viewer's MediaChoices.
    """
    if type(action_id) is not int or action_id <= 0 or not snapshot:
        raise ValueError('Missing choice action')
    result = deepcopy(snapshot)
    doc = result['definition']
    actions = [a for a in doc['actions'] if a['id']==action_id]
    if (len(actions)!=1 or actions[0].get('params_schema') != CHOICE_SCHEMA
            or actions[0].get('requires_confirmation') or 'start_page' in doc['layout']):
        raise ValueError('Expected an admitted media choice action')
    ir = doc.setdefault('meta',{}).setdefault('ozma_ir',{})
    composition = ir.setdefault('composition',{'mode':'grid','anchor':'none'})
    key = str(action_id)
    if key in composition.get('adjustments',{}) or key in composition.get('choices',{}):
        raise ValueError('Conflicting media control')
    if not projection.get('editions'):
        raise ValueError('No eligible media choices')
    composition.setdefault('choices',{})[key] = deepcopy(projection)
    if len(canonical_json_bytes(doc)) > 1024*1024:
        raise ValueError('Display definition exceeds its size limit')
    return result


def decode_choices(invoke, action_id):
    """Decode a bound ActionInvoke, before host validation through MediaChoices."""
    if invoke.action_id != action_id or (invoke.params and invoke.HasField('params_json')):
        return None
    raw = invoke.params_json if invoke.HasField('params_json') else invoke.params
    if not raw or len(raw)>1024:
        return None
    try:
        pairs = json.loads(raw.decode('utf8'), object_pairs_hook=tuple)
    except ValueError:
        return None
    if type(pairs) is not tuple or len(pairs)!=4 or {k for k,_ in pairs} != CHOICE_SCHEMA.keys():
        return None
    for key,value in pairs:
        if value is None and CHOICE_SCHEMA[key]=='string?':
            continue
        if type(value) is not str or len(value)!=64 or any(c not in '0123456789abcdef' for c in value):
            return None
    return dict(pairs)
