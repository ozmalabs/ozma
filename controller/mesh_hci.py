"""Project a trusted activity catalogue onto one mesh Display. No I/O or grants."""
from re import fullmatch
from zlib import crc32


def reading_from_vibe(keywords, motif):
    if not isinstance(keywords, (tuple, list)):
        return None
    words = {s.strip().lower() for s in keywords if isinstance(s, str)}
    kinds = {'time':'remaining','lighting':'brightness','workspace':'progress'}
    matches = [name for name in kinds.values() if 'reading:' + name in words]
    return matches[0] if len(matches) == 1 and matches[0] == kinds.get(motif) else None


def motif_from_vibe(keywords):
    if not isinstance(keywords, (tuple, list)):
        return None
    words = {s.strip().lower() for s in keywords if isinstance(s, str)}
    matches = [name for name in ('cinema','audio','workspace','lighting','play','time')
               if 'motif:' + name in words]
    return matches[0] if len(matches) == 1 else None


def composition_from_vibe(keywords):
    if not isinstance(keywords, (tuple, list)):
        return None
    words = {word.strip().lower() for word in keywords if isinstance(word, str)}
    if 'grid' in words:
        return {'mode':'grid', 'anchor':'none'}
    if 'feature' in words:
        return {'mode':'feature', 'anchor':'focus'}
    return None


def appearance_from_vibe(vibe):
    """Resolve known presentation values only; never forward raw theme strings."""
    appearance = {}
    for field, output, choices in (
        ('material', 'material', ('matte', 'luminous')),
        ('density', 'density', ('compact', 'comfortable')),
        ('typography', 'typography', ('technical', 'editorial')),
        ('form', 'shape', ('square', 'rounded')),
        ('color', 'palette', ('warm', 'cool')),
    ):
        values = vibe.get(field)
        if field == 'density':
            values = [values]
        if not isinstance(values, list):
            continue
        words = {s.strip().lower() for s in values if isinstance(s, str)}
        for choice in choices:
            if choice in words:
                appearance[output] = choice
                break
    return appearance or None


def interaction_from_vibe(motion=(), reduced_motion=False):
    """Same bounded presentation hints as the Widget IR compiler. No action data."""
    if not isinstance(motion, (tuple, list)) or not all(isinstance(s, str) for s in motion):
        motion = ()
    words = {s.strip().lower() for s in motion}
    if reduced_motion is not False or words.intersection(('still', 'reduced')):
        durations = (0, 0, 0, 0)
    elif 'precise' in words:
        durations = (110, 90, 140, 150)
    elif 'expressive' in words:
        durations = (180, 130, 260, 280)
    elif 'fluid' in words:
        durations = (160, 120, 200, 220)
    else:
        return None
    return dict(mode='fluid' if any(durations) else 'still',
                durations=dict(zip(('focus', 'press', 'reveal', 'settle'), durations)))


