"""Exercise reviewed region recognition against real extracted reducer graphs."""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
PILOT = HERE.parent
SOURCE = PILOT / "node_pilot" / "reducer.js"
EXTRACTOR = PILOT / "extract_snapshot.py"


def find_python(explicit):
    candidates = []
    if explicit:
        candidates.append(Path(explicit))
    if os.environ.get("OZAGIA_PYTHON"):
        candidates.append(Path(os.environ["OZAGIA_PYTHON"]))
    for base in [HERE, *HERE.parents]:
        candidates.append(base / "ozagia" / ".venv" / "bin" / "python")
        candidates.append(base / "ozmadev" / "ozagia" / ".venv" / "bin" / "python")
        candidates.append(base.parent / "ozmadev" / "ozagia" / ".venv" / "bin" / "python")
    candidates.append(Path(sys.executable))
    for candidate in candidates:
        if candidate.exists():
            return str(candidate.absolute())
    raise SystemExit("no usable Python interpreter for extraction")


def find_binary(explicit):
    if explicit:
        binary = Path(explicit)
        if not binary.exists():
            raise SystemExit(f"missing generator binary: {binary}")
        return binary.absolute()
    subprocess.run(
        ["cargo", "build", "--offline", "--quiet"],
        cwd=HERE,
        check=True,
        timeout=180,
    )
    binary = HERE / "target" / "debug" / "state_codegen"
    if not binary.exists():
        raise SystemExit("cargo build did not produce state_codegen")
    return binary


class Extractor:
    def __init__(self, python):
        self.python = python
        self.cache = {}

    def graph(self, source):
        graph = self.cache.get(source)
        if graph is not None:
            return graph
        result = subprocess.run(
            [self.python, str(EXTRACTOR)],
            input=json.dumps({"reducer": source}).encode(),
            cwd=HERE,
            capture_output=True,
            timeout=60,
            check=False,
        )
        if result.returncode != 0:
            raise SystemExit(
                f"extraction failed with {self.python}: "
                + result.stderr.decode(errors="replace")[:400]
            )
        graph = json.loads(result.stdout)["reducer"]
        self.cache[source] = graph
        return graph


def generate(binary, graph, expect_ok, label):
    with tempfile.TemporaryDirectory(prefix="regions-check-") as temp:
        temp = Path(temp)
        graph_path = temp / "graph.json"
        graph_path.write_text(json.dumps(graph, separators=(",", ":")))
        out = temp / "out"
        result = subprocess.run(
            [str(binary), str(graph_path), str(out), "--direct"],
            cwd=HERE,
            capture_output=True,
            timeout=60,
            check=False,
        )
        if expect_ok:
            if result.returncode != 0:
                raise AssertionError(
                    f"{label}: expected acceptance, got {result.returncode}: "
                    + result.stderr.decode(errors="replace").strip()
                )
            if not out.is_dir():
                raise AssertionError(f"{label}: missing output directory")
            files = {
                path.name: path.read_text()
                for path in sorted(out.glob("*.rs"))
            }
            if set(files) != {"main.rs", "kernel_key.rs", "kernel_checksum.rs"}:
                raise AssertionError(f"{label}: unexpected outputs {sorted(files)}")
            return files
        if result.returncode != 1 or out.exists():
            raise AssertionError(
                f"{label}: expected fail-closed rejection, got {result.returncode}"
            )
        if not result.stderr:
            raise AssertionError(f"{label}: rejection had no diagnostic")
        return None


def swap_functions(source, first, second):
    a = source.index(f"function {first}(")
    b = source.index(f"function {second}(", a)
    c = source.index("function ", b + len("function "))
    return source[:a] + source[b:c] + source[a:b] + source[c:]


def rename_locals(source):
    names = {
        "command": "request",
        "existing": "prior_row",
        "current": "prior",
        "nextVersion": "next_ver",
        "doomed": "victim",
        "deletedVersion": "removed_ver",
        "keys": "sorted_keys",
        "hash": "digest",
        "prime": "step_factor",
        "mask": "bit_mask",
        "hex": "hex_text",
    }
    for old, new in names.items():
        source, count = re.subn(rf"\b{re.escape(old)}\b", new, source)
        if count == 0:
            raise AssertionError(f"missing local binding {old}")
    return source


