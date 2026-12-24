#!/usr/bin/env python3
"""Run the bounded graph-derived Rust generation pilot.

Pipeline:
  1. ozagia.index.js_graph.aperture_input -> results/graph.json (mechanical adapter)
  2. offline cargo build of the allowlist validator/codegen crate (serde_json)
  3. validate graph + emit results/generated.rs (no pasted JS source)
  4. compile generated.rs with rustc
  5. differential compare Node.js, Firefox Playwright, and generated Rust
  6. run adverse graph mutations and require rejection before any output write
  7. write results/results.json, differential.json, mutations.json, generation.json
"""
from __future__ import annotations

import argparse
import copy
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(os.path.abspath(__file__)).parent


def find_workspace() -> Path:
    """Find the ozmadev workspace even though ozma itself is a symlink."""
    here = Path(os.path.abspath(__file__)).parent
    for ancestor in (here, *here.parents):
        if (ancestor / "ozagia" / ".venv" / "bin" / "python").exists():
            return ancestor
        sibling = ancestor.parent / "ozmadev"
        if (sibling / "ozagia" / ".venv" / "bin" / "python").exists():
            return sibling
    return here.parents[3]


WORKSPACE = find_workspace()
JS_PATH = HERE / "js" / "compute.js"
RESULTS = HERE / "results"
BUILD = HERE / "build"
GRAPH_PATH = RESULTS / "graph.json"
GENERATED_RS = RESULTS / "generated.rs"


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def run(cmd: list[str], *, input_bytes: bytes | None = None,
        env: dict[str, str] | None = None) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(
        cmd,
        cwd=HERE,
        input=input_bytes,
        capture_output=True,
        timeout=90,
        env=env,
        check=False,
    )


def require_ok(proc: subprocess.CompletedProcess[bytes], label: str) -> None:
    if proc.returncode != 0:
        raise RuntimeError(
            f"{label} failed (rc={proc.returncode})\n"
            f"stdout: {proc.stdout.decode('utf-8', 'replace')}\n"
            f"stderr: {proc.stderr.decode('utf-8', 'replace')}"
        )


def make_inputs() -> tuple[list[list[int]], list[int], int]:
    grid = [-1000000, -999983, -137, -8, -1, 0, 1, 2, 7, 13, 257, 999983, 1000000]
    inputs = [[a, b, c] for a in grid for b in grid for c in grid]
    random_count = 1024
    state = 0x9E3779B97F4A7C15

    def next_u64() -> int:
        nonlocal state
        state ^= (state << 13) & 0xFFFFFFFFFFFFFFFF
        state ^= state >> 7
        state ^= (state << 17) & 0xFFFFFFFFFFFFFFFF
        return state & 0xFFFFFFFFFFFFFFFF

    for _ in range(random_count):
        args = [(next_u64() % 2000001) - 1000000 for _ in range(3)]
        inputs.append(args)
    return inputs, grid, random_count


def find_node(graph: dict, predicate, label: str) -> dict:
    matches = [node for node in graph["nodes"] if predicate(node)]
    if not matches:
        raise RuntimeError(f"mutation target not found: {label}")
    return matches[0]


def drop_edges(graph: dict, predicate) -> None:
    graph["edges"][:] = [edge for edge in graph["edges"] if not predicate(edge)]


