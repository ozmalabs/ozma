"""Run the local Matrix roadmap checks in dependency order (Python 3.11+)."""

from concurrent.futures import FIRST_COMPLETED, ThreadPoolExecutor, wait
from graphlib import TopologicalSorter
from pathlib import Path
import re
import subprocess
import sys
import xml.etree.ElementTree as ET


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
DOCS = {
    'A': 'authority.md', 'G': 'sync.md', 'W': 'workspace.md',
    'F': 'federation.md', 'U': 'first-session.md', 'S': 'providers/maturity.md',
    'P': 'providers/profile.md', 'D': 'providers/directory.md', 'Q': 'README.md',
    'I': '../../examples/provider-interop/README.md',
    'M': '../../examples/matrix-notify/README.md',
    'B': '../../examples/matrix-workspace/README.md',
}
COMMANDS = {
    'F': [('.', [sys.executable, '-B', '-m', 'unittest', 'discover', '-s', 'examples/matrix-federation']),
          ('.', [sys.executable, '-B', '-m', 'unittest', 'controller.tests.test_pair_picker']),
          ('.', [sys.executable, '-B', '-m', 'pytest', '-q', '-p', 'no:cacheprovider', 'controller/tests/test_federation_pair.py', 'controller/tests/test_pair_transport.py']),
          ('.', [sys.executable, '-B', '-m', 'pytest', '-q', '-p', 'no:cacheprovider',
                 'tests/unit/controller/test_node_api_token_proxy.py::test_received_pair_requires_admin_even_on_trusted_mesh']),
          ('.', ['cargo', 'test', '--locked', '--offline', '-p', 'ozma-auth', '--lib', 'offline_grant']),
          ('.', ['cargo', 'test', '--locked', '--offline', '-p', 'ozma-capture', '--lib', 'provider::tests']),
          ('.', ['cargo', 'test', '--locked', '--offline', '-p', 'ozma-capture', '--lib', 'isolated']),
          ('.', ['cargo', 'test', '--locked', '--offline', '-p', 'ozma-node', '--lib', 'required_pair']),
          ('.', ['cargo', 'test', '--locked', '--offline', '-p', 'ozma-node', '--lib', 'pair_selection']),
          ('.', ['cargo', 'test', '--locked', '--offline', '-p', 'ozma-node', '--test', 'federated_peer'])],
    'D': [('.', ['cargo', 'test', '--offline', '-p', 'ozma-device-ir', '--test', 'lis3dh']),
          ('.', [sys.executable, '-B', '-m', 'pytest', '-q', '-p', 'no:cacheprovider',
                 'tests/unit/test_routing/test_ffmpeg_provider.py'])],
    'Q': [('docs/matrix-lessons', [sys.executable, '-B', '-m', 'unittest', 'test_check']),
          ('.', ['cargo', 'test', '--locked', '--offline', '-p', 'ozma-node', '--test',
                 'federated_peer', 'setup_controller_pair_to_native_quic', '--', '--ignored', '--exact']),
          ('.', ['cargo', 'test', '--locked', '--offline', '-p', 'ozma-node', '--features',
                 'webtransport', '--test', 'setup_recovery', 'federated_', '--', '--ignored', '--test-threads=1'])],
    'I': [('.', [sys.executable, '-B', '-m', 'unittest', 'discover', '-s', 'examples/provider-interop'])],
    'M': [('.', [sys.executable, '-B', '-m', 'unittest', 'discover', '-s', 'examples/matrix-notify'])],
    'B': [('.', ['node', '--test', 'examples/matrix-workspace/workspace.test.mjs'])],
    'C': [('.', ['node', 'examples/matrix-workspace/room.mjs']),
          ('.', ['node', '--test', 'examples/matrix-federation/demo.test.mjs'])],
    'R': [('.', ['cargo', 'test', '--offline', '-p', 'ozma-session', '--lib']),
          ('.', ['cargo', 'test', '--locked', '--offline', '-p', 'ozma-node', '--lib',
                 'setup_checks_exact_binding_capacity_consent_and_retries']),
          ('.', ['cargo', 'test', '--locked', '--offline', '-p', 'ozma-node', '--features',
                 'webtransport', '--test', 'scene_reconnect', 'setup_handoff', '--jobs', '4']),
          ('.', ['cargo', 'test', '--locked', '--offline', '-p', 'ozma-node', '--test',
                 'setup_recovery', 'normal_setup_recovery', '--', '--ignored'])],
}


def dependencies():
    cells = ET.parse(HERE / 'roadmap.drawio').findall('root/mxCell')
    vertices = [c.attrib['id'] for c in cells if c.get('vertex') and c.get('id') != 'title']
    graph = {key: set() for key in vertices}
    if len(vertices) != len(graph) or graph.keys() != DOCS.keys() | COMMANDS.keys():
        raise ValueError('Roadmap vertices and checks disagree')
    for cell in cells:
        if cell.get('edge'):
            source, target = cell.attrib['source'], cell.attrib['target']
            if source not in graph or source in graph[target]:
                raise ValueError(f'Invalid or duplicate edge {source} -> {target}')
            graph[target].add(source)
    if graph.keys() - set().union(*graph.values()) != {'Q'}:
        raise ValueError('All branches must lead to Q')
    return graph


def check(key):
    if key in DOCS:
        path = HERE / DOCS[key]
        text = path.read_text(encoding='utf-8')
        if not text.strip():
            raise ValueError(f'Empty document: {path}')
        for link in re.findall(r'\]\(([^\s)]+)\)', text):
            if link.startswith(('https:', 'http:', '#', 'mailto:')):
                continue
            if not (path.parent / link.split('#')[0]).exists():
                raise ValueError(f'{path.name}: missing {link}')
    for cwd, argv in COMMANDS.get(key, []):
        subprocess.run(argv, cwd=ROOT / cwd, check=True, timeout=900)


def main():
    graph = dependencies()
    order = TopologicalSorter(graph)
    order.prepare()
    failed, running = set(), {}
    with ThreadPoolExecutor(max_workers=5) as pool:
        while order.is_active():
            for key in sorted(order.get_ready()):
                if blocked := graph[key] & failed:
                    print(f'{key}: blocked by {sorted(blocked)}', flush=True)
                    failed.add(key)
                    order.done(key)
                else:
                    running[pool.submit(check, key)] = key
            if running:
                for future in wait(running, return_when=FIRST_COMPLETED).done:
                    key = running.pop(future)
                    if error := future.exception():
                        failed.add(key)
                        print(f'{key}: {error}', file=sys.stderr, flush=True)
                    else:
                        print(f'{key}: passed', flush=True)
                    order.done(key)
    return int(bool(failed))


if __name__ == '__main__':
    sys.exit(main())