def compare_variants(variants, binary):
    results = {}
    data = (SOURCE.parent / 'results/workload.jsonl').read_bytes()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        shutil.copy2(SOURCE.parent / 'worker.js', root / 'worker.js')
        for label, (source, files) in variants.items():
            for name, contents in files.items():
                (root / name).write_text(contents)
            (root / 'reducer.js').write_text(source)
            build = json.loads(subprocess.check_output([binary.with_name('functions'), root, root / 'cache'], timeout=120))
            baseline = subprocess.check_output(['node', root / 'worker.js'], input=data, timeout=10)
            actual = subprocess.check_output([build['binary']], input=data, timeout=10)
            if actual != baseline:
                raise AssertionError(f'{label}: native trace mismatch')
            results[label] = {'stdout': hashlib.sha256(actual).hexdigest(), 'lines': len(actual.splitlines()),
                              'rebuilt': build['rebuilt']}
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--python")
    parser.add_argument("--binary")
    args = parser.parse_args()
    python = find_python(args.python)
    binary = find_binary(args.binary)
    extractor = Extractor(python)
    base = SOURCE.read_text()
    base_graph = extractor.graph(base)

    files = generate(binary, base_graph, True, "base")
    if files != generate(binary, base_graph, True, "base repeat"):
        raise AssertionError("unstable base generation")
    reviewed_dir = HERE / "build" / "direct" / "base"
    if reviewed_dir.is_dir():
        for path in reviewed_dir.glob("*.rs"):
            if path.name in files and files[path.name] != path.read_text():
                raise AssertionError(f"base generation drifted: {path.name}")

    accepted = []
    accepted.append("base")
    prime_files = generate(
        binary,
        extractor.graph(base.replace("0x100000001b3n", "0x100000001b5n")),
        True,
        "prime",
    )
    if str(int("100000001b5", 16)) not in prime_files["kernel_checksum.rs"]:
        raise AssertionError("prime parameter not generated")
    accepted.append("prime")

    reply_code = base.replace("errorReply('bad_key')", "errorReply('invalid_key')")
    reply_files = generate(binary, extractor.graph(reply_code), True, "reply code")
    if "invalid_key" not in reply_files["main.rs"]:
        raise AssertionError("reply code not generated")
    accepted.append("reply code")
    variants = {'base': (base, files), 'prime': (base.replace('0x100000001b3n', '0x100000001b5n'), prime_files),
                'reply code': (reply_code, reply_files)}

    for label, old, new, token in [
        ("response result label", "type: 'result'", "type: 'outcome'", "outcome"),
        ("response deleted key", "deleted_version:", "removed_version:", "removed_version"),
        ("response items key", "items:", "entries:", "entries"),
    ]:
        source = base.replace(old, new)
        if source == base:
            raise AssertionError(f"stale mutation: {label}")
        changed = generate(binary, extractor.graph(source), True, label)
        if token not in changed["main.rs"]:
            raise AssertionError(f"{label}: expected generated token {token}")
        accepted.append(label)
        variants[label] = source, changed

    renamed = rename_locals(base)
    renamed_files = generate(binary, extractor.graph(renamed), True, "local binding rename")
    if renamed_files != files:
        raise AssertionError("binding rename changed generated output")
    accepted.append("local binding rename")

    reordered = swap_functions(base, "errorReply", "isKey")
    variants['rename'] = renamed, renamed_files
    variants['reorder'] = reordered, generate(binary, extractor.graph(reordered), True, "reorder helpers")
    accepted.append("reorder helper declarations")

    rejected = []
    controls = [
        ("remove sort", base.replace("keys.sort();", "")),
        ("increment step", base.replace("current.version + 1", "current.version + 2")),
        ("checksum operator", base.replace("hash * prime", "hash + prime")),
        ("guard binding", base.replace("!isSafeInteger(value)", "!isSafeInteger(seq)")),
        ("dispatch label", base.replace("op === 'snapshot'", "op === 'snap'")),
        ("op type guard", base.replace("typeof op !== 'string'", "typeof op !== 'number'")),
        ("key type guard", base.replace("typeof key === 'string'", "typeof key === 'number'")),
        ("wrapper response key", base.replace("state: state, reply: errorReply", "state: state, response: errorReply")),
        ("error helper contract", base.replace("type: 'error'", "type: 'failure'")),
        ("key pattern", base.replace("^[A-Za-z0-9_.-]{1,32}$", "^[A-Za-z0-9_.-]{1,31}$")),
        ("checksum separator", base.replace("key + ':' + row.value", "key + '|' + row.value")),
        ("removed lookup guard", base.replace("if (doomed === undefined)", "if (false)")),
    ]
    for label, source in controls:
        if source == base:
            raise AssertionError(f"stale control: {label}")
        generate(binary, extractor.graph(source), False, label)
        rejected.append(label)

    report = {'traces': compare_variants(variants, binary), 'rejected': rejected}
    (HERE / 'shared').mkdir(exist_ok=True)
    (HERE / 'shared/regions.json').write_text(json.dumps(report, indent=2, sort_keys=True) + '\n')
    print(
        f"regions_check: {len(accepted)} accepted controls, "
        f"{len(rejected)} rejected controls"
    )


if __name__ == "__main__":
    main()
