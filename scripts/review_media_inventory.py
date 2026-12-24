#!/usr/bin/env python3
"""Read-only K-media evidence for a prepare_media_contract.py output directory."""

from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import stat

if __package__:
    from . import prepare_media_contract as prep
else:
    import prepare_media_contract as prep

ROOT = Path(__file__).resolve().parents[1]
MEDIA = Path('capabilities/media')
INVENTORY = '347d84d1fcb8550812efa90cd06bbecd45fd7f64dfd4d764fbb92c28c7cd7a05'
SIGNOFF = 'e0d7fbef626b6a753386679bd30a2069d03cc3a9f79715bd96c9710f61718980'
ABI = {'major': 1, 'minor': 6}
# The generator omits the policy from candidate_output_hashes. Pin the entire
# reviewed file, including grants outside the media-specific membership checks.
CANDIDATE_POLICY = '4466bdf758d0abfc92f819382cc563f3a957067ede6c6c99775ea82555a14784'
# Recorded inputs of snapshot_repo for this pinned review. Keep optional
# documents mandatory here: deleting one must not shrink the expected set.
FIXED_INPUTS = (
    'docs/openapi-controller.json', 'scripts/gen-controller-openapi.py',
    'scripts/check_media_cutover.py', *prep.OPTIONAL_DOC_FILES,
    'tools/controller_migration/capability_map.py',
    'tools/controller_migration/ownership_map.py',
    'tools/controller_migration/callback_graph.py',
    'tools/controller_migration/openapi_working_tree.py',
    'tools/controller_migration/manifest_gen.py',
    'docs/media-migration/m0/capture.py', 'docs/media-migration/m0/README.md',
    'capabilities/media/overrides.json', 'capabilities/core/overrides.json',
    'capabilities/core/core.json', 'capabilities/media/fixtures/PROVENANCE.json',
    'capabilities/media/manifest.json', 'capabilities/media/contract.md',
    'capabilities/media/contract.schema.json', 'capabilities/media/inventory.json',
    'capabilities/media/SIGNOFF.md', 'capabilities/index.json',
    'capabilities/local-policy.json', 'capabilities/BLOCKERS.md',
)
INPUT_GROUPS = {
    'docs/controller-migration': ('.json', '.md'),
    'docs/media-migration/m0/fixtures': ('.json',),
    'capabilities/media/fixtures/m0': ('.json',),
}
# SIGNOFF sections 1–2, bound to the document digest above.
CLAIMS = {'paths': 38, 'routes': 128, 'operations': 130, 'read': 24, 'write': 18,
          'admin': 1, 'compat_get': 71, 'compat_post': 16, 'pre_login': 13,
          'token': 70, 'direct': 2, 'hls': 2, 'credential_routes': 74}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, f'duplicate JSON key: {key!r}')
        result[key] = value
    return result


def load(path):
    data = json.loads(path.read_bytes(), object_pairs_hook=unique_object)
    require(isinstance(data, dict), f'expected object: {path}')
    return data


def checked_source(root, rel, *, directory=False):
    # Only called with checkout-derived names. Check parents before descending.
    path = root
    for part in Path(rel).parts:
        path /= part
        mode = path.lstat().st_mode
        require(not stat.S_ISLNK(mode), f'symlink in input: {path}')
    require(stat.S_ISDIR(mode) if directory else stat.S_ISREG(mode), f'bad input type: {path}')
    return path


def controller_sources(directory):
    for path in directory.iterdir():
        if path.name in prep.SKIP_CONTROLLER_PARTS:
            continue
        mode = path.lstat().st_mode
        require(not stat.S_ISLNK(mode), f'symlink in controller: {path}')
        if stat.S_ISDIR(mode):
            yield from controller_sources(path)
        elif path.name.endswith('.py'):
            require(stat.S_ISREG(mode), f'bad controller file: {path}')
            yield path


def snapshot_sources(root):
    controller = checked_source(root, 'controller', directory=True)
    sources = {p.relative_to(root).as_posix(): p for p in controller_sources(controller)}
    inputs = {rel: checked_source(root, rel) for rel in FIXED_INPUTS}
    for base, suffixes in INPUT_GROUPS.items():
        for path in checked_source(root, base, directory=True).iterdir():
            if path.name.endswith(suffixes):
                rel = path.relative_to(root).as_posix()
                inputs[rel] = checked_source(root, rel)
    return {'controller_file_hashes': sources, 'input_hashes': inputs}


