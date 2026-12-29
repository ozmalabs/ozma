"""Run the editable TV Home review DAG. Only fixed local checks are executable."""
from concurrent.futures import ThreadPoolExecutor, wait, FIRST_COMPLETED
import argparse
from graphlib import TopologicalSorter
import json
import os
import tempfile
from pathlib import Path
import subprocess
import sys
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[3]
DISPLAY = ROOT / 'web/display'
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('output',type=Path)
parser.add_argument('--rust',action='store_true',help='Include offline IR compiler and native receiver tests in the motion gate')
args = parser.parse_args()
OUT = args.output.resolve()
OUT.mkdir(parents=True, exist_ok=True)
SEEK_STATES = ('live','fallback','preview','chapter','pending','confirmed','denied','unknown','reconciled')
CONTROL_STATES = ('light-live','light-start','light-moving','light-preview','light-pending','light-confirmed',
                  'timer-live','timer-preview','timer-preset','timer-pending')
commands = {
    'participation': [sys.executable,'-B','-m','unittest','controller.tests.test_activity_participation'],
    'materials': ['node','--test','interaction-motion.test.mjs'],
    'accessibility': [sys.executable,'-B','tv-home/check_accessibility.py',str(OUT)],
    'exploration': [sys.executable,'-B','-m','unittest','controller.tests.test_media_exploration'],
    'lifetime': [sys.executable,'-B','-m','unittest','controller.tests.test_activity_lifetime'],
    'professional': [sys.executable,'-B','workspace/check.py',str(OUT)],
    'feedback': ['node','--test','tv-home/feedback.test.mjs','tv-home/preferences.test.mjs','tv-home/discovery.test.mjs'],
    'identity': [sys.executable,'-B','-m','unittest','controller.tests.test_mesh_activity','controller.tests.test_mesh_recovery'],
    'hierarchy': ['node','--test','interaction-composition.test.mjs','tv-home/manipulation.test.mjs'],
    'workspace': [sys.executable,'-B','tv-home/check_workspace.py',str(OUT)],
    'experiences': [sys.executable,'-B','tv-home/check_experiences.py',str(OUT), *(['--rust'] if args.rust else [])],
    'extraction': [sys.executable,'-B','-m','unittest','controller.tests.test_media_frame_extraction'],
    'execution': [sys.executable,'-B','-m','unittest','controller.tests.test_media_execution'],
    'transport': [sys.executable,'-B','-m','unittest','controller.tests.test_media_continuity'],
    'assets': [sys.executable,'-B','-m','unittest','controller.tests.test_media_preview_assets'],
    'choices': [sys.executable,'-B','-m','unittest','controller.tests.test_media_choices','controller.tests.test_media_display','controller.tests.test_ozma_media_representations'],
    'continuity': [sys.executable,'-B','-m','unittest','controller.tests.test_mesh_manipulation'],
    'motion': ['node','--test','interaction-appearance.test.mjs'],
    'workbench': [sys.executable,'-B','interaction-workbench/check.py',str(OUT)],
    'intent': [sys.executable,'-B','-m','unittest','controller.tests.test_mesh_intent','controller.tests.test_mesh_owner','controller.tests.test_ozma_media','controller.tests.test_ozma_media_links','controller.tests.test_media_presentation','controller.tests.test_ozma_media_timeline'],
    'discovery': ['node','--test','tv-home/discovery.test.mjs'],
    'catalog': ['node','--test', *sorted(p.name for p in DISPLAY.glob('appliance-*.test.mjs'))],
    'outcomes': ['node','--test','tv-home/outcomes.test.mjs','tv-home/preferences.test.mjs','interaction-review.test.mjs'],
    'home': [sys.executable,'-B','tv-home/check.py',str(OUT)],
    'handoff': [sys.executable,'-B','appliance-catalog-demo/check_firefox.py',str(OUT)],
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
if deps['report'] != {'experiences'} or not {'home','professional','lifetime','feedback'} <= deps['experiences']:
    raise ValueError('Reference experiences require all integrated surfaces before report generation')
ancestors = {}
for stage in TopologicalSorter(deps).static_order():
    ancestors[stage] = deps[stage].union(*(ancestors[key] for key in deps[stage]))
if ancestors['report'] != set(commands):
    raise ValueError('Every automated check must feed the report')

def run(stage):
    with (OUT/f'{stage}.log').open('w') as log:
        try:
            if stage == 'materials':
                subprocess.run([sys.executable,'-B','tv-home/check_materials.py',str(OUT)],cwd=DISPLAY,
                               stdout=log,stderr=subprocess.STDOUT,check=True,timeout=60)
            if stage == 'motion':
                subprocess.run([sys.executable,'-B','-m','unittest','controller.tests.test_mesh_presentation','controller.tests.test_activity_readings'],
                               cwd=ROOT,stdout=log,stderr=subprocess.STDOUT,check=True,timeout=30)
                subprocess.run([sys.executable,'-B','tv-home/check_projection.py',str(OUT)],cwd=DISPLAY,
                               stdout=log,stderr=subprocess.STDOUT,check=True,timeout=45)
                if args.rust:
                    for cwd,targets in [(ROOT,['-p','ozma-media']), (ROOT,['-p','ozma-api','--test','ozma_media']),
                                        (ROOT,['-p','ozma-display-ir','--test','interaction_motion','--test','interaction_appearance','--test','interaction_composition','--test','activity_art','--test','activity_readings']),
                                        (ROOT/'ozma-appliance-native',[])]:
                        subprocess.run(['cargo','test','--offline','--locked','-j','1',*targets],
                                       cwd=cwd,stdout=log,stderr=subprocess.STDOUT,check=True,timeout=600)
                    native = ROOT/'ozma-appliance-native'
                    from PIL import Image
                    with tempfile.TemporaryDirectory(dir=OUT) as temp:
                        directory = Path(temp)
                        sys.path.insert(0,str(ROOT))
                        from controller.tests.test_media_choices import offline_fixture, WORK, NOW, REQUEST
                        choices,_,_,_=offline_fixture(temp)
                        view=choices.project('alice',WORK,REQUEST,at=NOW)
                        (directory/'choices.json').write_text(json.dumps(view))
                        (directory/'feature.png').write_bytes((DISPLAY/'tv-home/chapter-4.png').read_bytes())
                        subprocess.run(['cargo','test','--offline','--locked','-j1','--bin','ozma-appliance-native',
                                        'picker_screenshots','--','--ignored'],cwd=native,
                            env={**os.environ,'OZMA_PICKER_DIR':temp},stdout=log,stderr=subprocess.STDOUT,check=True,timeout=180)
                        submitted=json.loads((directory/'submitted.json').read_text())
                        result=choices.submit('alice',WORK,REQUEST,submitted,at=NOW)
                        if result is None or (result.audio_track_id,result.subtitle_track_id)!=('private-a','private-a'):
                            return 'failed'
                        print('Native picker submission matched the scoped catalogue',file=log)
                        for name in ('feature','picker'):
                            with Image.open(directory/f'{name}.ppm') as frame:
                                if frame.size != (1280,720): return 'failed'
                                frame.save(OUT/f'native-options-{name}.png')
                        for name,i in [('preview',3),('chapter',4)]:
                            (directory/f'{name}.png').write_bytes((DISPLAY/f'tv-home/chapter-{i}.png').read_bytes())
                        subprocess.run(['cargo','test','--offline','--locked','-j1','seek_preview_screenshots','--','--ignored'],
                            cwd=native,env={**os.environ,'OZMA_SEEK_PREVIEW_DIR':temp},stdout=log,
                            stderr=subprocess.STDOUT,check=True,timeout=180)
                        frames=set()
                        for name in SEEK_STATES:
                            with Image.open(directory/f'{name}.ppm') as frame:
                                if frame.size != (1280,720): return 'failed'
                                frames.add(frame.tobytes())
                                frame.save(OUT/f'native-seek-{name}.png')
                        if len(frames)!=len(SEEK_STATES): return 'failed'
                        frames.clear()
                        for name in CONTROL_STATES:
                            with Image.open(directory/f'{name}.ppm') as frame:
                                if frame.size != (1280,720): return 'failed'
                                frames.add(frame.tobytes())
                                frame.save(OUT/f'native-{name}.png')
                        if len(frames)!=len(CONTROL_STATES): return 'failed'
                    build = subprocess.run(['cargo','build','--offline','--locked','-j','1','--message-format=json'],
                                           cwd=native,stdout=subprocess.PIPE,stderr=log,check=True,timeout=600,text=True)
                    binary = next(item['executable'] for item in map(json.loads,build.stdout.splitlines())
                                  if item.get('executable') and item['target']['name']=='ozma-appliance-native')
                    subprocess.run([sys.executable,'-B','tv-home/check_native_appearance.py',binary,str(OUT)],
                                   cwd=DISPLAY,stdout=log,stderr=subprocess.STDOUT,check=True,timeout=60)
            if stage == 'home':
                subprocess.run([sys.executable,'-B','-m','unittest','controller.tests.test_tv_home','controller.tests.test_mesh_hci'],
                               cwd=ROOT,stdout=log,stderr=subprocess.STDOUT,check=True,timeout=30)
            # Intent includes durable SQLite catalogue and concurrent-writer
            # fixtures. Keep their disk budget separate from browser deadlines.
            controller = stage in ('participation','exploration','lifetime','identity','intent','choices','assets','continuity','extraction','execution','transport')
            subprocess.run(commands[stage],cwd=ROOT if controller else DISPLAY,stdout=log,stderr=subprocess.STDOUT,
                           check=True,timeout=240 if controller else 90)
            return 'passed'
        except (OSError, subprocess.SubprocessError, ValueError, StopIteration) as exc:
            print(exc,file=log)
            return 'failed'


def report():
    """A portable side-by-side review of synthetic fixtures; no network or scripts."""
    contents = ['''<!doctype html><html lang="en"><meta charset="utf-8">
    <meta name="viewport" content="width=device-width,initial-scale=1">
    <title>Ozma · Interaction review</title><style>
    body{margin:4vw;background:#101319;color:#f2f4f9;font:16px/1.5 system-ui}
    main{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,320px),1fr));gap:2vw}
    img{width:100%;display:block}a{color:#8aebcf}h2{margin-top:2em}
    </style><h1>Ozma · Interaction review</h1>
    <p>Synthetic fixtures. Compare composition at rest. Still and fluid should share a resting design.
    Open an image for full resolution.</p>''']
    contents.append('<p>Motion, appearance and composition: controller and browser' +
                    (' plus Rust IR and native receiver tests.' if args.rust else ' only. Rust checks omitted.') + '</p>')
    contents.append('<h2>Reference experiences</h2><main>')
    for item in json.loads((OUT/'experiences.json').read_text()):
        contents.append(f"<section><h3>{item['name']}</h3><p>{item['question']}</p>")
        for image in item['frames']:
            contents.append(f'<a href="{image}.png"><img src="{image}.png" alt="{image}"></a>')
        contents.append('</section>')
    contents.append('</main>')
    for surface in ('home','workbench'):
        contents.append(f'<h2>{surface.title()}</h2><main>')
        for design in ('baseline','still','fluid'):
            file = f'{surface}-{design}.png'
            if not (OUT/file).is_file():
                print('Missing comparison image:',file)
                return 'failed'
            contents.append(f'<section><h3>{design.title()}</h3><a href="{file}"><img src="{file}" alt="{surface} {design}"></a></section>')
        contents.append('</main>')
    contents.append('<h2>Same activities, different appearance</h2><main>')
    for look in ('evening','studio','arcade','grid'):
        name = f'look-{look}.png'
        if not (OUT/name).is_file():
            return 'failed'
        contents.append(f'<section><h3>{look.title()}</h3><a href="{name}"><img src="{name}" alt="{look}"></a></section>')
    if args.rust:
        contents.append('</main><h2>Native receiver · same activity layout</h2><main>')
        for look in ('evening','studio','arcade','grid','reading','reading-result'):
            name = f'native-{look}.png'
            if not (OUT/name).is_file():
                return 'failed'
            contents.append(f'<section><h3>{look.title()}</h3><a href="{name}"><img src="{name}" alt="{look}"></a></section>')
    contents.append('</main><h2>Activity artwork</h2><main>')
    for motif in ('cinema','audio','workspace','lighting','play','time','fallback','off'):
        for surface in (('home','native') if args.rust else ('home',)):
            name = f'{surface}-art-{motif}.png' if motif!='off' else f'{surface}-text-only.png'
            if not (OUT/name).is_file():
                return 'failed'
            label = f'{motif.title()} · {surface}'
            contents.append(f'<section><h3>{label}</h3><a href="{name}"><img src="{name}" alt="{label}"></a></section>')
    contents.append('</main><h2>Typed activity readings</h2>')
    for kind in ('remaining','brightness','progress'):
        for surface in (('browser','native') if args.rust else ('browser',)):
            contents.append(f'<h3>{kind.title()} · {surface}</h3><main>')
            for value in (0,50,100):
                name = f'{surface}-{kind}-{value}.png'
                if not (OUT/name).is_file(): return 'failed'
                contents.append(f'<section><h4>{value}%</h4><a href="{name}"><img src="{name}" alt="{kind} {value}%"></a></section>')
            contents.append('</main>')
    contents.append('<h2>OzmaMedia · associated artwork</h2><main>')
    for key in ('film','music'):
        for surface in (('home','browser','native') if args.rust else ('home','browser')):
            name=f'{surface}-media-{key}'
            if not (OUT/f'{name}.png').is_file(): return 'failed'
            contents.append(f'<section><h3>{name}</h3><a href="{name}.png"><img src="{name}.png" alt="{name}"></a></section>')
    if not (OUT/'browser-dial-motion.webp').is_file(): return 'failed'
    contents.append('</main><h2>Intent UI · controls and playback</h2>'
                    '<a href="browser-dial-motion.webp">Play dial opening and return · sampled Firefox frames</a><main>')
    native_options = ['native-options-feature','native-options-picker'] if args.rust else []
    if args.rust: native_options.extend('native-'+name for name in CONTROL_STATES)
    for name in ['edition-tracks','browser-dial-expansion','browser-light-dial','browser-timer-dial','browser-timer-preset']+native_options+(['native-seek-'+k for k in SEEK_STATES] if args.rust else []):
        if not (OUT/f'{name}.png').is_file(): return 'failed'
        contents.append(f'<section><h3>{name}</h3><a href="{name}.png"><img src="{name}.png" alt="{name}"></a></section>')
    contents.append('</main><h2>Direct adjustment</h2><main>')
    for name in ('seek-preview','seek-confirmed','timer','adjust-preview','adjust-accepted','adjust-confirmed','adjust-rejected','adjust-uncertain'):
        if not (OUT/f'{name}.png').is_file(): return 'failed'
        contents.append(f'<section><h3>{name}</h3><a href="{name}.png"><img src="{name}.png" alt="{name}"></a></section>')
    contents.append('</main><h2>Composition and privacy</h2><main>')
    for name,label in [('my-home','Composition settings'),('shared-selection','Shared selection')]:
        if not (OUT/f'{name}.png').is_file():
            return 'failed'
        contents.append(f'<section><h3>{label}</h3><a href="{name}.png"><img src="{name}.png" alt="{label}"></a></section>')
    contents.append('</main><h2>Interaction details</h2><main>')
    for name,label in [('home-reveal','Home · reveal'),('workbench-reveal','Workbench · reveal'),
                       ('workbench-pending','Request pending'),('workbench-rejected','Request rejected')]:
        if not (OUT/f'{name}.png').is_file():
            return 'failed'
        contents.append(f'<section><h3>{label}</h3><a href="{name}.png"><img src="{name}.png" alt="{label}"></a></section>')
    contents.append('''</main><p><a href="interaction.json">Home focus and frame samples</a> ·
    <a href="workbench-shared.png">Shared workbench</a> · <a href="review.json">Stage results</a></p>
    <p>Browser scheduling samples do not measure physical display latency or user preference.</p></html>''')
    if not all((OUT/name).is_file() for name in ('interaction.json','workbench-shared.png')):
        return 'failed'
    (OUT/'index.html').write_text('\n'.join(contents),encoding='utf-8')
    return 'passed'


status = {}
graph = TopologicalSorter(deps)
graph.prepare()
pending = {}
def finish(stage,result):
    status[stage] = result
    print(stage,result,flush=True)
    graph.done(stage)


with ThreadPoolExecutor(max_workers=2) as pool:
    while graph.is_active():
        for stage in graph.get_ready():
            if any(status[k] != 'passed' for k in deps[stage]):
                finish(stage,'blocked')
            elif stage == 'trial':
                finish(stage,'manual_only')
            elif stage == 'report':
                finish(stage,report() if all(status.get(k)=='passed' for k in commands) else 'blocked')
            else:
                pending[pool.submit(run,stage)] = stage
        if pending:
            completed,_ = wait(pending,return_when=FIRST_COMPLETED)
            for task in completed:
                finish(pending.pop(task),task.result())
(OUT/'review.json').write_text(json.dumps(status,indent=2)+'\n')
sys.exit(int(status['report'] != 'passed'))
