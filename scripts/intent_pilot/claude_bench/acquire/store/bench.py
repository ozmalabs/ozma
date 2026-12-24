#!/usr/bin/env python3
"""Measure pack-store incremental reuse vs whole reacquisition.

The source tree is copied into a disposable directory.  Real hook sources from
/tmp/opencode/claude-code-bench/mods are hashed and pinned by pack-store; the
artifact bytes are a deterministic manifest derived from the file checksums so
the measurement isolates store verification/invalidation from esbuild.  No
upstream file is written.
"""

import argparse
import hashlib
import json
import shutil
import statistics
import subprocess
import tempfile
from pathlib import Path
from time import perf_counter

HERE = Path(__file__).resolve().parent
APPS = ['diff', 'easel', 'agents-md', 'telemetry']
SHARED_REL = 'mods/types/claude-code.d.ts'
DIFF_LEAF_REL = 'mods/diff/hooks/views/layout/cell-width/first-wide-point/first-wide-point.ts'


def digest(data):
    return hashlib.sha256(data).hexdigest()


def timed_ms(start):
    return round((perf_counter() - start) * 1000.0, 3)


def run_text(cmd, cwd=None):
    return subprocess.check_output(cmd, cwd=cwd, text=True).strip()


class Resident:
    def __init__(self, binary, cache):
        self.proc = subprocess.Popen(
            [str(binary), str(cache)],
            text=True,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )

    def request(self, payload):
        assert self.proc.stdin is not None and self.proc.stdout is not None
        self.proc.stdin.write(json.dumps(payload, separators=(',', ':')) + '\n')
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        if not line:
            error = self.proc.stderr.read() if self.proc.stderr else ''
            raise RuntimeError(f'pack-store closed stdout: {error[:400]}')
        response = json.loads(line)
        if not response.get('ok'):
            raise RuntimeError(f'pack-store error: {response}')
        return response

    def close(self):
        assert self.proc.stdin is not None
        self.proc.stdin.close()
        status = self.proc.wait(timeout=20)
        error = self.proc.stderr.read() if self.proc.stderr else ''
        if status != 0:
            raise RuntimeError(f'pack-store exit {status}: {error[:400]}')


def closure_for(root, app):
    hooks = root / 'mods' / app / 'hooks'
    files = sorted(str(path.relative_to(root)) for path in hooks.rglob('*') if path.is_file())
    shared = root / SHARED_REL
    if shared.is_file():
        files = sorted(set(files) | {SHARED_REL})
    return files


def make_artifact(root, app, files, recipe, kind):
    rows = []
    total = 0
    for relative in files:
        data = (root / relative).read_bytes()
        total += len(data)
        rows.append([relative, len(data), digest(data)])
    payload = {
        'app': app,
        'recipe': recipe,
        'kind': kind,
        'bytes': total,
        'inputs': rows,
    }
    return (json.dumps(payload, sort_keys=True, separators=(',', ':')) + '\n').encode(), total


def make_request(op, app, root, files, recipe, artifact=None):
    request = {
        'op': op,
        'app': app,
        'root': str(root),
        'entry': f'mods/{app}/hooks/register.ts',
        'files': files,
        'recipe': recipe,
    }
    if artifact is not None:
        request['artifact'] = str(artifact)
    return request


def verify_hits(proc, specs, expected_hits, label):
    for app, spec in specs.items():
        response = proc.request(spec)
        expected = expected_hits[app]
        if response['hit'] != expected:
            raise RuntimeError(f'{label}: {app} hit={response["hit"]} expected {expected}')
        if expected and not Path(response['path']).is_file():
            raise RuntimeError(f'{label}: {app} cached path missing')


def round_spec(root, apps, files_by_app, recipe):
    return {
        app: make_request(
            'lookup',
            app,
            root,
            files_by_app[app],
            recipe,
        )
        for app in apps
    }