def verify_snapshot(root, snapshot):
    require(isinstance(snapshot, dict), 'malformed snapshot')
    expected = snapshot_sources(root)
    count = snapshot.get('observed_controller_file_count')
    require(type(count) is int and count == len(expected['controller_file_hashes']) == 379,
            'wrong controller file count')
    for field, sources in expected.items():
        recorded = snapshot.get(field)
        require(isinstance(recorded, dict), f'malformed {field}')
        missing = sources.keys() - recorded.keys()
        extra = recorded.keys() - sources.keys()
        require(not missing and not extra, f'{field}: missing {missing!r}, extra {extra!r}')
        for name, value in recorded.items():
            require(isinstance(value, str) and re.fullmatch('[0-9a-f]{64}', value),
                    f'invalid input digest: {name}')
    require(len(expected['input_hashes']) == 61, 'wrong recorded input count')
    for field, sources in expected.items():
        for name, path in sources.items():
            require(digest(path) == snapshot[field][name], f'stale input: {name}')
    rows = sorted(snapshot['controller_file_hashes'].items())
    inventory = ''.join(f'{name}\t{value}\n' for name, value in rows).encode()
    require(snapshot.get('observed_controller_inventory_sha256') == INVENTORY
            == prep.sha256_bytes(inventory), 'stale controller inventory')


def delta(old, new):
    return {
        'added': {k: new[k] for k in new.keys() - old.keys()},
        'removed': {k: old[k] for k in old.keys() - new.keys()},
        'changed': {k: {'before': old[k], 'after': new[k]}
                    for k in old.keys() & new.keys() if old[k] != new[k]},
    }


def indexed(rows):
    require(isinstance(rows, list) and rows, 'missing or malformed rows')
    result = {row['id']: row for row in rows}
    require(len(result) == len(rows), 'duplicate ID')
    return result


def operations(manifest):
    result = {}
    for route in indexed(manifest['routes']).values():
        methods = route['methods']
        path = route['path']
        require(isinstance(methods, list) and methods and path.startswith('/'), 'bad route')
        require((route.get('auth') == 'none' and 'scope' not in route) or
                ('auth' not in route and route.get('scope') in ('read', 'write', 'admin')),
                f'bad auth or scope: {path}')
        for method in methods:
            key = f'{method} {path}'
            require(method in ('GET', 'HEAD', 'POST', 'PUT', 'PATCH', 'DELETE') and key not in result,
                    f'invalid or duplicate operation: {key}')
            result[key] = {k: v for k, v in route.items() if k not in ('methods', 'path')}
    return result


def route_review(old, new, receiver):
    expected = prep.EXPECTED_NEW_ROUTES.copy()
    if receiver:
        expected.update(prep.EXPECTED_RECEIVER_ROUTES)
    additions = {f'{m} {p}': v['scope'] for (m, p), v in expected.items()}
    diff = delta(old, new)
    observed = {k: r.get('scope') for k, r in diff['added'].items()}
    unexpected = sorted(set(diff['removed']) | set(diff['changed']) |
                        {k for k in additions.keys() | observed.keys() if k not in additions
                         or observed.get(k) != additions[k]})
    return {'route_delta': diff, 'unexpected': unexpected}


def verify_revisions(root, capture, snapshot, hashes, label):
    # Both snapshot and map generators record the full `git rev-parse HEAD`.
    # The checkout may have advanced since capture, including docs-only commits.
    git = snapshot.get('git')
    head = git.get('head') if isinstance(git, dict) else None
    require(isinstance(head, str) and re.fullmatch(r'[0-9a-f]{40}', head) and head != '0' * 40,
            'missing or invalid snapshot.git.head')
    for name in ('capability-map.json', 'ownership-map.json', 'callback-graph.json'):
        rel = f'docs/controller-migration/{name}'
        path = root / rel
        inventory = load(path).get('inventory')
        recorded = inventory.get('ozma_head') if isinstance(inventory, dict) else None
        require(recorded == head,
                f'{label}: {name} ozma_head {recorded!r} does not match snapshot.git.head {head}')
        require(digest(path) == hashes[rel], f'{label}: digest mismatch: {rel}')
        if name == 'ownership-map.json':
            require(digest(capture / name) == hashes[rel],
                    f'{label}: recaptured ownership-map.json differs from verified revision')
        if name == 'capability-map.json':
            capmap = inventory
    return capmap

def reviewed_override_digest(cap):
    path = ROOT / 'capabilities' / cap / 'overrides.json'
    if cap != 'core':
        return digest(path)
    # Only the isolated registry alias may differ from the pinned source.
    original = path.read_bytes()
    require(hashlib.sha256(original).hexdigest() == prep._NODE_LOOKUP_INPUTS['capabilities/core/overrides.json'],
            'core node lookup source changed')
    revised = original.replace(b'        "state.get_node"\n',
                               b'        "state.get_node",\n        "state.nodes.get"\n', 1)
    return hashlib.sha256(revised).hexdigest()


