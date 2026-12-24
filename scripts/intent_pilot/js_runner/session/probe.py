#!/usr/bin/env python3
"""J5/J9 interactive-session feasibility probe for Copilot 0.0.369.

Runs the unmodified JavaScript entry on Node, Bun and ozma-js inside a fresh
user/network namespace that has only loopback. Every application launch gets a
fresh disposable HOME and work directory, a fixed credential-free environment
and a real PTY. No account, login, token or provider request is used.

The probe determines from documented help/README features whether 0.0.369
exposes an account-free local loopback provider. Because it does not, the real
PTY exercise is limited to startup, folder-trust decline, help, resize, two
interrupts and clean exit, with no source/work/product mutation.
"""

from __future__ import annotations

import argparse
import errno
import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path

import pexpect

HERE = Path(__file__).resolve().parent
DEFAULT_ENTRY = Path(
    "/tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot/index.js"
)
DEFAULT_NODE = Path(
    "/tmp/opencode/ozma-js-feasibility/node_modules/node-linux-x64/bin/node"
)
DEFAULT_BUN = Path(
    "/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun"
)
DEFAULT_OZMA = HERE.parent / "host/target/release/ozma-js"
EXPECTED_ENTRY_SHA256 = (
    "8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf"
)
EXPECTED_VERSION = "0.0.369"
EXPECTED_COMMIT = "83653a1"
HELP_TOPICS = [
    ("--help", ["--help"]),
    ("--version", ["--version"]),
    ("help environment", ["help", "environment"]),
    ("help config", ["help", "config"]),
    ("help commands", ["help", "commands"]),
    ("help logging", ["help", "logging"]),
    ("help permissions", ["help", "permissions"]),
]
LIMITS = [
    "No GitHub account, token, login, model provider or inference request was used.",
    "Documented 0.0.369 CLI options, environment variables, configuration settings, interactive commands and README expose only GitHub login/token authentication and fixed GitHub models; no custom provider, base URL or account-free mode is documented.",
    "Interactive session parity stops at the folder-trust screen. No folder was trusted, no tool was approved and no shell, edit or model action was exercised.",
    "Help parity covers --help, --version and the documented help topics; /help inside an authenticated interactive session was not exercised.",
    "Network denial is enforced for this probe by a private user/network namespace with only loopback and no default route; it is not a production sandbox claim for Copilot.",
    "Startup, PTY and no-mutation parity cover this pinned Linux x86-64 JavaScript package on Node 22.22.0, Bun 1.5.0 and embedded libnode 22.22.3 (ABI 127); they do not establish full application parity, performance or update compatibility.",
    "The package is a pre-release preview and its own terms apply; no GitHub software or runtime is redistributed here.",
]

ANSI_RE = re.compile(
    r"\x1b\[[0-?]*[ -/]*[@-~]"
    r"|\x1b\][^\x07]*(?:\x07|\x1b\\)"
    r"|\x1b[=>]"
    r"|\x1b[()][0-9A-Za-z]"
)


def terminal_text(data: bytes | str) -> str:
    if isinstance(data, bytes):
        text = data.decode("utf-8", "replace")
    else:
        text = data
    text = ANSI_RE.sub("", text)
    return text.replace("\r\n", "\n").replace("\r", "\n")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def tree_digest(root: Path) -> tuple[str, int]:
    digest = hashlib.sha256()
    count = 0
    for path in sorted(p for p in root.rglob("*") if p.is_file()):
        rel = path.relative_to(root).as_posix()
        digest.update(rel.encode("utf-8"))
        digest.update(b"\0")
        digest.update(sha256_file(path).encode("ascii"))
        digest.update(b"\n")
        count += 1
    return digest.hexdigest(), count


def ensure_netns() -> None:
    """Re-exec in a private user/network namespace before touching the app."""
    if "--in-netns" in sys.argv:
        return
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required to enforce network denial")
    os.execv(
        unshare,
        [
            unshare,
            "-Urn",
            sys.executable,
            str(Path(__file__).resolve()),
            *sys.argv[1:],
            "--in-netns",
        ],
    )