def project(spec, role, *, audience='shared', visibility=None, adaptation='adaptive', reduced_motion=False,
            composition=None, allow_feature=True, artwork=True,
            activity=None, start=None, invoked=False, occupied=False, live=None, admitted=None):
    policy = spec['policy']
    preset = spec['profiles'][role]
    visibility = visibility or policy['defaults'].get(role, 'home')
    if audience not in ('shared','solo','guest') or visibility not in policy['visibility'] or adaptation not in policy['adaptation']:
        raise ValueError('Invalid surface policy')
    if invoked is not True and (occupied is not False or visibility == 'quiet'):
        return None
    live = live or {}
    def visible(key):
        item = spec['activities'][key]
        return ((admitted is None or key in admitted) and (audience == 'solo' or
                (item.get('private', False) is False and live.get(key, {}).get('private',False) is False)))
    rows = []
    for row in preset['rows']:
        ids = [k for k in row['items'] if visible(k)]
        if ids:
            rows.append(dict(title=row['title'], items=ids))
    ids = [k for r in rows for k in r['items']]
    if not ids:
        return None
    target = policy['targets'].get(activity) if adaptation in ('context','adaptive') else None
    focus = next((k for k in (start,target,preset.get('start')) if k in ids), ids[0])
    ambient = visibility == 'ambient' and invoked is not True
    glance = [k for k in policy.get('ambient',[]) if visible(k)] if ambient else []
    view = dict(rows=rows, start=focus, visibility='ambient' if ambient else 'home',
                adaptation=adaptation, glance=glance)
    vibe = preset.get('vibe', spec.get('vibe', {}))
    veto = (reduced_motion is not False or ambient
            or preset.get('accessibility', {}).get('reduced_motion', False) is not False)
    interaction = interaction_from_vibe(vibe.get('motion', ()), veto)
    appearance = appearance_from_vibe(vibe)
    composition = (composition_from_vibe([composition]) or composition_from_vibe(vibe.get('keywords')))
    if ambient:
        composition = None
    elif composition and allow_feature is not True:
        composition = composition_from_vibe(['grid'])
    if composition and composition['mode'] == 'feature' and artwork is not True:
        composition['artwork'] = False
    elif composition and composition['mode'] == 'feature':
        motifs, readings = {}, {}
        for key in ids:
            keywords = spec['activities'][key].get('vibe',{}).get('keywords')
            motif = motif_from_vibe(keywords)
            if motif and live.get(key,{}).get('available',True) is True:
                motifs[key] = motif
                kind = reading_from_vibe(keywords,motif)
                if kind:
                    readings[key] = kind
        if motifs:
            view['motifs'] = motifs
        if readings:
            view['readings'] = readings
    hints = {k:v for k,v in [('interaction',interaction),('appearance',appearance),('composition',composition)] if v}
    if hints:
        view['meta'] = {'ozma_ir': hints}
    return view


