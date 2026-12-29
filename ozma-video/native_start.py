"""Measure native node/client startup inside two disposable Xvfb screens."""
import csv
import json
import os
import re
import signal
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path


def run_trial(command, env, timeout=30):
    # Bound the entire disposable display + fixture, including teardown.
    with tempfile.TemporaryDirectory(dir=env.get('TMPDIR')) as tmp, subprocess.Popen(
            command, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            env=dict(env, TMPDIR=tmp), start_new_session=True) as proc:
        try:
            stdout, stderr = proc.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            stdout, stderr = proc.communicate()
            return subprocess.CompletedProcess(command, 124, stdout, stderr + '\ntrial deadline exceeded')
        return subprocess.CompletedProcess(command, proc.returncode, stdout, stderr)


def join_stages(stdout, values):
    """Align a subscriber's decoded IDR to its physical read and encoder."""
    events = [dict((k, int(v)) for k, v in re.findall(r'(\w+)=(\d+)', line))
              for line in stdout.splitlines() if 'tick_us=' in line]
    admission, = [e for e in events if 'join_min' in e]
    seq = values['join_sequence']
    minimum = admission['join_min']
    reads = {e['read_seq']: e['tick_us'] for e in events if 'read_seq' in e}
    raw, = [e['tick_us'] for e in events if e.get('raw_seq') == seq]
    key, = [e['tick_us'] for e in events if e.get('key_seq') == seq
            and e['key_encoder'] == admission['join_encoder']]
    start = values['join_tick_us']
    assembled = start + values['join_assembled_us']
    decoded = start + values['join_decoded_us']
    if not (0 < minimum <= seq and start <= reads[minimum] <= reads[seq] <= raw <= key <= assembled <= decoded):
        raise ValueError('invalid freshness or stage order')
    preceding = max(n for n, tick in reads.items() if tick <= start)
    return dict(join_min=minimum, skipped=seq-minimum, crossed_reads=minimum-preceding-1,
                read_phase_us=start-reads[preceding], wait_read_us=reads[minimum]-start,
                skip_us=reads[seq]-reads[minimum], read_us=raw-reads[seq],
                raw_to_key_us=key-raw, delivery_us=assembled-key, decode_us=decoded-assembled)


