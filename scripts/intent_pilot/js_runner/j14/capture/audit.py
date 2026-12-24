"""Persist the unmodified J12 timeline decision, including strict failures."""
import subprocess
import sys

from run_capture import HERE, OUT, PLAN, capture, check, read


def main():
    plan = read(PLAN)
    before = check(plan)
    digest = capture.sha256_file(PLAN)
    capture.verify_frozen(digest, PLAN.read_bytes(), OUT)
    if read(OUT / 'run_summary.json')['order'] != plan['order']:
        raise SystemExit('order mismatch')
    files = [f'results/{arm}/report.json' for arm in plan['order']]
    for arm, path in zip(plan['order'], files):
        report = read(HERE / path)
        if (report['arm'] != arm or report['j14_arm'] != arm or report['node_options'] != []
                or report['j14_policy'] != 'default' or report['j14_plan_sha256'] != digest):
            raise SystemExit('unexpected audit input')
    proc = subprocess.run([capture.TIMELINE_BIN, *files], cwd=HERE, capture_output=True, timeout=180)
    if proc.returncode not in (0, 1):
        raise SystemExit(f'timeline execution error {proc.returncode}')
    dest = OUT / 'audits'
    dest.mkdir(exist_ok=True)
    result = dest / 'D1_D2.json'
    result.write_bytes(proc.stdout)
    doc = read(result)
    summary = dict(default_first_order=plan['order'], inputs=files,
                   input_sha256=[capture.sha256_file(HERE / path) for path in files],
                   tool_sha256=capture.sha256_file(capture.TIMELINE_BIN),
                   output_sha256=capture.sha256_file(result), exit_status=proc.returncode,
                   status=doc['status'], pins_before=before, pins_after=check(plan))
    capture.write_json(dest / 'audit_summary.json', summary)
    print('D1 D2:', doc['status'], 'exit', proc.returncode)
    return proc.returncode


if __name__ == '__main__':
    sys.exit(main())
