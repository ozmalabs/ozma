"""Read one authorized fixture pass from a separately implemented provider."""

import argparse
import json
from pathlib import Path
import subprocess

from jsonschema import Draft202012Validator as Validator

HERE = Path(__file__).resolve().parent
SDK = HERE.parents[1] / 'sdk'
SCHEMAS = SDK / 'spec/schemas/core'
GOLDEN = SDK / 'conformance/golden'


def load(path):
    return json.loads(path.read_text(encoding='utf-8'))


def contract(name, revision):
    doc = load(GOLDEN / f'{name}-contract.json')
    Validator(load(SCHEMAS / 'service-contract-v1.schema.json')).validate(doc)
    if (doc['id'], doc['revision']) != (name, revision):
        raise ValueError('unsupported SDK contract revision')
    return doc['operations']


def bind(offer):
    Validator(load(SCHEMAS / 'fulfillment-declaration-v1.schema.json')).validate(offer)
    if offer != {
        'scope': 'home', 'provider': 'vacuum-1/status', 'subject': 'vacuum-1',
        'id': 'coverage', 'revision': '1', 'destination': 'home/panel',
        'outcome': 'pass-coverage', 'evidence': 'coverage-assessment',
        'operation': {'contract': 'cleaning-status', 'revision': 'draft-2', 'name': 'coverage'},
    }:
        raise ValueError('ineligible declaration')
    op = contract('cleaning-status', 'draft-2')['coverage']
    if op['pattern'] != 'read' or op.get('effects') != [] or not op.get('repeatSafe'):
        raise ValueError('expected a repeat-safe read without effects')
    if op.get('inputFrom') != {
        'contract': 'cleaning-job', 'revision': 'draft-1',
        'operation': 'start', 'resultField': 'passId',
    }:
        raise ValueError('unsupported input binding')
    return op


def check_result(op, result):
    if isinstance(result, dict) and result.keys() == {'return'}:
        Validator(op['output']).validate(result['return'])
    elif (isinstance(result, dict) and result.keys() == {'fail', 'payload'}
          and result['fail'] == 'unknown-pass'):
        Validator(op['failures']['unknown-pass']).validate(result['payload'])
    else:
        raise ValueError('unsupported decision outcome')
    return result


def provider(*args, value=None):
    reply = subprocess.run(['node', HERE / 'provider.mjs', *args], check=True,
                           text=True, input=json.dumps(value), capture_output=True, timeout=5)
    return json.loads(reply.stdout)


def read(accepted, case, *, authorized=False):
    if not authorized:
        raise PermissionError('fixture read denied')
    op = bind(provider('offer'))
    start = contract('cleaning-job', 'draft-1')['start']
    Validator(start['output']).validate(accepted)
    pass_id = accepted[op['inputFrom']['resultField']]
    Validator(op['input']).validate(pass_id)
    return check_result(op, provider('coverage', str(case), value=pass_id))


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--case', type=int, default=2)
    parser.add_argument('--pass-id', default='pass-1')
    parser.add_argument('--allow-fixture-read', action='store_true')
    args = parser.parse_args()
    print(json.dumps(read({'passId': args.pass_id}, args.case, authorized=args.allow_fixture_read)))