def build_mutations(base: dict) -> list[tuple[str, str, str, object]]:
    """Return (name, description, expected_error_code, mutator)."""
    cases: list[tuple[str, str, str, object]] = []

    def add(name: str, description: str, expected: str):
        def decorator(fn):
            cases.append((name, description, expected, fn))
            return fn
        return decorator

    @add("statement_to_if", "replace return_statement with if_statement", "denied_statement_type")
    def _(g):
        find_node(g, lambda n: n["type"] == "return_statement", "return")["type"] = "if_statement"

    @add("operator_mul_to_div", "replace * operator node with /", "denied_operator")
    def _(g):
        node = find_node(
            g,
            lambda n: n["type"] == "*" and n["attrs"].get("token") == "*",
            "multiply operator",
        )
        node["type"] = "/"
        node["attrs"]["token"] = "/"

    @add("operator_token_mismatch", "keep * type but change token to +", "denied_operator")
    def _(g):
        node = find_node(
            g,
            lambda n: n["type"] == "*" and n["attrs"].get("token") == "*",
            "multiply operator",
        )
        node["attrs"]["token"] = "+"

    @add("free_identifier", "clear symbol and remove binds_to on a parameter use", "denied_identifier")
    def _(g):
        node = find_node(
            g,
            lambda n: n["type"] == "identifier"
            and n["attrs"].get("symbol") is not None
            and not n["attrs"].get("private"),
            "bound identifier use",
        )
        node_id = node["id"]
        node["attrs"]["symbol"] = None
        drop_edges(g, lambda e: e["src"] == node_id and e["type"] == "binds_to")

    @add("rebind_wrong_param", "point binds_to at a different parameter declaration", "denied_identifier")
    def _(g):
        node = find_node(
            g,
            lambda n: n["type"] == "identifier"
            and n["attrs"].get("symbol") is not None
            and not n["attrs"].get("private"),
            "bound identifier use",
        )
        params = [
            n["id"] for n in g["nodes"]
            if n["type"] == "identifier" and n["attrs"].get("private") is True
        ]
        edge = next(
            e for e in g["edges"]
            if e["src"] == node["id"] and e["type"] == "binds_to"
        )
        edge["tgt"] = next(p for p in params if p != edge["tgt"])

    @add("identifier_added_token", "attach source text token to bound identifier use", "denied_identifier")
    def _(g):
        node = find_node(
            g,
            lambda n: n["type"] == "identifier"
            and n["attrs"].get("symbol") is not None
            and not n["attrs"].get("private"),
            "bound identifier use",
        )
        node["attrs"]["token"] = "a"

    @add("expression_to_call", "replace parenthesized expression with call_expression", "denied_expression_type")
    def _(g):
        find_node(g, lambda n: n["type"] == "parenthesized_expression", "paren")["type"] = "call_expression"

    @add("decimal_literal", "change literal 3 to 3.5", "denied_literal")
    def _(g):
        node = find_node(
            g,
            lambda n: n["type"] == "number" and n["attrs"].get("token") == "3",
            "literal 3",
        )
        node["attrs"]["token"] = "3.5"

    @add("hex_literal", "change literal 7 to 0x7", "denied_literal")
    def _(g):
        node = find_node(
            g,
            lambda n: n["type"] == "number" and n["attrs"].get("token") == "7",
            "literal 7",
        )
        node["attrs"]["token"] = "0x7"

    @add("oversized_literal", "literal above MAX_LITERAL", "denied_literal")
    def _(g):
        node = find_node(
            g,
            lambda n: n["type"] == "number" and n["attrs"].get("token") == "2",
            "literal 2",
        )
        node["attrs"]["token"] = "1000001"

    @add("huge_literal", "literal far beyond bounded token length", "denied_literal")
    def _(g):
        node = find_node(
            g,
            lambda n: n["type"] == "number" and n["attrs"].get("token") == "3",
            "literal 3",
        )
        node["attrs"]["token"] = "99999999999999999999999"

    @add("negative_literal_token", "put a unary sign into a number token", "denied_literal")
    def _(g):
        node = find_node(
            g,
            lambda n: n["type"] == "number" and n["attrs"].get("token") == "3",
            "literal 3",
        )
        node["attrs"]["token"] = "-3"

    @add("leading_zero_literal", "legacy-looking leading zero literal", "denied_literal")
    def _(g):
        node = find_node(
            g,
            lambda n: n["type"] == "number" and n["attrs"].get("token") == "3",
            "literal 3",
        )
        node["attrs"]["token"] = "03"

    @add("missing_binary_right", "remove right field edge from binary expression", "denied_expression_shape")
    def _(g):
        node = find_node(g, lambda n: n["type"] == "binary_expression", "binary")
        drop_edges(g, lambda e: e["src"] == node["id"] and e["type"] == "right")

    @add("duplicate_binary_left", "add a second left field edge", "denied_expression_shape")
    def _(g):
        node = find_node(g, lambda n: n["type"] == "binary_expression", "binary")
        edge = next(e for e in g["edges"] if e["src"] == node["id"] and e["type"] == "left")
        g["edges"].append(copy.deepcopy(edge))

    @add("extra_edge_on_number", "attach a child edge to a number leaf", "denied_expression_shape")
    def _(g):
        node = find_node(g, lambda n: n["type"] == "number", "number")
        g["edges"].append({
            "src": node["id"],
            "type": "child",
            "tgt": 0,
            "attrs": {"ordinal": 0},
        })

    @add("hidden_call_node", "append unreachable call_expression node", "denied_unused_node")
    def _(g):
        g["nodes"].append({"id": len(g["nodes"]), "type": "call_expression", "attrs": {}})

    @add("extra_statement_edge", "give statement block an extra child edge", "denied_statement_shape")
    def _(g):
        block = find_node(g, lambda n: n["type"] == "statement_block", "statement block")
        ret = find_node(g, lambda n: n["type"] == "return_statement", "return")
        g["edges"].append({
            "src": block["id"],
            "type": "child",
            "tgt": ret["id"],
            "attrs": {"ordinal": 2},
        })

    @add("param_not_private", "clear private flag from parameter declaration", "denied_parameter_shape")
    def _(g):
        node = find_node(
            g,
            lambda n: n["type"] == "identifier" and n["attrs"].get("private") is True,
            "private parameter declaration",
        )
        node["attrs"]["private"] = False

    @add("schema_downgrade", "change root graph schema version", "denied_schema")
    def _(g):
        g["nodes"][0]["attrs"]["schema"] = "ozagia.js-component/1"

    @add("dangling_edge_after_node_delete", "delete last node while edge references it", "invalid_graph")
    def _(g):
        g["nodes"].pop()

    @add("duplicate_node_id", "give last node a duplicate id", "invalid_graph")
    def _(g):
        g["nodes"][-1]["id"] = len(g["nodes"]) - 2

    @add("extra_root_declaration", "add a second root child edge", "denied_program_shape")
    def _(g):
        g["edges"].append({
            "src": 0,
            "type": "child",
            "tgt": 1,
            "attrs": {"ordinal": 1},
        })

    return cases


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--adapter-python",
        default=str(WORKSPACE / "ozagia" / ".venv" / "bin" / "python"),
    )
    parser.add_argument(
        "--firefox-python",
        default="/usr/bin/python3" if Path("/usr/bin/python3").exists() else "python3",
    )
    parser.add_argument(
        "--cargo-home",
        default=str(WORKSPACE / "cargo-home")
        if (WORKSPACE / "cargo-home").exists()
        else os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")),
    )
    args = parser.parse_args()

    RESULTS.mkdir(parents=True, exist_ok=True)
    BUILD.mkdir(parents=True, exist_ok=True)
    mutation_dir = BUILD / "mutations"
    shutil.rmtree(mutation_dir, ignore_errors=True)
    mutation_dir.mkdir(parents=True, exist_ok=True)

    # 1. Mechanical adapter via actual aperture_input.
    adapter_proc = run([
        args.adapter_python,
        str(HERE / "adapter.py"),
        str(JS_PATH),
        str(GRAPH_PATH),
    ])
    require_ok(adapter_proc, "adapter")
    adapter_summary = json.loads(adapter_proc.stdout.decode("utf-8"))

    # 2. Offline cargo build with serde_json.
    cargo_env = os.environ.copy()
    cargo_env["CARGO_HOME"] = args.cargo_home
    cargo_env["CARGO_TARGET_DIR"] = str(HERE / "target")
    cargo_env["CARGO_NET_OFFLINE"] = "true"
    cargo_proc = run(
        ["cargo", "build", "--offline", "--release"],
        env=cargo_env,
    )
    require_ok(cargo_proc, "cargo build")
    generator_bin = HERE / "target" / "release" / "generated_pilot"

    # 3. Validate graph and emit Rust; repeat to check deterministic output.
    gen_proc = run([str(generator_bin), str(GRAPH_PATH), str(GENERATED_RS)])
    require_ok(gen_proc, "generator")
    generation = json.loads(gen_proc.stdout.decode("utf-8"))
    repeat_rs = BUILD / "generated_repeat.rs"
    if repeat_rs.exists():
        repeat_rs.unlink()
    gen_proc2 = run([str(generator_bin), str(GRAPH_PATH), str(repeat_rs)])
    require_ok(gen_proc2, "generator repeat")
    if repeat_rs.read_bytes() != GENERATED_RS.read_bytes():
        raise RuntimeError("generator output is not deterministic")
    generation.update({
        "deterministic_repeat": True,
        "graph_sha256": sha256_file(GRAPH_PATH),
        "generated_sha256": sha256_file(GENERATED_RS),
        "generator_stdout_repeat_equal": gen_proc.stdout == gen_proc2.stdout,
    })
    (RESULTS / "generation.json").write_text(
        json.dumps(generation, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )

    # Check generated output does not paste JS source or identifiers.
    generated_text = GENERATED_RS.read_text(encoding="utf-8")
    code_only = "\n".join(
        line for line in generated_text.splitlines() if not line.lstrip().startswith("//")
    )
    paste_checks = {
        "contains_js_function_signature": "function mix" in generated_text,
        "contains_js_body": "(a * 3 + b * (c - 7))" in generated_text,
        "contains_js_source_identifier_names": bool(
            re.search(r"\b(mix|a|b|c)\b", code_only)
        ),
        "uses_canonical_param_slots": "p[0]" in code_only,
        "uses_checked_arithmetic": "checked_mul" in code_only and "checked_add" in code_only,
    }
    if any([
        paste_checks["contains_js_function_signature"],
        paste_checks["contains_js_body"],
        paste_checks["contains_js_source_identifier_names"],
    ]):
        raise RuntimeError(f"generated Rust contains pasted JS identifiers/source: {paste_checks}")
    if not paste_checks["uses_canonical_param_slots"] or not paste_checks["uses_checked_arithmetic"]:
        raise RuntimeError(f"generated Rust lacks expected regenerated operations: {paste_checks}")
    generation["source_paste_checks"] = paste_checks
    (RESULTS / "generation.json").write_text(
        json.dumps(generation, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )

    # 4. Compile generated Rust via rustc.
    runner_bin = BUILD / "generated_runner"
    rustc_proc = run([
        "rustc",
        "--edition=2021",
        "-O",
        str(GENERATED_RS),
        "-o",
        str(runner_bin),
    ])
    require_ok(rustc_proc, "rustc generated")
    boundary = run([str(runner_bin)], input_bytes=b'9007199254740992 0 0\n0 1000000000 1000000000\n')
    require_ok(boundary, 'safe integer boundaries')
    if boundary.stdout != b'overflow\noverflow\n':
        raise RuntimeError('unsafe JS integer evaluation')
    rustc_version = run(["rustc", "--version"]).stdout.decode("utf-8").strip()

    # 5. Differential comparison across many inputs.
    inputs, grid, random_count = make_inputs()
    if len({tuple(item) for item in inputs}) != len(inputs):
        raise RuntimeError("input generation produced duplicates")
    inputs_json = json.dumps(inputs).encode("utf-8")

    node_proc = run(["node", str(HERE / "node_eval.js"), str(JS_PATH)], input_bytes=inputs_json)
    require_ok(node_proc, "node eval")
    node_data = json.loads(node_proc.stdout.decode("utf-8"))

    firefox_proc = run(
        [args.firefox_python, str(HERE / "firefox_eval.py"), str(JS_PATH)],
        input_bytes=inputs_json,
    )
    require_ok(firefox_proc, "firefox eval")
    firefox_data = json.loads(firefox_proc.stdout.decode("utf-8"))

    rust_input = (
        "\n".join(" ".join(str(x) for x in item) for item in inputs) + "\n"
    ).encode("utf-8")
    rust_proc = run([str(runner_bin)], input_bytes=rust_input)
    require_ok(rust_proc, "rust runner")
    rust_lines = rust_proc.stdout.decode("utf-8").splitlines()
    if len(rust_lines) != len(inputs):
        raise RuntimeError(f"rust output line count {len(rust_lines)} != {len(inputs)}")
    rust_values: list[int] = []
    for line in rust_lines:
        try:
            rust_values.append(int(line))
        except ValueError as error:
            raise RuntimeError(f"rust emitted non-integer `{line}`") from error

    node_values = node_data["values"]
    firefox_values = firefox_data["values"]
    if not (len(node_values) == len(firefox_values) == len(rust_values) == len(inputs)):
        raise RuntimeError("engine result length mismatch")
    node_firefox_mismatches = [
        i for i, (n, f) in enumerate(zip(node_values, firefox_values)) if n != f
    ]
    rust_node_mismatches = [
        i for i, (r, n) in enumerate(zip(rust_values, node_values)) if r != n
    ]
    if node_firefox_mismatches or rust_node_mismatches:
        raise RuntimeError(
            "differential mismatches: "
            f"node/firefox={node_firefox_mismatches[:5]} "
            f"rust/node={rust_node_mismatches[:5]}"
        )
    # A second program uses the unchanged adapter and generator with a new
    # operation tree. The oracle independently specifies the cents arithmetic.
    invoice = HERE / 'js/invoice.js'
    graph_file = BUILD / 'invoice.json'
    rust_file = RESULTS / 'invoice.rs'
    native = BUILD / 'invoice'
    require_ok(run([args.adapter_python, str(HERE / 'adapter.py'), str(invoice), str(graph_file)]), 'invoice graph')
    require_ok(run([str(generator_bin), str(graph_file), str(rust_file)]), 'invoice codegen')
    require_ok(run(['rustc', '--edition=2021', '-O', str(rust_file), '-o', str(native)]), 'invoice build')
    orders = [[price, qty, off] for price in [99, 250, 799, 1550, 25000, 999999]
              for qty in range(1, 51) for off in (0, 1, price, price * qty)]
    expected = [price * qty - off for price, qty, off in orders]
    for command in [['node', str(HERE / 'node_eval.js')], [args.firefox_python, str(HERE / 'firefox_eval.py')]]:
        output = run([*command, str(invoice)], input_bytes=json.dumps(orders).encode())
        require_ok(output, 'invoice JS')
        if json.loads(output.stdout)['values'] != expected:
            raise RuntimeError('invoice JS mismatch')
    output = run([str(native)], input_bytes=''.join(f'{p} {q} {d}\n' for p, q, d in orders).encode())
    require_ok(output, 'invoice native')
    if list(map(int, output.stdout.splitlines())) != expected:
        raise RuntimeError('invoice Rust mismatch')
    differential = {
        'invoice': {'orders': len(orders), 'mismatches': 0, 'rust_sha256': sha256_file(rust_file),
                    'source_sha256': sha256_file(invoice), 'graph_sha256': sha256_file(graph_file)},
        "ok": True,
        "inputs": len(inputs),
        "grid_values": grid,
        "grid_inputs": len(grid) ** 3,
        "random_inputs": random_count,
        "prng": "xorshift64 seeded 0x9e3779b97f4a7c15, values in [-1000000,1000000]",
        "engines": {
            "node": node_data["engine"],
            "firefox": firefox_data["engine"],
            "rust": rustc_version,
        },
        "node_firefox_mismatches": len(node_firefox_mismatches),
        "rust_node_mismatches": len(rust_node_mismatches),
        "all_equal": True,
        "node_values_sha256": sha256_bytes(json.dumps(node_values).encode("utf-8")),
        "firefox_values_sha256": sha256_bytes(json.dumps(firefox_values).encode("utf-8")),
        "rust_values_sha256": sha256_bytes(json.dumps(rust_values).encode("utf-8")),
        "sample": [
            {
                "input": inputs[i],
                "node": node_values[i],
                "firefox": firefox_values[i],
                "rust": rust_values[i],
            }
            for i in (0, 1, len(grid) ** 3 // 2, len(grid) ** 3 - 1, len(inputs) - 1)
        ],
    }
    (RESULTS / "differential.json").write_text(
        json.dumps(differential, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )

    # 6. Adverse graph mutations must be rejected without writing output.
    base_graph = json.loads(GRAPH_PATH.read_text(encoding="utf-8"))
    mutation_results = []
    failures = []
    for name, description, expected_code, mutator in build_mutations(base_graph):
        mutated = copy.deepcopy(base_graph)
        mutator(mutated)
        graph_file = mutation_dir / f"{name}.json"
        out_file = mutation_dir / f"{name}.rs"
        if out_file.exists():
            out_file.unlink()
        graph_file.write_text(json.dumps(mutated) + "\n", encoding="utf-8")
        proc = run([str(generator_bin), str(graph_file), str(out_file)])
        stderr = proc.stderr.decode("utf-8", "replace").strip()
        match = re.search(r"denied\[([a-z_]+)\]", stderr)
        actual_code = match.group(1) if match else None
        output_written = out_file.exists()
        rejected = proc.returncode == 2 and not output_written and actual_code is not None
        record = {
            "name": name,
            "description": description,
            "expected_code": expected_code,
            "actual_code": actual_code,
            "exit_code": proc.returncode,
            "rejected": rejected,
            "output_written": output_written,
            "stderr": stderr,
        }
        mutation_results.append(record)
        if not rejected or actual_code != expected_code:
            failures.append(record)
    mutations = {
        "ok": not failures,
        "total": len(mutation_results),
        "rejected": sum(1 for item in mutation_results if item["rejected"]),
        "all_rejected_without_output": not failures,
        "cases": mutation_results,
    }
    (RESULTS / "mutations.json").write_text(
        json.dumps(mutations, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    if failures:
        raise RuntimeError(f"adverse mutation failures: {json.dumps(failures, indent=2)}")

    # 7. Aggregate result.
    result = {
        "ok": True,
        "pilot": "H7/H8 bounded graph-derived Rust code generation",
        "adapter": adapter_summary,
        "graph": {
            "path": "results/graph.json",
            "sha256": sha256_file(GRAPH_PATH),
            "nodes": len(base_graph["nodes"]),
            "edges": len(base_graph["edges"]),
        },
        "generation": generation,
        "differential": differential,
        "mutations": {
            "total": mutations["total"],
            "rejected": mutations["rejected"],
            "all_rejected_without_output": mutations["all_rejected_without_output"],
        },
    }
    (RESULTS / "results.json").write_text(
        json.dumps(result, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    print(json.dumps({
        "ok": True,
        "inputs": differential["inputs"],
        "mismatches": 0,
        "mutations_rejected": f"{mutations['rejected']}/{mutations['total']}",
        "generated_bytes": generation["generated_bytes"],
        "engines": differential["engines"],
    }, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as error:
        print(f"pilot failed: {error}", file=sys.stderr)
        raise