def build_surface(spec, role, *, action_ids, live=None, version=1, escape=None, reduced_motion=False,
                  prefix='mesh-home-', capability_ids=None, capability_refs=None, adjustments=None,
                  media_for=None, prepare_seek=None, activity_ids=None, destinations=None, **options):
    """Compile only permitted fields. Display action numbers come from the host."""
    live = live or {}
    view = project(spec,role,live=live,reduced_motion=reduced_motion,**options)
    if view is None:
        return None
    if type(version) is not int or not 0 < version <= 0xFFFFFFFF:
        raise ValueError('Invalid version')
    capability_ids = capability_ids or {}
    numbers = [*action_ids.values(), *capability_ids.values()]
    if any(type(i) is not int or not 0 < i <= 0xFFFFFFFF for i in numbers) or len(set(numbers)) != len(numbers):
        raise ValueError('Invalid or duplicate action IDs')
    fields, values, actions, motifs, readings = {}, {}, [], {}, {}

    bound = {}

    def bind(key, entry):
        bound[entry['id']] = key
        actions.append(entry)
        if key in view.get('motifs', {}):
            motifs[str(entry['id'])] = view['motifs'][key]
        # Keep the state table stable when only the presentation changes.
        keywords = spec['activities'][key].get('vibe',{}).get('keywords')
        kind = reading_from_vibe(keywords,motif_from_vibe(keywords))
        level = live.get(key,{}).get('level')
        if kind and type(level) is int and 0 <= level <= 100 and view['visibility']=='home':
            name = key+'.level'
            fields[name] = dict(key=name,id=crc32(name.encode()),type='uint',unit='%')
            values[name] = level
            if key in view.get('readings',{}):
                readings[str(entry['id'])] = dict(field=name,kind=kind)

    def field(key, value):
        if not isinstance(value,str):
            raise ValueError('Expected text')
        fields[key] = dict(key=key,id=crc32(key.encode()),type='string')
        values[key] = value[:80]
        return '{' + key + '}'

    def card(key, passive=False):
        state = live.get(key,{})
        item = spec['activities'][key]
        label = item['label'] if key == escape else state.get('label',item['label'])
        available = state.get('available',True) is True
        detail = state.get('detail','') if available else 'Unavailable'
        result = dict(type='text',label=field(key+'.label',label),text=field(key+'.detail',detail))
        if not passive and available and key in action_ids:
            bind(key,dict(key=key,id=action_ids[key]))
            result['action_id'] = action_ids[key]
        else:
            result['disabled'] = True
        return result

    def cards(key):
        base = card(key)
        yield base
        if view['visibility']=='ambient' or live.get(key,{}).get('available',True) is not True:
            return
        for (activity,scope),number in capability_ids.items():
            if activity != key:
                continue
            entry = (capability_refs or {}).get((key,scope),dict(key=f'{key}:{scope}',id=number))
            if (not scope.isidentifier() or entry['key'] in spec['activities'] or key in action_ids
                    or entry['id'] != number or any(a['key']==entry['key'] for a in actions)):
                raise ValueError('Ambiguous capability')
            bind(key,entry)
            adjustment = (adjustments or {}).get((key,scope))
            if adjustment:
                hint = dict(adjustment)
                if prepare_seek:
                    prepare_seek((key,scope),hint)
                name = hint['field']
                values[name] = hint.pop('value')
                fields[name] = dict(key=name,id=crc32(name.encode()),type='uint',unit=hint['unit'])
                ir = view.setdefault('meta',{}).setdefault('ozma_ir',{})
                composition = ir.setdefault('composition',{'mode':'grid','anchor':'none'})
                if 'presets' in hint:
                    composition.setdefault('presets',{})[str(number)] = hint.pop('presets')
                composition.setdefault('adjustments',{})[str(number)] = hint
            yield dict(type='text',label=base['label'],text=entry.get('label',scope.replace('_',' ').capitalize()),action_id=number)

    rows = [dict(type='row',name=r['title'],children=[c for k in r['items'] for c in cards(k)]) for r in view['rows']]
    if escape and not any(a['key']==escape for a in actions):
        raise ValueError('Required escape action unavailable')
    controls = dict(name=spec['profiles'][role]['label'],type='column',children=rows,navigation='spatial')
    if actions:
        # A transferred capability may be the only control for a read-only card.
        # Use the destination's own action table, never a source endpoint ID.
        preferred = next((number for (key,_),number in capability_ids.items()
                          if key == view['start'] and any(a['id']==number for a in actions)), None)
        controls['start_action_id'] = next((a['id'] for a in actions if a['key']==view['start']),
                                           preferred or actions[0]['id'])
    layout = controls
    if view['visibility']=='ambient':
        clock = live.get('clock',{})
        clock_allowed = options.get('admitted') is None or 'clock' in options['admitted']
        text = clock.get('detail','') if clock_allowed and clock.get('private',False) is False else ''
        glance = [card(key,True) for key in view['glance']]
        ambient = dict(name='At a glance',type='column',children=[
            dict(type='text',text=field('clock.detail',text),navigate='controls'),
            dict(type='row',children=glance)])
        layout = dict(controls,start_page='ambient',ambient_page='ambient',pages=dict(ambient=ambient,controls=controls))
    if len({v['id'] for v in fields.values()}) != len(fields):
        raise ValueError('Duplicate Display field ID')
    definition = dict(id=prefix+role,version=version,layout=layout,fields=list(fields.values()),actions=actions)
    if activity_ids and view['visibility'] == 'home':
        # Label fields are shared by the passive card and its scoped controls.
        # Describe only cards and actions actually emitted for this endpoint.
        controlled = set(bound.values())
        activities = {}
        for row in view['rows']:
            for key in row['items']:
                identity = activity_ids.get(key)
                if (key in live and live[key].get('available', True) is True
                        and isinstance(identity, str) and fullmatch('[0-9a-f]{32}', identity)):
                    activities[key+'.label'] = dict(id=identity, mode='control' if key in controlled else 'view')
                    if destinations and key in destinations:
                        activities[key+'.label'].update(
                            role='controller' if key in controlled else 'participant',
                            destination=destinations[key])
        if activities:
            ir = view.setdefault('meta',{}).setdefault('ozma_ir',{})
            # Plain profiles must not opt into a composition just to show identity.
            ir.get('composition', ir)['activities'] = activities
    if 'meta' in view:
        definition['meta'] = view['meta']
    if motifs:
        definition['meta']['ozma_ir']['composition']['motifs'] = motifs
    if readings:
        definition['meta']['ozma_ir']['composition']['readings'] = readings
    if media_for is not None:
        if __package__:
            from .media_presentation import attach_media
        else:
            from media_presentation import attach_media
        attach_media(definition,bound,media_for)
    return dict(definition=definition,values=values)