def bring_loopback_up() -> None:
    candidates = [shutil.which("ip"), "/usr/sbin/ip", "/usr/bin/ip", "/sbin/ip"]
    ip = next((p for p in candidates if p and Path(p).exists()), None)
    if ip:
        subprocess.run(
            [ip, "link", "set", "lo", "up"],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        return
    # stdlib fallback for minimal images without iproute2
    import fcntl
    import struct

    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        request = struct.pack("16sh", b"lo", 0)
        flags = struct.unpack("16sh", fcntl.ioctl(sock, 0x8913, request))[1]
        fcntl.ioctl(sock, 0x8914, struct.pack("16sh", b"lo", flags | 0x1))
    finally:
        sock.close()


def network_interfaces() -> list[str]:
    # /proc/net/dev is network-namespace aware; /sys/class/net can show host devices.
    lines = Path("/proc/net/dev").read_text().splitlines()[2:]
    names = []
    for line in lines:
        if ":" in line:
            names.append(line.split(":", 1)[0].strip())
    return sorted(name for name in names if name)


def default_route_present() -> bool:
    try:
        lines = Path("/proc/net/route").read_text().splitlines()[1:]
        for line in lines:
            cols = line.split()
            if len(cols) >= 2 and cols[1] == "00000000":
                return True
    except OSError:
        pass
    return False


def loopback_connect_works() -> bool:
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    client = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        listener.settimeout(1)
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        port = listener.getsockname()[1]
        client.settimeout(1)
        return client.connect_ex(("127.0.0.1", port)) == 0
    finally:
        client.close()
        listener.close()


def external_connect_result() -> tuple[int, str]:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        sock.settimeout(0.5)
        # Documentation address; no packet can leave the isolated namespace.
        code = sock.connect_ex(("192.0.2.1", 443))
        return code, errno.errorcode.get(code, str(code))
    finally:
        sock.close()


def enforce_network_policy() -> dict:
    bring_loopback_up()
    interfaces = network_interfaces()
    default_route = default_route_present()
    loopback_ok = loopback_connect_works()
    code, code_name = external_connect_result()
    external_denied = code != 0
    if interfaces != ["lo"]:
        raise RuntimeError(f"unexpected network interfaces: {interfaces!r}")
    if default_route:
        raise RuntimeError("default route present in isolated namespace")
    if not loopback_ok:
        raise RuntimeError("loopback connection failed in isolated namespace")
    if not external_denied:
        raise RuntimeError("external connection unexpectedly succeeded")
    return {
        "method": "unshare --user --net network namespace; only loopback up",
        "interfaces": interfaces,
        "default_route_present": default_route,
        "loopback_connect": "allowed" if loopback_ok else "denied",
        "external_connect": "denied" if external_denied else "allowed",
        "external_probe_errno": code_name,
        "proxies": "loopback-closed 127.0.0.1:1 with loopback NO_PROXY",
        "credentials_in_child_env": False,
        "ambient_env_forwarded": False,
    }


@contextmanager
def disposable():
    base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    root = Path(tempfile.mkdtemp(prefix="ozma-session-", dir=base))
    try:
        home = root / "home"
        work = root / "work"
        home.mkdir()
        work.mkdir()
        yield root, home, work
    finally:
        shutil.rmtree(root, ignore_errors=True)


def child_env(root: Path, home: Path) -> dict[str, str]:
    return {
        "HOME": str(home),
        "TMPDIR": str(root),
        "PATH": "/usr/bin:/bin",
        "TERM": "xterm-256color",
        "LANG": "C.UTF-8",
        "COPILOT_AUTO_UPDATE": "false",
        "COPILOT_OFFLINE": "true",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "ALL_PROXY": "http://127.0.0.1:1",
        "NO_PROXY": "127.0.0.1,localhost",
    }


def home_state(home: Path, work: Path) -> dict:
    files = [p for p in home.rglob("*") if p.is_file()]
    config_path = home / ".copilot" / "config.json"
    config = {}
    if config_path.is_file():
        try:
            config = json.loads(config_path.read_text())
        except (OSError, ValueError):
            config = {}
    trusted = bool(config.get("trusted_folders")) if isinstance(config, dict) else False
    return {
        "home_files_created": len(files),
        "trusted_folder_persisted": trusted,
        "workdir_unchanged": not any(work.iterdir()),
    }


def spawn_pty(binary: Path, entry: Path, args: list[str], env: dict, work: Path):
    return pexpect.spawn(
        str(binary),
        [str(entry), *args],
        env=env,
        cwd=str(work),
        dimensions=(40, 120),
        timeout=15,
        maxread=65536,
    )





def scenario_startup_decline(binary: Path, entry: Path) -> dict:
    root_ref = None
    result = {}
    with disposable() as (root, home, work):
        root_ref = root
        child = spawn_pty(binary, entry, [], child_env(root, home), work)
        try:
            idx = child.expect(
                [b"Confirm with number keys", pexpect.EOF, pexpect.TIMEOUT],
                timeout=15,
            )
            if idx != 0:
                raise RuntimeError(
                    f"startup trust prompt missing (expect={idx}, "
                    f"exit={child.exitstatus}, signal={child.signalstatus})"
                )
            first = terminal_text((child.before or b"") + (child.after or b""))
            startup = {
                "banner_seen": (
                    "Welcome to GitHub" in first or "CLI Version 0.0.369" in first
                ),
                "version_commit_seen": (
                    EXPECTED_VERSION in first and EXPECTED_COMMIT in first
                ),
                "trust_heading_seen": "Confirm folder trust" in first,
                "trust_question_seen": (
                    "Do you trust the files in this folder?" in first
                ),
                "trust_option_yes": "1. Yes" in first,
                "trust_option_remember": (
                    "2. Yes, and remember this folder for future sessions" in first
                ),
                "trust_option_no_escape": "3. No (Esc)" in first,
                "confirm_instruction_seen": (
                    "Confirm with number keys" in first
                ),
            }
            child.setwinsize(32, 100)
            ridx = child.expect(
                [b"Confirm with number keys", pexpect.EOF, pexpect.TIMEOUT],
                timeout=4,
            )
            resized = terminal_text(child.before or b"")
            try:
                dimensions = list(child.getwinsize())
            except Exception:
                dimensions = None
            resize = {
                "requested_dimensions": [32, 100],
                "pty_dimensions": dimensions,
                "redrew_prompt": ridx == 0,
                "redrew_trust_question": (
                    "Do you trust the files in this folder?" in resized
                ),
            }
            child.send("3")
            eidx = child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=6)
            if eidx != 0:
                raise RuntimeError("declining folder trust did not exit")
            child.close()
            state = home_state(home, work)
            result = {
                "startup": startup,
                "resize": resize,
                "decline": {
                    "input": "3",
                    "eof_seen": eidx == 0,
                    "exit_status": child.exitstatus,
                    "signal": child.signalstatus,
                },
                **state,
            }
        finally:
            if child.isalive():
                child.close(force=True)
    result["disposable_cleaned"] = not root_ref.exists() if root_ref else False
    return result