def measure(binary, source, repeats):
    with tempfile.TemporaryDirectory(prefix='pack-store-bench-', dir='/tmp/opencode') as temp_name:
        base = Path(temp_name)
        work = base / 'work'
        shutil.copytree(source, work / 'mods')
        recipe = 'bench/1:' + digest(binary.read_bytes())
        files_by_app = {app: closure_for(work, app) for app in APPS}
        source_counts = {
            app: {
                'files': len(files_by_app[app]),
                'bytes': sum((work / rel).stat().st_size for rel in files_by_app[app]),
            }
            for app in APPS
        }
        leaf_a_original = (work / DIFF_LEAF_REL).read_bytes()
        if b'0x0300' not in leaf_a_original:
            raise RuntimeError('unexpected diff leaf source')

        cold_samples = []
        restart_samples = []
        warm_samples = []
        reuse_samples = []
        incremental_samples = []
        incremental_one_pack_samples = []
        all_lookup_after_change_samples = []
        whole_samples = []
        invalidation = {}

        for trial in range(repeats):
            trial_root = base / f'trial-{trial}'
            shutil.copytree(work, trial_root)
            # Every trial starts from the unchanged copy of the real leaf.
            (trial_root / DIFF_LEAF_REL).write_bytes(leaf_a_original)

            artifacts_dir = base / f'artifacts-{trial}'
            artifacts_dir.mkdir()
            artifact_paths = {}
            for app in APPS:
                payload, _ = make_artifact(
                    trial_root, app, files_by_app[app], recipe, f'v1-{trial}'
                )
                path = artifacts_dir / f'{app}-v1.js'
                path.write_bytes(payload)
                artifact_paths[app] = path

            old_root = base / f'old-{trial}'
            shutil.copytree(trial_root, old_root)

            cache = base / f'cache-{trial}'
            # Cold install: durable checksum packs plus catalog from empty.
            start = perf_counter()
            proc = Resident(binary, cache)
            cold_paths = {}
            for app in APPS:
                response = proc.request(
                    make_request(
                        'install',
                        app,
                        trial_root,
                        files_by_app[app],
                        recipe,
                        artifact_paths[app],
                    )
                )
                cold_paths[app] = response['path']
            proc.close()
            cold_samples.append(timed_ms(start))

            # Restart: load persistent JSONL catalog and verify all closures.
            start = perf_counter()
            proc = Resident(binary, cache)
            verify_hits(
                proc,
                round_spec(trial_root, APPS, files_by_app, recipe),
                {app: True for app in APPS},
                'restart',
            )
            restart_samples.append(timed_ms(start))

            # Warm resident: repeated lookups in the same process.
            warm_rounds = []
            for _ in range(5):
                start = perf_counter()
                verify_hits(
                    proc,
                    round_spec(trial_root, APPS, files_by_app, recipe),
                    {app: True for app in APPS},
                    'warm',
                )
                warm_rounds.append(timed_ms(start))
            warm_samples.append(statistics.median(warm_rounds))

            # Snapshot reuse: same content closure at a different root path.
            start = perf_counter()
            verify_hits(
                proc,
                round_spec(old_root, APPS, files_by_app, recipe),
                {app: True for app in APPS},
                'snapshot-reuse',
            )
            reuse_samples.append(timed_ms(start))
            proc.close()

            # Changed leaf: only diff's closure changes.
            new_leaf = leaf_a_original.replace(b'0x0300', b'0x02ff')
            if new_leaf == leaf_a_original:
                new_leaf = leaf_a_original + b'// changed\n'
            (trial_root / DIFF_LEAF_REL).write_bytes(new_leaf)
            old_artifact = artifact_paths['diff']
            new_payload, _ = make_artifact(
                trial_root, 'diff', files_by_app['diff'], recipe, f'v2-{trial}'
            )
            new_artifact = artifacts_dir / 'diff-v2.js'
            new_artifact.write_bytes(new_payload)

            # Incremental: one changed leaf, lookup all closures, install one.
            proc = Resident(binary, cache)
            all_lookup_start = perf_counter()
            responses = {}
            for app in APPS:
                spec = make_request('lookup', app, trial_root, files_by_app[app], recipe)
                responses[app] = proc.request(spec)
            all_lookup_ms = timed_ms(all_lookup_start)
            all_lookup_after_change_samples.append(all_lookup_ms)
            expected_hit = {app: app != 'diff' for app in APPS}
            for app, response in responses.items():
                if response['hit'] != expected_hit[app]:
                    raise RuntimeError(f'incremental hit mismatch for {app}: {response}')
            # If a caller's DAG already tells it only diff is affected, it can
            # skip verifying the other closures and reacquire just diff.
            single_start = perf_counter()
            diff_spec = make_request('lookup', 'diff', trial_root, files_by_app['diff'], recipe)
            diff_miss = proc.request(diff_spec)
            if diff_miss['hit']:
                raise RuntimeError('changed diff leaf unexpectedly hit')
            install_start = perf_counter()
            installed = proc.request(
                make_request(
                    'install',
                    'diff',
                    trial_root,
                    files_by_app['diff'],
                    recipe,
                    new_artifact,
                )
            )
            incremental_one_pack_samples.append(timed_ms(single_start))
            install_diff_ms = timed_ms(install_start)
            if not installed.get('installed'):
                raise RuntimeError('incremental diff install did not install')
            incremental_samples.append(round(all_lookup_ms + install_diff_ms, 3))
            # The old pinned pack remains reusable by another unchanged root.
            old_hit = proc.request(
                make_request('lookup', 'diff', old_root, files_by_app['diff'], recipe)
            )
            if (
                not old_hit['hit']
                or old_hit['path'] != cold_paths['diff']
                or Path(old_hit['path']).read_bytes() != old_artifact.read_bytes()
            ):
                raise RuntimeError('old pinned diff pack was not reused')
            proc.close()

            # Whole: reacquire every app in a fresh cache after the leaf change.
            whole_cache = base / f'whole-cache-{trial}'
            start = perf_counter()
            whole_proc = Resident(binary, whole_cache)
            for app in APPS:
                artifact = new_artifact if app == 'diff' else artifact_paths[app]
                whole_proc.request(
                    make_request(
                        'install',
                        app,
                        trial_root,
                        files_by_app[app],
                        recipe,
                        artifact,
                    )
                )
            whole_proc.close()
            whole_samples.append(timed_ms(start))

        # Shared leaf invalidation closure check (outside timing).
        shared_work = base / 'shared-work'
        shutil.copytree(work, shared_work)
        shared_cache = base / 'shared-cache'
        proc = Resident(binary, shared_cache)
        for app in APPS:
            payload, _ = make_artifact(shared_work, app, files_by_app[app], recipe, 'shared-v1')
            path = base / f'shared-{app}-v1.js'
            path.write_bytes(payload)
            proc.request(make_request('install', app, shared_work, files_by_app[app], recipe, path))
        verify_hits(
            proc,
            round_spec(shared_work, APPS, files_by_app, recipe),
            {app: True for app in APPS},
            'shared-before',
        )
        with (shared_work / SHARED_REL).open('ab') as handle:
            handle.write(b'\n// benchmark shared leaf change\n')
        verify_hits(
            proc,
            round_spec(shared_work, APPS, files_by_app, recipe),
            {app: False for app in APPS},
            'shared-after',
        )
        proc.close()

        invalidation = {
            'changed_leaf': DIFF_LEAF_REL,
            'affected_apps': ['diff'],
            'unaffected_apps': ['easel', 'agents-md', 'telemetry'],
            'all_lookup_after_change_ms': all_lookup_after_change_samples,
            'shared_leaf': SHARED_REL,
            'shared_leaf_affected_apps': list(APPS),
            'old_pinned_pack_reused': True,
            'snapshot_different_root_reused': True,
        }

        def summary(samples):
            return {
                'samples_ms': samples,
                'median_ms': round(statistics.median(samples), 3),
            }

        incremental = summary(incremental_samples)
        incremental_one = summary(incremental_one_pack_samples)
        whole = summary(whole_samples)
        result = {
            'schema': 1,
            'binary_sha256': digest(binary.read_bytes()),
            'source': str(source),
            'source_revision': run_text(
                ['git', '-C', str(source.parent), 'rev-parse', 'HEAD']
            ),
            'source_clean_before': run_text(
                ['git', '-C', str(source.parent), 'status', '--porcelain']
            ) == '',
            'disposable_copy': True,
            'artifact_kind': 'deterministic checksum manifest over real hook sources',
            'recipe': recipe,
            'apps': {
                app: {'entry': f'mods/{app}/hooks/register.ts', **source_counts[app]}
                for app in APPS
            },
            'repeats': repeats,
            'measurements': {
                'cold_install_all': summary(cold_samples),
                'restart_lookup_all': summary(restart_samples),
                'warm_resident_lookup_all': summary(warm_samples),
                'snapshot_reuse_lookup_all': summary(reuse_samples),
                'incremental_all_verified_after_leaf_change': incremental,
                'incremental_one_pack_after_leaf_change': incremental_one,
                'whole_after_leaf_change': whole,
                'incremental_all_verified_vs_whole_ms_ratio': round(
                    incremental['median_ms'] / whole['median_ms'], 4
                ),
                'incremental_one_pack_vs_whole_ms_ratio': round(
                    incremental_one['median_ms'] / whole['median_ms'], 4
                ),
            },
            'invalidation': invalidation,
        }
        result['source_clean_after'] = run_text(
            ['git', '-C', str(source.parent), 'status', '--porcelain']
        ) == ''
        return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=HERE / 'target/release/pack-store')
    parser.add_argument(
        '--source',
        type=Path,
        default=Path('/tmp/opencode/claude-code-bench/mods'),
    )
    parser.add_argument('--output', type=Path, default=HERE / 'evidence/benchmark.json')
    parser.add_argument('--repeats', type=int, default=3)
    args = parser.parse_args()
    binary = args.binary.resolve()
    source = args.source.resolve()
    if not binary.is_file():
        raise SystemExit(f'missing binary: {binary}')
    if not (source / 'diff/hooks/register.ts').is_file():
        raise SystemExit(f'missing real source tree: {source}')
    result = measure(binary, source, args.repeats)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps(result['measurements'], indent=2))
    print(json.dumps(result['invalidation'], indent=2))


if __name__ == '__main__':
    main()