def main():
    immediate = '--immediate' in sys.argv[3:]
    receivers = '--receivers' in sys.argv[3:]
    geometry = '1920x1080x24' if '--hd' in sys.argv[3:] else '640x480x24'
    workspace = Path(__file__).resolve().parents[1]
    binary = next((str(Path(arg.split('=', 1)[1]).resolve()) for arg in sys.argv[3:]
                   if arg.startswith('--candidate=')), None)
    if not binary:
        build = subprocess.check_output([
            'cargo', 'test', '--release', '--locked', '--offline', '-p', 'ozma-node',
            *(['--features', 'ffmpeg-avc'] if receivers or immediate else []),
            '--test', 'video_start', '--no-run', '--message-format=json',
        ], cwd=workspace, text=True)
        binary, = [a['executable'] for a in map(json.loads, build.splitlines())
                   if a.get('executable') and a['target']['name'] == 'video_start']
    fields = ['capture_us', 'convert_us', 'encode_us', 'authorized_us', 'connected_us', 'first_byte_us', 'assembled_us',
              'decoded_us', 'displayed_us', 'changed_us', 'sequence']
    results = {'standard': [], 'fast': []}
    compare_conversion = '--conversion' in sys.argv[3:]
    budget = '--budget' in sys.argv[3:]
    phase = '--phase' in sys.argv[3:]
    parallel = '--parallel-start' in sys.argv[3:]
    if receivers and not phase:
        raise SystemExit('--receivers requires --phase')
    if immediate and (not phase or receivers or parallel):
        raise SystemExit('--immediate requires --phase and includes FFmpeg and parallel startup')
    if parallel and not phase:
        raise SystemExit('--parallel-start requires --phase')
    baseline = next((str(Path(arg.split('=', 1)[1]).resolve()) for arg in sys.argv[3:]
                     if arg.startswith('--baseline=')), None)
    if baseline and (compare_conversion or budget or '--isolation' in sys.argv[3:]):
        raise SystemExit('baseline comparison uses fixed shared capture and zero retention')
    mixed = '--mixed' in sys.argv[3:] or compare_conversion or budget
    isolated = '--isolation' in sys.argv[3:] or mixed
    shared = '--shared' in sys.argv[3:] or isolated or bool(baseline) or phase
    if isolated:
        results = {'separate_principal': [], 'same_principal': []}
    if compare_conversion:
        results = {'local_i420': [], 'shared_i420': []}
    if budget:
        results = {'uncached': [], 'shared_i420': []}
    if baseline:
        results = {'baseline': [], 'candidate': []}
    if phase:
        if isolated or baseline:
            raise SystemExit('--phase runs matching and mixed viewers together; use only --hd with it')
        results = {'matching': [], 'mixed': []}
        if receivers:
            results = {'matching': [], 'ffmpeg_matching': [], 'mixed': [], 'ffmpeg_mixed': []}
            fields += ['ffmpeg_count']
        if parallel:
            results = {'matching': [], 'parallel_matching': [], 'mixed': [], 'parallel_mixed': []}
            fields += ['parallel_count']
        if receivers and parallel:
            results = {'matching': [], 'ffmpeg_parallel_matching': [], 'mixed': [], 'ffmpeg_parallel_mixed': []}
        if immediate:
            results = {'scheduled_mixed': [], 'immediate_mixed': []}
            fields += ['ffmpeg_count', 'parallel_count', 'extra_reads', 'extra_used']
        fields += ['offset_us', 'actual_delay_us', 'join_tick_us', 'join_assembled_us', 'join_min',
                   'skipped', 'crossed_reads', 'read_phase_us', 'wait_read_us', 'skip_us', 'read_us',
                   'raw_to_key_us', 'delivery_us', 'decode_us']
    if shared:
        fields += ['capture_starts', 'encoder_starts', 'join_connected_us', 'join_decoded_us', 'join_sequence', 'reserved_bytes']
    if mixed:
        fields += ['full_span', 'half_span', 'converted', 'reused', 'cpu_us', 'wall_us', 'peak_kib']
    failures = 0
    with open(sys.argv[1], 'x', newline='') as output:
        writer = csv.DictWriter(output, ['mode', 'attempt', 'status', 'x11_fallback', *fields])
        writer.writeheader()
        for i in range(int(sys.argv[2]) if len(sys.argv)>2 else 100):
            for mode in list(results)[::(-1 if i%2 else 1)]:
                env = os.environ.copy()
                env.pop('OV_PROCESS_SESSIONS', None)
                env.pop('OV_FAST', None)
                env.pop('OV_SHARED', None)
                env.pop('OV_PRIVATE_JOIN', None)
                env.pop('OV_MIXED', None)
                env.pop('OV_LOCAL_I420', None)
                env.pop('OV_ZERO_BUDGET', None)
                env.pop('OV_PHASE_US', None)
                env.pop('OV_PARALLEL_START', None)
                env.pop('OV_FFMPEG_AVC', None)
                env.pop('OV_CHURN', None)
                env.pop('OV_FANOUT', None)
                env.pop('OV_MOTION_SECONDS', None)
                env.pop('OV_MOTION_60', None)
                env.pop('OV_DROP', None)
                env.pop('OV_JOIN_BYTES', None)
                env.pop('OV_CPU_LIMIT', None)
                env.pop('OV_RSS_LIMIT', None)
                env.pop('OV_IMMEDIATE_JOIN', None)
                if mode == 'immediate_mixed':
                    env['OV_IMMEDIATE_JOIN'] = '1'
                use_ffmpeg = immediate or mode.startswith('ffmpeg_')
                use_parallel = immediate or 'parallel_' in mode
                if use_ffmpeg:
                    env['OV_FFMPEG_AVC'] = '1'
                if use_parallel:
                    env['OV_PARALLEL_START'] = '1'
                if phase:
                    # Visit twenty evenly spaced offsets in a permuted order.
                    env['OV_PHASE_US'] = str((i * 7 % 20) * 1_000_000 // 600)
                if mode == 'uncached' or baseline or phase:
                    env['OV_ZERO_BUDGET'] = '1'
                if mode == 'local_i420':
                    env['OV_LOCAL_I420'] = '1'
                if mixed or mode.endswith('mixed'):
                    env['OV_MIXED'] = '1'
                if mode == 'separate_principal':
                    env['OV_PRIVATE_JOIN'] = '1'
                if shared:
                    env['OV_SHARED'] = '1'
                if mode == 'fast' or isolated or baseline or phase:
                    env['OV_FAST'] = '1'
                run = run_trial([
                    'xvfb-run', '-a', '-s', f'-screen 0 {geometry} -screen 1 {geometry}',
                    'sh', '-c', 'OV_TEST_XVFB=$DISPLAY exec "$1" --ignored --nocapture',
                    'fixture', baseline if mode == 'baseline' else binary,
                ], env)
                values = {}
                for k, v in re.findall(r'(\w+)=(\d+)', run.stdout):
                    if k in fields:
                        # A separate pipeline also emits sequence-zero timings.
                        values.setdefault(k, int(v))
                if phase:
                    try:
                        values.update(join_stages(run.stdout, values))
                    except (KeyError, ValueError) as error:
                        print('phase trace:', error, file=sys.stderr)
                if immediate:
                    extra = [int(s) for s in re.findall(r'extra_seq=(\d+)', run.stdout)]
                    values['extra_reads'] = len(extra)
                    values['extra_used'] = int(values.get('join_sequence') in extra)
                if parallel or immediate:
                    values['parallel_count'] = run.stdout.count('parallel_start=1')
                if receivers or immediate:
                    values['ffmpeg_count'] = run.stdout.count('ffmpeg_avc=1')
                ok = run.returncode == 0 and len(values) == len(fields)
                if immediate:
                    ok = ok and values['extra_reads'] <= int(mode == 'immediate_mixed')
                if receivers or immediate:
                    ok = ok and values['ffmpeg_count'] == (2 if use_ffmpeg else 0)
                if parallel or immediate:
                    expected = values.get('encoder_starts') if use_parallel else 0
                    ok = ok and values['parallel_count'] == expected
                status = 'ok' if ok else 'timeout' if run.returncode == 124 else 'failed'
                writer.writerow(dict(values, mode=mode, attempt=i, status=status,
                                     x11_fallback=run.stdout.count('x11_fallback=1')))
                output.flush()
                if ok:
                    results[mode].append(values)
                else:
                    failures += 1
                    print(mode, i, 'failed', run.returncode, 'missing', sorted(set(fields)-values.keys()), file=sys.stderr)
                    print(run.stdout[-1000:], file=sys.stderr)
                    print(run.stderr[-600:], file=sys.stderr)
    for mode, rows in results.items():
        print(mode, len(rows), 'successful starts')
        if rows:
            for field in fields:
                times = sorted(r[field] for r in rows)
                print(field, 'median', statistics.median(times), 'p95', times[(95*len(times)-1)//100])
    if failures:
        raise SystemExit(f'{failures} failed starts')


if __name__ == '__main__':
    main()