def scenario_help(binary: Path, entry: Path) -> tuple[dict, dict[str, str]]:
    topics = {}
    texts = {}
    for label, args in HELP_TOPICS:
        root_ref = None
        topic = {}
        with disposable() as (root, home, work):
            root_ref = root
            child = spawn_pty(binary, entry, args, child_env(root, home), work)
            try:
                idx = child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=15)
                data = child.before or b""
                if idx != 0:
                    raise RuntimeError(f"help topic timed out: {label}")
                child.close()
                text = terminal_text(data)
                state = home_state(home, work)
                topic = {
                    "exit_status": child.exitstatus,
                    "signal": child.signalstatus,
                    "stdout_bytes": len(data),
                    "stdout_sha256": hashlib.sha256(data).hexdigest(),
                    "trust_prompt_seen": "Confirm folder trust" in text,
                    "clean_exit": (
                        idx == 0
                        and child.exitstatus == 0
                        and child.signalstatus is None
                        and "Confirm folder trust" not in text
                    ),
                    "workdir_unchanged": state["workdir_unchanged"],
                }
                texts[label] = text
            finally:
                if child.isalive():
                    child.close(force=True)
        topic["disposable_cleaned"] = not root_ref.exists() if root_ref else False
        topics[label] = topic
    return topics, texts