REVIEW_OUTPUTS = frozenset({
    'capabilities/index.json', 'capabilities/core/core.json',
    'capabilities/media/manifest.json', 'capabilities/media/inventory.json',
    'capabilities/media/fixtures/PROVENANCE.json',
    'docs/controller-migration/openapi-working-tree.json',
    *(f'capabilities/{cap}/contract.{ext}' for cap in ('core', 'media')
      for ext in ('md', 'schema.json')),
    *(f'docs/controller-migration/{name}.{ext}' for name in
      ('ownership-map', 'capability-map', 'callback-graph') for ext in ('json', 'md')),
})


def verify_outputs(root, hashes, label):
    require(isinstance(hashes, dict) and hashes.keys() == REVIEW_OUTPUTS,
            f'{label}: unexpected candidate output inventory')
    for rel in sorted(REVIEW_OUTPUTS):
        require(digest(checked_source(root, rel)) == hashes[rel],
                f'{label}: digest mismatch: {rel}')


def verify_candidate_policy(root, label):
    policy = checked_source(root, 'capabilities/local-policy.json')
    require(digest(policy) == CANDIDATE_POLICY, f'{label}: unreviewed candidate policy')


def verify_variant(out, report, label):
    base = out / 'candidate'
    root = base if label == 'default' else base / 'opt-in'
    meta = report['analysis' if label == 'default' else 'receiver_opt_in']
    rec = report['candidate_m0_recapture'][label]
    require(meta['media_abi16_candidate'] is True and rec['verified'] is True and rec['variant'] == label
            and rec['capture_returncode'] == rec['check_returncode'] == 0
            and rec['status'] == 'recaptured', f'{label}: unverified recapture')
    hashes = meta['candidate_output_hashes']
    verify_outputs(root, hashes, label)
    verify_candidate_policy(root, label)
    capture = base / 'recaptured-m0' / label
    capmap_inventory = verify_revisions(root, capture, report['snapshot'], hashes, label)
    manifest = load(root / MEDIA / 'manifest.json')['manifest']
    core = load(root / 'capabilities/core/core.json')
    entries = load(root / 'capabilities/index.json')['capabilities']
    require(set(entries) == {'core', 'media'}, f'{label}: expected isolated core and media index')
    for cap, entry in entries.items():
        folder = Path('capabilities') / cap
        require(entry['a3_inventory_sha256'] == INVENTORY and
                entry['generator_sha256'] == digest(ROOT / 'tools/controller_migration/manifest_gen.py')
                and entry['overrides_sha256'] == reviewed_override_digest(cap),
                f'{label}: stale {cap} generator inputs')
        for name in ('contract.md', 'contract.schema.json', 'manifest.json' if cap == 'media' else 'core.json'):
            require(entry['outputs_sha256'][name] == digest(root / folder / name),
                    f'{label}: index digest mismatch: {cap}/{name}')
    require(entries['media']['outputs_sha256']['inventory.json'] == digest(root / MEDIA / 'inventory.json'),
            f'{label}: index inventory mismatch')
    require(manifest['id'] == 'media' and manifest['contract'] == core['contract'] == ABI,
            f'{label}: wrong capability or ABI')
    inv = load(root / MEDIA / 'inventory.json')
    require(hashes['docs/controller-migration/openapi-working-tree.json']
            == inv['a3_openapi_working_tree_sha256'] == capmap_inventory['openapi_working_tree_sha256'],
            f'{label}: divergent OpenAPI provenance')
    fixtures = root / MEDIA / 'fixtures'
    prov = load(fixtures / 'PROVENANCE.json')
    require(INVENTORY == meta['candidate_a3_inventory_sha256'] == rec['isolated_a3_inventory_sha256']
            == inv['a3_controller_inventory_sha256'] == capmap_inventory['controller_inventory_sha256']
            == prov['controller_inventory_sha256'], f'{label}: divergent inventory')
    require(digest(capture / 'PROVENANCE.json') == rec['candidate_provenance_sha256']
            == digest(fixtures / 'PROVENANCE.json') and prov['copied_utc_date'] == report['as_of_date'],
            f'{label}: stale provenance')
    files = {p.name: digest(p) for p in (fixtures / 'm0').glob('*.json')}
    require(prov['capture']['sha256'] == digest(ROOT / 'docs/media-migration/m0/capture.py')
            and prov['capture']['readme_sha256'] == digest(ROOT / 'docs/media-migration/m0/README.md')
            and set(prep._fixture_inventory_hashes(sorted((fixtures / 'm0').glob('*.json')))) == {INVENTORY},
            f'{label}: capture inputs or embedded inventory mismatch')
    require(len(files) == len(prov['files']) == 14 and files == rec['fixture_hashes'] == {
        p.name: digest(p) for p in (capture / 'fixtures').glob('*.json')
    } and {'m0/' + k: v for k, v in files.items()} == {
        row['copy']: row['sha256'] for row in prov['files']
    }, f'{label}: fixture mismatch')
    return root, manifest, inv


