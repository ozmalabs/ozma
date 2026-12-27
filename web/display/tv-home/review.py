"""Run the editable TV Home review DAG. Only fixed local checks are executable."""
from graphlib import TopologicalSorter
import json
from pathlib import Path
import subprocess
import sys
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[3]
DISPLAY = ROOT / 'web/display'
OUT = Path(sys.argv[1]).resolve()
OUT.mkdir(parents=True, exist_ok=True)
commands = {
    'intent': [sys.executable,'-B','-m','unittest','controller.tests.test_mesh_intent','controller.tests.test_mesh_owner'],
    'discovery': ['node','--test','tv-home/discovery.test.mjs'],
    'catalog': ['node','--test', *sorted(p.name for p in DISPLAY.glob('appliance-*.test.mjs'))],
    'outcomes': ['node','--test','tv-home/outcomes.test.mjs','tv-home/preferences.test.mjs'],
    'home': [sys.executable,'-B','tv-home/check.py',str(OUT)],
    'handoff': [sys.executable,'-B','appliance-catalog-demo/check_firefox.py'],
}
cells = ET.parse(ROOT/'docs/tv-home-review.drawio').findall('.//mxCell')
deps = {c.attrib['id']:set() for c in cells if c.get('vertex') == '1'}
if set(deps) != set(commands) | {'report','trial'}:
    raise ValueError('Unknown or missing review stage')
for cell in cells:
    if cell.get('edge') == '1':
        deps[cell.attrib['target']].add(cell.attrib['source'])
if deps['trial'] != {'report'} or any('trial' in d for d in deps.values()):
    raise ValueError('Household trial must remain a manual terminal node')
status = {}
for stage in TopologicalSorter(deps).static_order():
    if any(status[k] != 'passed' for k in deps[stage]):
        status[stage] = 'blocked'
    elif stage == 'trial':
        status[stage] = 'manual_only'
    elif stage == 'report':
        status[stage] = 'passed' if all(status.get(k)=='passed' for k in commands) else 'blocked'
    else:
        with (OUT/f'{stage}.log').open('w') as log:
            try:
                if stage == 'home':
                    subprocess.run([sys.executable,'-B','-m','unittest','controller.tests.test_tv_home','controller.tests.test_mesh_hci','controller.tests.test_mesh_activity','controller.tests.test_mesh_recovery'],
                                   cwd=ROOT,stdout=log,stderr=subprocess.STDOUT,check=True,timeout=30)
                subprocess.run(commands[stage],cwd=ROOT if stage=='intent' else DISPLAY,stdout=log,stderr=subprocess.STDOUT,
                               check=True,timeout=90)
                status[stage] = 'passed'
            except (OSError, subprocess.SubprocessError) as exc:
                print(exc,file=log)
                status[stage] = 'failed'
    print(stage,status[stage],flush=True)
(OUT/'review.json').write_text(json.dumps(status,indent=2)+'\n')
sys.exit(int(status['report'] != 'passed'))