def scenario_interrupt(binary: Path, entry: Path) -> dict:
    root_ref = None
    result = {}
    with disposable() as (root, home, work):
        root_ref = root
        child = spawn_pty(binary, entry, [], child_env(root, home), work)
        try:
            idx = child.expect(
                [b"Confirm with number keys", pexpect.EOF, pexpect.TIMEOUT],
                timeout=15,
            )
            if idx != 0:
                raise RuntimeError("startup trust prompt missing before interrupt")
            chunks = [child.before or b"", child.after or b""]
            interrupts = None
            eidx = None
            for count in (1, 2, 3):
                child.sendcontrol("c")
                eidx = child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=0.4)
                chunks.append(child.before or b"")
                if eidx == 0:
                    interrupts = count
                    break
            if child.isalive():
                child.close(force=True)
            else:
                child.close()
            text = terminal_text(b"".join(chunks))
            state = home_state(home, work)
            result = {
                "interrupts_to_exit": interrupts,
                "eof_seen": eidx == 0,
                "exit_status": child.exitstatus,
                "signal": child.signalstatus,
                "shutdown_text_seen": "Shutting down" in text,
                "zero_premium_requests_reported": "0 Premium requests" in text,
                "zero_code_changes_reported": (
                    "0 lines added, 0 lines removed" in text
                ),
                **state,
            }
        finally:
            if child.isalive():
                child.close(force=True)
    result["disposable_cleaned"] = not root_ref.exists() if root_ref else False
    return result


def runtime_version(binary: Path) -> str:
    with disposable() as (root, home, work):
        proc = subprocess.run(
            [str(binary), "--version"],
            env=child_env(root, home),
            cwd=str(work),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=15,
            text=True,
        )
        if proc.returncode != 0:
            raise RuntimeError(f"runtime version failed: {proc.returncode}")
        return proc.stdout.strip()


def run_host(binary: Path, entry: Path) -> tuple[dict, dict[str, str]]:
    startup = scenario_startup_decline(binary, entry)
    help_topics, help_texts = scenario_help(binary, entry)
    interrupt = scenario_interrupt(binary, entry)
    return {
        "runtime": runtime_version(binary),
        "scenarios": {
            "startup_decline": startup,
            "help": help_topics,
            "interrupt_exit": interrupt,
        },
    }, help_texts