def surface(root, manifest, inv, overrides):
    ops = operations(manifest)
    normalized = {k.replace(':path}', '}'): v for k, v in ops.items()}
    owned = inv['media_owned_paths']
    missing = inv['jellyfin_compat_handlers_missing_from_both_openapi_specs']
    inventory_ops = [f"{m.upper()} {r['path']}" for r in owned for m in r['methods']]
    inventory_ops.extend(f"{r['method'].upper()} {r['path']}" for r in missing)
    require(len(set(inventory_ops)) == len(inventory_ops) and len(normalized) == len(ops),
            'duplicate normalized operation')
    policy = load(root / 'capabilities/local-policy.json')
    writes, credentials = set(), set()
    groups = {}
    mismatches = []
    for key, row in normalized.items():
        override = overrides['routes'].get(key, {})
        for field in ('auth', 'credential', 'scope', 'timeout_ms'):
            if (field in override or field != 'scope') and row.get(field) != override.get(field):
                mismatches.append(f'{key}: {field}')
        if row.get('auth') == 'none':
            if key.startswith('POST '):
                writes.add(row['id'])
            cred = row.get('credential')
            if cred:
                credentials.add(row['id'])
            group = json.dumps(cred, sort_keys=True)
            groups.setdefault(group, []).append(key)
    ticket = normalized.get('POST /api/v1/media/offers/{offer_id}/content-ticket', {}).get('id')
    policy_matches = (sorted(writes) == sorted(policy['unauthenticated']['media']['write_routes'])
            and sorted(credentials) == sorted(policy['credential_routes']['media'])
            and all(policy[k]['media'] == [ticket] for k in ('set_cookie', 'set_cookie_insecure')))
    counts = Counter(r.get('scope', 'none') for r in ops.values())
    compat = Counter(r['method'] for r in missing)
    auth = Counter()
    for key, row in ops.items():
        if row.get('auth') == 'none':
            kind = row.get('credential', {}).get('kind')
            if kind == 'jellyfin_stream':
                auth['direct' if key.endswith('/stream') else 'hls'] += 1
            else:
                auth['token' if kind == 'jellyfin_token' else 'pre_login'] += 1
    observed = dict(paths=len(owned), routes=len(manifest['routes']), operations=len(ops),
                    read=counts['read'], write=counts['write'], admin=counts['admin'],
                    compat_get=compat['get'], compat_post=compat['post'],
                    credential_routes=len(credentials), **auth)
    contract = (root / MEDIA / 'contract.md').read_text()
    provider = next(s for s in overrides['sections'] if s['title'] == 'Provider adapters')
    library = contract.split('API surface kept by the library', 1)[1].split('\n\n|', 1)[1].split('\n\n', 1)[0]
    exports = sorted(f'{module}.{symbol}' for module, symbol in re.findall(
        r'^\| `([^`]+)` \| `([^`]+)` \|', library, re.M))
    require(exports, 'empty library API')
    return {
        'manifest_sha256': digest(root / MEDIA / 'manifest.json'),
        'provenance_sha256': digest(root / MEDIA / 'fixtures/PROVENANCE.json'),
        'inventory_sha256': inv['a3_controller_inventory_sha256'],
        'policy_sha256': digest(root / 'capabilities/local-policy.json'),
        'abi': manifest['contract'], 'requires': manifest['requires'],
        'paths': len(owned), 'spec': Counter(r['spec'] for r in owned),
        'routes': len(manifest['routes']), 'operations': len(ops),
        'compatibility': compat, 'scopes': counts, 'policy_matches': policy_matches,
        'signoff_delta': delta(CLAIMS, observed),
        'inventory_mismatches': sorted(set(inventory_ops) ^ normalized.keys()),
        'long_timeout': sorted(k for k, r in ops.items() if r.get('timeout_ms') == 300000),
        'auth_none': [{'credential': json.loads(k), 'count': len(v), 'operations': sorted(v)}
                      for k, v in sorted(groups.items())],
        'override_mismatches': mismatches + sorted(overrides['routes'].keys() - normalized.keys()),
        'provider_table_matches': provider['body'][1] in contract,
        'exports': exports,
        'resources_vs_override': delta(indexed(overrides['manifest']['resources']), indexed(manifest['resources'])),
    }


