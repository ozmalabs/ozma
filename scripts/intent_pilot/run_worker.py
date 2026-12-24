"""Dispatch the owned Node fixture once, writing the selected worker's output unchanged."""

import argparse
import json
import sys
from pathlib import Path

from dispatch_check import ROOT, session, snapshot


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--binary', required=True, type=Path, help='Ocelot component_select executable')
    cli.add_argument('--disable', action='store_true')
    cli.add_argument('--retained', action='store_true', help='Node must remain resident for other work')
    args = cli.parse_args()
    try:
        catalog = json.loads((ROOT / 'catalog.json').read_text())
        report = json.loads((ROOT / 'results/measure.json').read_text())
        costs = {k: int(report['summary'][name]['steady_pss_kib_median'])
                 for k, name in [('node', 'node'), ('native', 'rust')]}
    except (OSError, ValueError, KeyError, TypeError, OverflowError):
        catalog, costs = {}, {}
    decision, output = session(args.binary, catalog, snapshot(), costs,
                               enabled=not args.disable, retained=args.retained)
    print(json.dumps(decision), file=sys.stderr)
    sys.stdout.buffer.write(output)


if __name__ == '__main__':
    main()