def documented_features(
    help_texts: dict[str, str], readme_text: str
) -> dict:
    main_help = help_texts.get("--help", "")
    env_help = help_texts.get("help environment", "")
    config_help = help_texts.get("help config", "")
    commands_help = help_texts.get("help commands", "")

    env_names: list[str] = []
    for match in re.finditer(r"`([A-Z][A-Z0-9_]*)`", env_help):
        name = match.group(1)
        if name not in env_names:
            env_names.append(name)

    config_names = re.findall(
        r"^\s*`([a-z][a-z0-9_.]*)`:", config_help, flags=re.MULTILINE
    )
    config_names = list(dict.fromkeys(config_names))

    models: list[str] = []
    in_model = False
    for line in config_help.splitlines():
        if re.match(r"^\s*`model`:", line):
            in_model = True
            continue
        if in_model:
            match = re.match(r'^\s*-\s+"([^"]+)"\s*$', line)
            if match:
                models.append(match.group(1))
            elif models:
                break

    provider_flag_re = re.compile(
        r"(?<![\w-])--(?:provider|base-url|api-url|endpoint|byok|ollama|openai|local-provider)\b",
        re.IGNORECASE,
    )
    provider_env_re = re.compile(
        r"(BASE_URL|API_URL|ENDPOINT|PROVIDER|OPENAI|AZURE|OLLAMA|BYOK|CUSTOM_API)"
    )
    provider_config_re = re.compile(
        r"(provider|base_url|api_url|endpoint|openai|azure|ollama|byok)"
    )

    provider_cli_flag = bool(provider_flag_re.search(main_help))
    provider_env_vars = [
        name for name in env_names if provider_env_re.search(name)
    ]
    provider_config_settings = [
        name for name in config_names if provider_config_re.search(name)
    ]
    auth_env_names = [
        name
        for name in env_names
        if name in {"COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"}
    ]
    login_command_documented = bool(
        re.search(r"^\s*/login\b", commands_help, flags=re.MULTILINE)
    )
    readme_lower = readme_text.lower()
    requires_active_subscription = "active copilot subscription" in readme_lower
    readme_provider_or_loopback = bool(
        re.search(
            r"\b(loopback|localhost|127\.0\.0\.1|base url|base_url|provider|byok)\b",
            readme_lower,
        )
    )
    requires_auth = bool(
        auth_env_names or login_command_documented or requires_active_subscription
    )
    provider_mechanism_documented = bool(
        provider_cli_flag or provider_env_vars or provider_config_settings
    )
    account_free_loopback_provider = (
        provider_mechanism_documented and not requires_auth
    )
    return {
        "documented_from": [
            "copilot --help",
            "copilot help environment",
            "copilot help config",
            "copilot help commands",
            "package README.md",
        ],
        "documented_env_names": env_names,
        "documented_config_settings": config_names,
        "documented_models": models,
        "auth_env_names": auth_env_names,
        "interactive_login_command_documented": login_command_documented,
        "readme_requires_active_subscription": requires_active_subscription,
        "readme_documents_loopback_or_custom_provider": readme_provider_or_loopback,
        "cli_provider_or_endpoint_flag": provider_cli_flag,
        "env_provider_or_endpoint_vars": provider_env_vars,
        "config_provider_settings": provider_config_settings,
        "provider_mechanism_documented": provider_mechanism_documented,
        "authentication_required": requires_auth,
        "account_free_loopback_provider": account_free_loopback_provider,
        "conclusion": (
            "supported"
            if account_free_loopback_provider
            else "not supported by documented 0.0.369 features"
        ),
        "interactive_provider_test": (
            "required" if account_free_loopback_provider else "not possible without account/token"
        ),
    }


def _behavior_view(scenarios: dict) -> dict:
    view = json.loads(json.dumps(scenarios))
    for section in view.values():
        if isinstance(section, dict):
            section.pop("home_files_created", None)
    return view


def build_limits() -> list[str]:
    return list(LIMITS)