def review(out):
    report = load(out / 'report.json')
    require(report['schema'] == prep.REPORT_SCHEMA and report['as_of_date'] == '2026-12-24'
            and report['media_abi16_candidate'] is True and report['live_calls'] is False,
            'wrong candidate report, mode or date')
    snapshot = report['snapshot']
    for key in ('commands', 'commands_opt_in'):
        for step in ('openapi_generate', 'openapi_check_after'):
            rc = report[key][step]['returncode']
            require(type(rc) is int and rc == 0, f'{key}: {step} failed')
    require(report['receiver_opt_in']['status'] == 'captured' and
            all(report[key]['manifest_generate']['returncode'] == 0
                for key in ('commands', 'commands_opt_in')), 'failed manifest generation')
    verify_snapshot(ROOT, snapshot)
    require(digest(ROOT / MEDIA / 'SIGNOFF.md') == SIGNOFF, 'recheck SIGNOFF claims')
    overrides = load(ROOT / MEDIA / 'overrides.json')
    tracked = load(ROOT / MEDIA / 'manifest.json')['manifest']
    baseline = surface(ROOT, tracked, load(ROOT / MEDIA / 'inventory.json'), overrides)
    api = overrides['libraries'][0]['api']
    expected = sorted(f'{mod}.{name}' for mod, names in api.items() for name in names)
    rust = checked_source(ROOT, 'ozma-media-probe/src/lib.rs').read_text()
    symbols = sorted(s.strip() for group in re.findall(r'pub use \w+::\{([^}]+)\};', rust)
                     for s in group.split(',') if s.strip())
    evidence = {'inventory': INVENTORY, 'tracked': baseline, 'signoff_sha256': SIGNOFF,
                'signoff_claims': CLAIMS, 'overrides_sha256': digest(ROOT / MEDIA / 'overrides.json'),
                'override_exports': expected, 'rust_reexports': symbols,
                'resources': indexed(tracked['resources'])}
    problems = []
    if (any(baseline['signoff_delta'].values()) or baseline['override_mismatches']
            or baseline['inventory_mismatches'] or not baseline['policy_matches']):
        problems.append('tracked route/auth baseline differs from pinned claims or overrides')
    if sorted(name for names in api.values() for name in names) != symbols:
        problems.append('Rust re-exports differ from override')
    for label in ('default', 'opt-in'):
        root, manifest, inv = verify_variant(out, report, label)
        item = surface(root, manifest, inv, overrides)
        commands = report['commands' if label == 'default' else 'commands_opt_in']
        item['openapi_check_after_rc'] = commands['openapi_check_after']['returncode']
        item['fixture_count'] = len(report['candidate_m0_recapture'][label]['fixture_hashes'])
        item['core_abi'] = load(root / 'capabilities/core/core.json')['contract']
        item['media_issues'] = load(root / 'capabilities/index.json')['capabilities']['media']['issues']
        item.update(route_review(operations(tracked), operations(manifest), label == 'opt-in'))
        item['resources_vs_tracked'] = delta(indexed(tracked['resources']), indexed(manifest['resources']))
        item['added_exports'] = sorted(set(item['exports']) - set(baseline['exports']))
        item['removed_exports'] = sorted(set(baseline['exports']) - set(item['exports']))
        evidence[label] = item
        if (item['unexpected'] or item['override_mismatches'] or not item['provider_table_matches']
                or item['inventory_mismatches'] or not item['policy_matches']
                or item['exports'] != expected or any(item['resources_vs_override'].values())
                or any(item['resources_vs_tracked'].values())):
            problems.append(f'{label}: unexpected inventory differences')
    evidence['unexpected'] = problems
    return evidence


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('candidate', type=Path, help='directory containing report.json')
    args = parser.parse_args()
    try:
        evidence = review(args.candidate)
    except (OSError, ValueError, KeyError, IndexError, TypeError, AttributeError, StopIteration) as exc:
        parser.error(f'invalid candidate evidence: {exc}')
    print(json.dumps(evidence, indent=2, sort_keys=True))
    return int(bool(evidence['unexpected']))


if __name__ == '__main__':
    raise SystemExit(main())
