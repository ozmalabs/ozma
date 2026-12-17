#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""C5 gate driver: import → export → import → export on every fixture.

    c5_gate.py BINARY CONTROLLER_SRC C0_REPO WORK

Fixtures: two controller directories written by the Python controller's own
modules (make_fixture.py: every core field; the second with nodes_meta.json
in unsorted insertion order) and the final state of each C0 scenario
(capture_c0.py). For each fixture F:

1. `state import --from F --state S1` succeeds; a second run reports
   `unchanged` and writes nothing;
2. `state export --state S1 --to E1`; `state import --from E1 --state S2`;
   `state export --state S2 --to E2`;
3. E1 and E2 are byte-identical trees (modes included);
4. python_check.py F E2: the Python loaders load E2 as F, and every
   Python-written file is byte-identical (nodes_meta.json is compared after
   loading for the unsorted fixture: the core lists node IDs sorted);
5. S1 and S2: every file 0600, every directory 0700; E1: 0600/0700 except
   nodes_meta.json 0644 (Python's mode);
6. no command output contains a node token, a password hash, the master
   key, the JWT key ciphertext or a PEM private key from F.

Writes WORK/report.md and exits 1 on any failure. Must run in a network
namespace without access to a running controller (run_gate.sh uses
unshare -rn); binds nothing.
"""
import base64
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

binary, controller, c0, work = sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]), Path(sys.argv[4])
here = Path(__file__).resolve().parent
py = sys.executable
env = {k: v for k, v in os.environ.items() if not k.startswith("OZMA_")}
ZK_PASSWORD = "c5 fixture key store password"

if work.exists():
    shutil.rmtree(work)
work.mkdir(parents=True)
fixtures = work / "fixtures"
fixtures.mkdir()
subprocess.run([py, here / "make_fixture.py", controller, fixtures / "python-all-fields"], check=True, env=env, stdout=subprocess.DEVNULL)
subprocess.run([py, here / "make_fixture.py", controller, fixtures / "python-unsorted-meta", "--unsorted-meta"], check=True, env=env, stdout=subprocess.DEVNULL)
subprocess.run([py, here / "capture_c0.py", c0, controller, fixtures / "c0"], check=True, env=env, stdout=subprocess.DEVNULL)
cases = [fixtures / "python-all-fields", fixtures / "python-unsorted-meta"] + sorted((fixtures / "c0").iterdir())


def run(*args):
    p = subprocess.run([binary, "state", *map(str, args)], capture_output=True, text=True, env=env)
    return p.returncode, p.stdout, p.stderr


def tree(root):
    out = {}
    for p in sorted(root.rglob("*")):
        st = p.lstat()
        out[str(p.relative_to(root))] = (st.st_mode & 0o777, None if p.is_dir() else p.read_bytes())
    return out


def secrets_of(f):
    s = []
    if (f / "node_tokens.json").exists():
        d = json.loads((f / "node_tokens.json").read_text())
        s += [e["token"] for e in d.get("nodes", {}).values()]
    if (f / "users.json").exists():
        s += [u["password_hash"] for u in json.loads((f / "users.json").read_text())["users"] if u.get("password_hash")]
    m = (f / "state/controller-master.key").read_bytes()
    s += [m.hex(), base64.b64encode(m).decode(), base64.urlsafe_b64encode(m).decode().rstrip("=")]
    s.append(json.loads((f / "state/controller-jwt.key").read_text())["ct"])
    for k in (f / "mesh_ca").glob("*.key.pem") if (f / "mesh_ca").exists() else []:
        s.append(k.read_text().splitlines()[1])
    return [x for x in s if len(x) >= 16]


rows = []
fail = 0
for f in cases:
    name = f.name if f.parent == fixtures else f"c0/{f.name}"
    d = work / "runs" / name
    s1, e1, s2, e2 = d / "s1", d / "e1", d / "s2", d / "e2"
    d.mkdir(parents=True)
    res = {}
    outputs = []
    rc, out, err = run("import", "--from", f, "--state", s1)
    outputs += [out, err]
    report = json.loads(out) if rc == 0 else {}
    res["import"] = rc == 0 and report.get("result") == "imported"
    before = tree(s1) if s1.exists() else {}
    rc, out, err = run("import", "--from", f, "--state", s1)
    outputs += [out, err]
    res["idempotent"] = rc == 0 and json.loads(out).get("result") == "unchanged" and tree(s1) == before
    ok = True
    for args in (("export", "--state", s1, "--to", e1), ("import", "--from", e1, "--state", s2), ("export", "--state", s2, "--to", e2)):
        rc, out, err = run(*args)
        outputs += [out, err]
        ok = ok and rc == 0
        if rc != 0:
            (d / "error.txt").write_text(err)
    res["round trip"] = ok
    res["E1 == E2"] = ok and tree(e1) == tree(e2)
    check_args = [py, here / "python_check.py", controller, f, e2]
    if (f / "key_data/key.json").exists():
        check_args += ["--zk-password", ZK_PASSWORD]
    if "unsorted" in name:
        check_args += ["--normalised", "nodes_meta.json"]
    p = subprocess.run(check_args, capture_output=True, text=True, env=env) if ok else None
    if p is not None:
        (d / "python_check.txt").write_text(p.stdout + p.stderr)
    res["Python loads, bytes equal"] = p is not None and p.returncode == 0
    res["python checks"] = sum(1 for line in (p.stdout.splitlines() if p else []) if line.startswith("ok "))
    modes_ok = True
    for root, loose in ((s1, set()), (s2, set()), (e1, {"nodes_meta.json"})):
        for rel, (mode, data) in (tree(root).items() if root.exists() else []):
            want = 0o700 if data is None else (0o644 if rel in loose else 0o600)
            if mode != want:
                modes_ok = False
                print(f"{name}: {root.name}/{rel} mode {mode:o}", file=sys.stderr)
    res["0600/0700"] = modes_ok and s1.exists()
    text = "".join(outputs)
    res["no secret printed"] = not any(sec in text for sec in secrets_of(f)) and "PRIVATE KEY" not in text
    res["counts"] = report.get("counts", {})
    rows.append((name, res))
    if not all(v for k, v in res.items() if k not in ("counts", "python checks")):
        fail += 1

cols = ["import", "idempotent", "round trip", "E1 == E2", "Python loads, bytes equal", "0600/0700", "no secret printed"]
lines = ["# C5 gate", "", f"{len(rows)} fixtures, {fail} failing.", "",
         "| fixture | " + " | ".join(cols) + " | python checks | users | tokens / revoked | nodes_meta | mesh CA |",
         "|---" * (len(cols) + 6) + "|"]
for name, r in rows:
    c = r["counts"]
    users = (c.get("users") or {}).get("users", 0)
    nt = c.get("node_tokens", {})
    mca = "yes" if c.get("mesh_ca_x509") else "-"
    lines.append(f"| {name} | " + " | ".join("PASS" if r[k] else "**FAIL**" for k in cols)
                 + f" | {r['python checks']} | {users} | {nt.get('tokens', 0)} / {nt.get('revoked', 0)} | {c.get('nodes_meta', 0)} | {mca} |")
lines += ["", "GATE " + ("PASS" if fail == 0 else "FAIL")]
(work / "report.md").write_text("\n".join(lines) + "\n")
print("\n".join(lines))
sys.exit(1 if fail else 0)