def validate_report(report: dict) -> list[str]:
    errors: list[str] = []
    pkg = report.get("package", {})
    if pkg.get("version") != EXPECTED_VERSION:
        errors.append("unexpected package version")
    if pkg.get("commit") != EXPECTED_COMMIT:
        errors.append("unexpected package commit")
    if pkg.get("entry_sha256") != EXPECTED_ENTRY_SHA256:
        errors.append("entry hash mismatch")
    if pkg.get("unchanged") is not True:
        errors.append("package tree changed")
    net = report.get("network", {})
    if net.get("interfaces") != ["lo"]:
        errors.append("network is not loopback-only")
    if net.get("default_route_present") is not False:
        errors.append("default route present")
    if net.get("loopback_connect") != "allowed":
        errors.append("loopback unavailable")
    if net.get("external_connect") != "denied":
        errors.append("external network not denied")
    if net.get("credentials_in_child_env") is not False:
        errors.append("credentials in child environment")
    provider = report.get("provider_capability", {})
    if provider.get("account_free_loopback_provider") is not False:
        errors.append("unexpected provider capability")
    if provider.get("authentication_required") is not True:
        errors.append("authentication requirement missing")
    if provider.get("provider_mechanism_documented") is not False:
        errors.append("undocumented provider mechanism detected")
    parity = report.get("parity", {})
    for key in (
        "startup_decline",
        "help",
        "interrupt_exit",
        "help_bytes",
        "no_mutation",
    ):
        if parity.get(key) is not True:
            errors.append(f"parity failed: {key}")
    if parity.get("all_required") is not True:
        errors.append("overall parity failed")
    hosts = report.get("hosts", {})
    for name in ("node", "bun", "ozma"):
        host = hosts.get(name)
        if not host:
            errors.append(f"missing host: {name}")
            continue
        sc = host.get("scenarios", {})
        startup = sc.get("startup_decline", {})
        if not all(startup.get("startup", {}).values()):
            errors.append(f"startup markers missing: {name}")
        if not startup.get("resize", {}).get("redrew_prompt"):
            errors.append(f"resize did not redraw: {name}")
        if startup.get("decline", {}).get("exit_status") != 1:
            errors.append(f"trust decline status unexpected: {name}")
        if startup.get("decline", {}).get("signal") is not None:
            errors.append(f"trust decline used signal: {name}")
        if startup.get("trusted_folder_persisted") is not False:
            errors.append(f"trusted folder persisted: {name}")
        if startup.get("workdir_unchanged") is not True:
            errors.append(f"workdir changed: {name}")
        if startup.get("disposable_cleaned") is not True:
            errors.append(f"disposable home not cleaned: {name}")
        for label, topic in sc.get("help", {}).items():
            if topic.get("clean_exit") is not True:
                errors.append(f"help not clean: {name}/{label}")
            if topic.get("trust_prompt_seen") is not False:
                errors.append(f"help showed trust prompt: {name}/{label}")
            if topic.get("workdir_unchanged") is not True:
                errors.append(f"help changed workdir: {name}/{label}")
            if topic.get("disposable_cleaned") is not True:
                errors.append(f"help disposable home not cleaned: {name}/{label}")
        interruption = sc.get("interrupt_exit", {})
        if interruption.get("interrupts_to_exit") != 2:
            errors.append(f"unexpected interrupt count: {name}")
        if interruption.get("exit_status") != 0:
            errors.append(f"unexpected interrupt exit status: {name}")
        if interruption.get("signal") is not None:
            errors.append(f"interrupt ended by signal: {name}")
        if interruption.get("shutdown_text_seen") is not True:
            errors.append(f"shutdown text missing: {name}")
        if interruption.get("workdir_unchanged") is not True:
            errors.append(f"interrupt changed workdir: {name}")
        if interruption.get("trusted_folder_persisted") is not False:
            errors.append(f"interrupt persisted trust: {name}")
        if interruption.get("disposable_cleaned") is not True:
            errors.append(f"interrupt disposable home not cleaned: {name}")
    if not report.get("limits"):
        errors.append("limits missing")
    return errors


