"""Feed real Rust effect diagnostics to the movement probe, without executing JS."""

import argparse
import json
from pathlib import Path

from dispatch_check import invoke
from semantic_check import compare


def trace(binary, calls):
    source = ('function run(){' + ''.join(f'{call}();' for call in calls) + '}').encode()
    result = compare(binary, source, source)
    return [[effect['callee_path']] for effect in result['flow']['facts']['effects'] if effect['kind'] == 'call']


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--bin-dir', type=Path, required=True)
    args = cli.parse_args()
    aperture = args.bin_dir / 'component_aperture'
    training = []
    for first, second in [('panel.focus', 'page.paint'), ('input.select', 'row.update'),
                          ('dialog.show', 'form.reset')]:
        training.append({'source': trace(aperture, [first, second]),
                         'target': trace(aperture, [second, 'audit.record', first])})
    query = trace(aperture, ['stream.flush', 'queue.close'])
    extra = trace(aperture, ['stream.flush', 'queue.close', 'store.delete'])
    result = invoke(args.bin_dir / 'component_transfer', {'train': training, 'queries': [
        {'id': 'unseen', 'source': query}, {'id': 'extra', 'source': extra}]})
    expected = trace(aperture, ['queue.close', 'audit.record', 'stream.flush'])
    prediction, rejected = result['predictions']
    if prediction.get('prediction') != expected or rejected.get('reason') != 'query_length_mismatch':
        raise AssertionError(result)
    print(json.dumps({'train': training, 'query': query, 'extra': extra, 'result': result,
                      'execution_authorized': False}, indent=2))


if __name__ == '__main__':
    main()