def parse_args(argv: list[str]):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--entry", type=Path, default=DEFAULT_ENTRY)
    parser.add_argument("--node", type=Path, default=DEFAULT_NODE)
    parser.add_argument("--bun", type=Path, default=DEFAULT_BUN)
    parser.add_argument("--ozma-js", type=Path, default=DEFAULT_OZMA)
    parser.add_argument(
        "--output",
        type=Path,
        default=HERE / "results" / "session.json",
    )
    parser.add_argument("--net-check-only", action="store_true")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    args = parse_args(sys.argv[1:] if argv is None else argv)
    policy = enforce_network_policy()
    if args.net_check_only:
        print(json.dumps(policy, indent=2, sort_keys=True))
        return 0

    entry = args.entry.resolve(strict=True)
    package_root = entry.parent
    binaries = {
        "node": args.node.resolve(strict=True),
        "bun": args.bun.resolve(strict=True),
        "ozma": args.ozma_js.resolve(strict=True),
    }
    entry_before = sha256_file(entry)
    if entry_before != EXPECTED_ENTRY_SHA256:
        raise SystemExit(
            "entry hash does not match pinned Copilot 0.0.369 JavaScript"
        )
    tree_before, file_count = tree_digest(package_root)
    readme_path = package_root / "README.md"
    readme_text = readme_path.read_text(encoding="utf-8")

    hosts = {}
    help_texts: dict[str, dict[str, str]] = {}
    for name, binary in binaries.items():
        hosts[name], help_texts[name] = run_host(binary, entry)

    entry_after = sha256_file(entry)
    tree_after, file_count_after = tree_digest(package_root)
    package_unchanged = (
        entry_before == entry_after
        and tree_before == tree_after
        and file_count == file_count_after
    )

    provider_capability = documented_features(help_texts["node"], readme_text)
    behavior = {
        name: _behavior_view(hosts[name]["scenarios"]) for name in hosts
    }
    parity = {}
    for key in ("startup_decline", "interrupt_exit"):
        parity[key] = all(
            behavior[name][key] == behavior["node"][key] for name in behavior
        )
    help_parity = True
    help_topic_labels = [label for label, _ in HELP_TOPICS]
    for label in help_topic_labels:
        hashes = {
            hosts[name]["scenarios"]["help"][label]["stdout_sha256"]
            for name in hosts
        }
        statuses = {
            hosts[name]["scenarios"]["help"][label]["exit_status"] for name in hosts
        }
        if len(hashes) != 1 or statuses != {0}:
            help_parity = False
    parity["help_bytes"] = help_parity
    parity["help"] = all(
        behavior[name]["help"] == behavior["node"]["help"] for name in behavior
    )
    no_mutation = bool(
        package_unchanged
        and all(
            host["scenarios"]["startup_decline"]["workdir_unchanged"]
            and host["scenarios"]["startup_decline"]["disposable_cleaned"]
            and host["scenarios"]["startup_decline"]["trusted_folder_persisted"]
            is False
            and host["scenarios"]["interrupt_exit"]["workdir_unchanged"]
            and host["scenarios"]["interrupt_exit"]["disposable_cleaned"]
            and all(
                topic["workdir_unchanged"]
                and topic["disposable_cleaned"]
                and topic["trust_prompt_seen"] is False
                for topic in host["scenarios"]["help"].values()
            )
            for host in hosts.values()
        )
    )
    parity["no_mutation"] = no_mutation
    parity["all_required"] = all(parity.values())

    report = {
        "pilot": "J5/J9 interactive session feasibility",
        "scope": (
            "Unmodified @github/copilot 0.0.369 JavaScript entry in disposable "
            "PTYs across Node, Bun and ozma-js; documented provider capability, "
            "real startup/trust-decline/help/resize/interrupt/clean-exit and "
            "no-mutation parity."
        ),
        "package": {
            "name": "@github/copilot",
            "version": EXPECTED_VERSION,
            "commit": EXPECTED_COMMIT,
            "entry_sha256": entry_before,
            "entry_unchanged": entry_before == entry_after,
            "package_tree_sha256": tree_before,
            "package_tree_sha256_after": tree_after,
            "file_count": file_count,
            "unchanged": package_unchanged,
        },
        "network": policy,
        "provider_capability": provider_capability,
        "requirements": {
            "documented_account_free_loopback_provider": provider_capability[
                "account_free_loopback_provider"
            ],
            "interactive_provider_test_performed": False,
            "provider_test_skipped_reason": provider_capability["conclusion"],
            "credentials_used": False,
            "login_attempted": False,
            "ambient_user_home_used": False,
            "external_network_allowed": False,
            "network_denial_enforced": True,
            "pty_startup_tested": True,
            "pty_trust_decline_tested": True,
            "pty_help_tested": True,
            "pty_resize_tested": True,
            "pty_interrupt_tested": True,
            "clean_exit_tested": True,
            "no_mutation_verified": no_mutation,
        },
        "hosts": hosts,
        "parity": parity,
        "limits": build_limits(),
    }

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    errors = validate_report(report)
    if errors:
        for error in errors:
            print(f"FAIL: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
