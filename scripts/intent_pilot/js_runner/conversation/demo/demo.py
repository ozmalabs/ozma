#!/usr/bin/env python3
"""Self-contained Linux source demo for Copilot 1.0.63 noninteractive -p.

The demo retrieves the pinned @github/copilot@1.0.63 package from its shipped
registry lockfile, builds the existing host through ../engine24/portable.sh
(Node 24.22.1, libnode.so.137), builds the dispatch addon and conversation
profile selector in private external Cargo target directories, and runs the
unchanged official npm-loader.js (default) or index.js (--direct-entry
control) with a deterministic synthetic Anthropic Messages provider on
loopback inside a private Linux user/network namespace.

Only one fixed prompt and one exact visible reply are used.  There is no
login, no provider credential, no user input, no tool permission, no arbitrary
work directory and no external Copilot/Node CLI execution.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import importlib.util
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import urllib.parse
import urllib.request
from contextlib import contextmanager
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
JS_RUNNER = HERE.parent.parent
PROBE_PATH = JS_RUNNER / "session" / "newer" / "probe.py"
DISPATCH_DIR = JS_RUNNER / "dispatch"
PROFILE_DIR = JS_RUNNER / "conversation" / "profile"
ENGINE24_DIR = JS_RUNNER / "conversation" / "engine24"
PORTABLE_SH = ENGINE24_DIR / "portable.sh"
PRELOAD_SRC = DISPATCH_DIR / "preload.cjs"
DEFAULT_LOCKFILE = HERE / "package-lock.json"

COPILOT_VERSION = "1.0.63"
COPILOT_COMMIT = "c440c72e8c"
ENGINE24_NODE_VERSION = "24.22.1"
ENGINE24_LIBNODE_SHA256 = (
    "60cdfb2098094ea576bcf87f2e9afe0245b06f4f64ef7b46c8bc43eb6ffc67f6"
)
ENGINE24_LIBNODE_BASENAME = "libnode.so.137"
MODEL = "claude-sonnet-4.6"
PROMPT = "Reply OK"
REPLY = "OK"
EXPECTED_STDOUT = b"OK\n\n"
ENTRY_LOADER = "npm-loader.js"
ENTRY_DIRECT = "index.js"
FIXED_APP_ARGS = (
    "-p",
    PROMPT,
    "--disable-builtin-mcps",
    "--no-auto-update",
    "--model",
    MODEL,
)

COPILOT_ENTRY_SHA256 = (
    "b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d"
)
COPILOT_APP_SHA256 = (
    "4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03"
)
COPILOT_LOADER_SHA256 = (
    "75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b"
)
COPILOT_PACKAGE_SHA256 = (
    "0891333133e93d0f81dead37b6d07ae9117c13bbdcc3670478e2e9c325d4e661"
)
COPILOT_RUNTIME_SHA256 = (
    "ac6f36a82c72c552a2927b1b06c6b297ccdf6072d52b879ab365e6090f523150"
)
COPILOT_TREE_SHA256 = (
    "067ea5edc3979a266acf42298ea95308a5cb38a4c5df073807c6b5d2a29657f9"
)
COPILOT_TREE_FILES = 316

COPILOT_REL = Path("node_modules/@github/copilot")
EXPECTED_LIB_FILES = {
    "npm-loader.js": (COPILOT_LOADER_SHA256, 1_310),
    "index.js": (COPILOT_ENTRY_SHA256, 16_030),
    "app.js": (COPILOT_APP_SHA256, 9_904_363),
    "package.json": (COPILOT_PACKAGE_SHA256, 2_271),
    "prebuilds/linux-x64/runtime.node": (COPILOT_RUNTIME_SHA256, 37_386_920),
}

EXPECTED_LOCK_PINS = {
    "node_modules/@github/copilot": {
        "version": "1.0.63",
        "resolved": "https://registry.npmjs.org/@github/copilot/-/copilot-1.0.63.tgz",
        "integrity": (
            "sha512-e8DRYiWJQc4kepVXsXjC8vpDU2FXS/TfR+Z6p/KAojfcwIUZzKMAfCV5"
            "D1lD25hV4CryVH1Z9t7mHqChickj0Q=="
        ),
    },
    "node_modules/detect-libc": {
        "version": "2.1.2",
        "resolved": "https://registry.npmjs.org/detect-libc/-/detect-libc-2.1.2.tgz",
        "integrity": (
            "sha512-Btj2BOOO83o3WyH59e8MgXsxEQVcarkUOpEYrubB0urwnN10yQ364rsiByU11"
            "nZlqWYZm05i/of7io4mzihBtQ=="
        ),
    },
    "node_modules/os-theme": {
        "version": "0.0.8",
        "resolved": "https://registry.npmjs.org/os-theme/-/os-theme-0.0.8.tgz",
        "integrity": (
            "sha512-u1q3bLSv5uMHNIiPItkfDrHXu6ZFs2juwqxWREFM/uVBa+7Kkhy2v49LmJev"
            "2JcinGwqiEccElB/XsH9gwasuA=="
        ),
    },
    "node_modules/typescript": {
        "version": "5.9.3",
        "resolved": "https://registry.npmjs.org/typescript/-/typescript-5.9.3.tgz",
        "integrity": (
            "sha512-jl1vZzPDinLr9eUt3J/t7V6FgNEw9QjvBPdysz9KfQDD41fQrC2Y4vKQ"
            "diaUpFT4bXlb1RHhLpp8wtm6M5TgSw=="
        ),
    },
}

OPTIONAL_NATIVE_PACKAGES = (
    "copilot-linux-x64",
    "copilot-linux-arm64",
    "copilot-linuxmusl-x64",
    "copilot-linuxmusl-arm64",
    "copilot-darwin-x64",
    "copilot-darwin-arm64",
    "copilot-win32-x64",
    "copilot-win32-arm64",
)

CREDENTIAL_ENV_KEYS = (
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "COPILOT_GITHUB_TOKEN",
    "GITHUB_PERSONAL_ACCESS_TOKEN",
    "COPILOT_PROVIDER_API_KEY",
    "COPILOT_PROVIDER_BEARER_TOKEN",
)
OZMA_ENV_KEYS = (
    "OZMA_JS_ENTRY",
    "OZMA_JS_APP",
    "OZMA_JS_DISPATCH",
    "OZMA_JS_ADDON",
    "OZMA_JS_STATS",
    "OZMA_JS_ATTRIBUTION",
)
MAX_TARBALL_BYTES = 300 * 1024 * 1024


class DemoError(RuntimeError):
    pass


def _load_probe():
    if not PROBE_PATH.is_file():
        raise DemoError(f"reused probe helper not found: {PROBE_PATH}")
    spec = importlib.util.spec_from_file_location("ozma_newer_probe", str(PROBE_PATH))
    if spec is None or spec.loader is None:
        raise DemoError(f"cannot load reused probe helper: {PROBE_PATH}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


probe = _load_probe()


def sha256_file(path: Path) -> str:
    return probe.sha256_file(path)


def sha256_bytes(data: bytes) -> str:
    return probe.sha256_bytes(data)


def _temp_base() -> str:
    preferred = Path("/tmp/opencode")
    return str(preferred) if preferred.is_dir() else tempfile.gettempdir()


def _chmod_private(path: Path) -> None:
    try:
        os.chmod(path, 0o700)
    except OSError:
        pass


def entry_label(direct_entry: bool) -> str:
    return ENTRY_DIRECT if direct_entry else ENTRY_LOADER


def _validate_registry_url(url: str) -> None:
    parts = urllib.parse.urlsplit(url)
    if parts.scheme != "https" or parts.hostname != "registry.npmjs.org":
        raise DemoError(f"unsupported module URL in lockfile: {url!r}")
    if parts.username or parts.password or parts.query or parts.fragment:
        raise DemoError(f"module URL must not carry credentials/query/fragment: {url!r}")
    if not parts.path.startswith("/"):
        raise DemoError(f"invalid module URL path: {url!r}")


def load_pinned_packages(lockfile: Path = DEFAULT_LOCKFILE) -> list[dict[str, str]]:
    try:
        data = json.loads(Path(lockfile).read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise DemoError(f"cannot read pinned lockfile {lockfile}: {exc}") from exc
    packages = data.get("packages")
    if not isinstance(packages, dict):
        raise DemoError("lockfile has no packages table")
    root = packages.get("")
    expected_root = {"@github/copilot": COPILOT_VERSION}
    if not isinstance(root, dict) or root.get("dependencies") != expected_root:
        raise DemoError("lockfile root dependencies are not the exact pinned versions")

    entries: list[dict[str, str]] = []
    for key, entry in packages.items():
        if key == "":
            continue
        if not isinstance(entry, dict):
            raise DemoError(f"lockfile package record is not an object: {key}")
        if not isinstance(key, str) or not key.startswith("node_modules/"):
            raise DemoError(f"unexpected lockfile package key: {key!r}")
        resolved = entry.get("resolved")
        integrity = entry.get("integrity")
        if not isinstance(resolved, str) or not isinstance(integrity, str):
            raise DemoError(f"lockfile entry lacks resolved/integrity: {key}")
        _validate_registry_url(resolved)
        if not integrity.startswith("sha512-"):
            raise DemoError(f"lockfile entry lacks sha512 SRI: {key}")
        try:
            digest = base64.b64decode(integrity[len("sha512-") :], validate=True)
        except (ValueError, TypeError) as exc:
            raise DemoError(f"invalid SRI for {key}: {exc}") from exc
        if len(digest) != 64:
            raise DemoError(f"invalid sha512 SRI length for {key}")
        if entry.get("optional") is True:
            continue
        pin = EXPECTED_LOCK_PINS.get(key)
        if pin is None:
            raise DemoError(f"unexpected non-optional package in lockfile: {key}")
        for field in ("version", "resolved", "integrity"):
            if entry.get(field) != pin[field]:
                raise DemoError(
                    f"lockfile {field} mismatch for {key}: "
                    f"{entry.get(field)!r} != {pin[field]!r}"
                )
        entries.append(
            {
                "key": key,
                "name": key[len("node_modules/") :],
                "version": pin["version"],
                "resolved": pin["resolved"],
                "integrity": pin["integrity"],
            }
        )
    present = {entry["key"] for entry in entries}
    missing = sorted(set(EXPECTED_LOCK_PINS) - present)
    if missing:
        raise DemoError("lockfile is missing non-optional pins: " + ", ".join(missing))
    entries.sort(key=lambda item: item["key"])
    return entries


def verify_tarball_sri(path: Path, integrity: str) -> None:
    if not integrity.startswith("sha512-"):
        raise DemoError(f"unsupported SRI algorithm: {integrity!r}")
    digest = hashlib.sha512()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    actual = "sha512-" + base64.b64encode(digest.digest()).decode("ascii")
    if not hmac.compare_digest(actual, integrity):
        raise DemoError(
            f"tarball SRI mismatch for {path.name}: expected {integrity}, got {actual}"
        )


def download_https(url: str, destination: Path) -> None:
    _validate_registry_url(url)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    request = urllib.request.Request(
        url, headers={"User-Agent": "ozma-js-chat-demo/1"}
    )
    try:
        with opener.open(request, timeout=180) as response:
            final = urllib.parse.urlsplit(response.geturl())
            if final.scheme != "https" or final.hostname != "registry.npmjs.org":
                raise DemoError(f"unexpected redirect target: {response.geturl()!r}")
            length = response.headers.get("Content-Length")
            if length is not None and int(length) > MAX_TARBALL_BYTES:
                raise DemoError(f"tarball too large for {url}")
            total = 0
            with destination.open("wb") as stream:
                while True:
                    chunk = response.read(1024 * 1024)
                    if not chunk:
                        break
                    total += len(chunk)
                    if total > MAX_TARBALL_BYTES:
                        raise DemoError(f"tarball exceeds size limit for {url}")
                    stream.write(chunk)
    except DemoError:
        raise
    except Exception as exc:  # urllib raises several exception classes
        raise DemoError(f"failed to retrieve {url}: {exc}") from exc


def verify_pinned_package_dir(package_dir: Path) -> dict[str, Any]:
    package_dir = Path(package_dir)
    metadata_path = package_dir / "package.json"
    if not metadata_path.is_file():
        raise DemoError(f"missing Copilot package metadata: {metadata_path}")
    try:
        metadata = json.loads(metadata_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise DemoError(f"cannot read Copilot package metadata: {exc}") from exc
    if metadata.get("name") != "@github/copilot":
        raise DemoError("installed package is not @github/copilot")
    if metadata.get("version") != COPILOT_VERSION:
        raise DemoError(
            f"Copilot version mismatch: {metadata.get('version')!r} != {COPILOT_VERSION!r}"
        )
    if metadata.get("buildMetadata", {}).get("gitCommit") != COPILOT_COMMIT:
        raise DemoError("Copilot commit is not pinned c440c72e8c")
    files: dict[str, dict[str, Any]] = {}
    for relative, (expected_sha, expected_bytes) in EXPECTED_LIB_FILES.items():
        path = package_dir / relative
        if not path.is_file():
            raise DemoError(f"missing pinned Copilot file: {relative}")
        actual_bytes = path.stat().st_size
        actual_sha = sha256_file(path)
        if actual_bytes != expected_bytes or actual_sha != expected_sha:
            raise DemoError(f"hash/size mismatch for Copilot file: {relative}")
        files[relative] = {"bytes": actual_bytes, "sha256": actual_sha}
    tree_sha, file_count = probe.tree_digest(package_dir)
    if tree_sha != COPILOT_TREE_SHA256 or file_count != COPILOT_TREE_FILES:
        raise DemoError(
            "Copilot package tree mismatch: "
            f"{file_count} files {tree_sha} != {COPILOT_TREE_FILES} files "
            f"{COPILOT_TREE_SHA256}"
        )
    return {
        "version": COPILOT_VERSION,
        "commit": COPILOT_COMMIT,
        "files": files,
        "tree_sha256": tree_sha,
        "file_count": file_count,
    }


def verify_installed_modules(root: Path) -> dict[str, Any]:
    root = Path(root)
    node_modules = root / "node_modules"
    package_dir = node_modules / "@github/copilot"
    copilot = verify_pinned_package_dir(package_dir)
    github_scope = node_modules / "@github"
    github_children = sorted(path.name for path in github_scope.iterdir())
    if github_children != ["copilot"]:
        raise DemoError(f"optional GitHub packages unexpectedly present: {github_children}")
    if (node_modules / "@os-theme").exists():
        raise DemoError("optional @os-theme platform package unexpectedly present")
    expected_deps = {
        "detect-libc": "2.1.2",
        "os-theme": "0.0.8",
        "typescript": "5.9.3",
    }
    for name, expected in expected_deps.items():
        metadata_path = node_modules / name / "package.json"
        try:
            version = json.loads(metadata_path.read_text(encoding="utf-8")).get(
                "version"
            )
        except (OSError, ValueError) as exc:
            raise DemoError(f"cannot read dependency metadata for {name}: {exc}") from exc
        if version != expected:
            raise DemoError(f"dependency version mismatch for {name}: {version!r}")
    for optional in OPTIONAL_NATIVE_PACKAGES:
        if (node_modules / "@github" / optional).exists() or (
            node_modules / optional
        ).exists():
            raise DemoError(f"optional native package unexpectedly present: {optional}")
    for optional in (
        "node_modules/@github/copilot-linux-x64",
        "node_modules/@github/copilot-linux-arm64",
        "node_modules/@github/copilot-linuxmusl-x64",
        "node_modules/@github/copilot-linuxmusl-arm64",
        "node_modules/@github/copilot-darwin-x64",
        "node_modules/@github/copilot-darwin-arm64",
        "node_modules/@github/copilot-win32-x64",
        "node_modules/@github/copilot-win32-arm64",
    ):
        if (root / optional).exists():
            raise DemoError(f"optional package present: {optional}")
    return {"copilot": copilot}


def _npm_environment(tmp: Path) -> dict[str, str]:
    home = tmp / "home"
    userconfig = home / ".npmrc"
    globalconfig = home / ".npmrc-global"
    userconfig.write_text("", encoding="utf-8")
    globalconfig.write_text("", encoding="utf-8")
    return {
        "HOME": str(home),
        "TMPDIR": str(tmp),
        "PATH": "/usr/local/bin:/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "npm_config_cache": str(tmp / "npm-cache"),
        "npm_config_userconfig": str(userconfig),
        "npm_config_globalconfig": str(globalconfig),
        "npm_config_update_notifier": "false",
        "npm_config_fund": "false",
        "npm_config_audit": "false",
        "npm_config_ignore_scripts": "true",
        "NO_COLOR": "1",
    }


def install_pinned_modules(
    out: Path, tmp: Path, lockfile: Path = DEFAULT_LOCKFILE
) -> dict[str, Any]:
    entries = load_pinned_packages(lockfile)
    download_root = tmp / "download"
    download_root.mkdir(mode=0o700)
    tarballs: list[Path] = []
    verified: list[dict[str, str]] = []
    print(
        f"Retrieving {len(entries)} pinned npm packages with exact SRI from "
        f"{lockfile.name} (optional packages omitted)...",
        file=sys.stderr,
    )
    for entry in entries:
        safe_name = entry["name"].replace("/", "_").replace("@", "")
        target = download_root / f"{safe_name}-{entry['version']}.tgz"
        download_https(entry["resolved"], target)
        if not target.is_file() or target.is_symlink():
            raise DemoError(f"tarball was not written safely: {target}")
        verify_tarball_sri(target, entry["integrity"])
        tarballs.append(target)
        verified.append(
            {
                "name": entry["name"],
                "version": entry["version"],
                "integrity": entry["integrity"],
            }
        )

    npm = shutil.which("npm", path="/usr/local/bin:/usr/bin:/bin")
    if not npm:
        raise DemoError("npm executable not found in /usr/local/bin:/usr/bin:/bin")
    stage = tmp / "stage"
    stage.mkdir(mode=0o700)
    (stage / "package.json").write_text(
        json.dumps(
            {"name": "ozma-chat-demo-stage", "private": True, "version": "0.0.0"},
            sort_keys=True,
        )
        + "\n",
        encoding="utf-8",
    )
    command = [
        npm,
        "install",
        "--prefix",
        str(stage),
        "--ignore-scripts",
        "--omit=optional",
        "--no-audit",
        "--no-fund",
        "--offline",
        "--no-save",
        "--package-lock=false",
        "--loglevel=error",
        *[str(tarball) for tarball in tarballs],
    ]
    result = subprocess.run(
        command,
        env=_npm_environment(tmp),
        cwd=str(tmp),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=300,
    )
    if result.returncode != 0:
        raise DemoError(
            "npm offline install from verified tarballs failed:\n"
            + (result.stdout or "")
            + (result.stderr or "")
        )
    staged_modules = stage / "node_modules"
    if staged_modules.is_symlink() or not staged_modules.is_dir():
        raise DemoError("npm did not create a safe node_modules directory")
    verify_installed_modules(stage)
    target_modules = out / "node_modules"
    if target_modules.exists() or target_modules.is_symlink():
        raise DemoError(f"refusing to replace existing node_modules: {target_modules}")
    shutil.move(str(staged_modules), str(target_modules))
    info = verify_installed_modules(out)
    info["tarballs_verified"] = verified
    return info


def ensure_new_out(raw: Path) -> Path:
    raw = Path(raw)
    if raw.is_symlink():
        raise DemoError(f"refusing symlink build output directory: {raw}")
    if raw.exists():
        if not raw.is_dir():
            raise DemoError(f"refusing non-directory build output: {raw}")
        if any(raw.iterdir()):
            raise DemoError(
                f"refusing non-empty build output directory {raw}; "
                "use a new build directory"
            )
    else:
        raw.mkdir(parents=True, exist_ok=True, mode=0o700)
    resolved = raw.resolve(strict=True)
    if resolved.is_symlink() or not resolved.is_dir():
        raise DemoError(f"refusing unsafe build output directory: {raw}")
    return resolved


def _build_environment(tmp: Path) -> dict[str, str]:
    orig_path = os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin")
    orig_home = os.environ.get("HOME", "")
    cargo_home = os.environ.get("CARGO_HOME", "")
    if not cargo_home and orig_home and (Path(orig_home) / ".cargo").is_dir():
        cargo_home = str(Path(orig_home) / ".cargo")
    rustup_home = os.environ.get("RUSTUP_HOME", "")
    if not rustup_home and orig_home and (Path(orig_home) / ".rustup").is_dir():
        rustup_home = str(Path(orig_home) / ".rustup")
    env = {
        "PATH": orig_path,
        "HOME": str(tmp / "home"),
        "TMPDIR": str(tmp),
        "LANG": "C.UTF-8",
    }
    if cargo_home:
        env["CARGO_HOME"] = cargo_home
    if rustup_home:
        env["RUSTUP_HOME"] = rustup_home
    for name in ("CC", "CXX", "AR", "CARGO", "RUSTC", "RUSTDOC", "RUSTUP_TOOLCHAIN"):
        if os.environ.get(name):
            env[name] = os.environ[name]
    for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"):
        if os.environ.get(name):
            env[name] = os.environ[name]
        lower = name.lower()
        if os.environ.get(lower):
            env[lower] = os.environ[lower]
    return env


def _cargo_build(
    label: str,
    manifest: Path,
    target_dir: Path,
    log_path: Path,
    env: dict[str, str],
    online: bool,
) -> Path:
    if not manifest.is_file():
        raise DemoError(f"missing {label} manifest: {manifest}")
    cargo = shutil.which("cargo", path=env.get("PATH", "")) or shutil.which("cargo")
    if not cargo:
        raise DemoError("cargo executable not found")
    base = [
        cargo,
        "build",
        "--manifest-path",
        str(manifest),
        "--locked",
        "--release",
        "--target-dir",
        str(target_dir),
    ]
    print(f"Building {label} (offline, --locked, external target-dir)...", file=sys.stderr)
    offline_env = dict(env)
    offline_env["CARGO_NET_OFFLINE"] = "true"
    result = subprocess.run(
        [*base, "--offline"],
        env=offline_env,
        cwd=str(manifest.parent),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    log_path.write_text(result.stdout or "", encoding="utf-8")
    if result.returncode != 0 and online:
        print(
            f"Offline Cargo build for {label} failed; retrying with online access "
            "because --online was explicit.",
            file=sys.stderr,
        )
        tail = (result.stdout or "")[-4000:]
        if tail:
            print(tail, file=sys.stderr)
        online_env = dict(env)
        online_env.pop("CARGO_NET_OFFLINE", None)
        result = subprocess.run(
            base,
            env=online_env,
            cwd=str(manifest.parent),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        log_path.write_text(result.stdout or "", encoding="utf-8")
    if result.returncode != 0:
        tail = (result.stdout or "")[-4000:]
        if tail:
            print(tail, file=sys.stderr)
        extra = ""
        if label == "profile":
            extra = " (conversation/profile selector must build before selector mode)"
        raise DemoError(f"Cargo build failed for {label}{extra}")
    return target_dir


def build_layout(out: Path, host_only: bool, online: bool) -> dict[str, Any]:
    if sys.platform != "linux" or os.uname().machine != "x86_64":
        raise DemoError("Linux x86-64 is required")
    out = ensure_new_out(out)
    if not shutil.which("cargo"):
        raise DemoError("cargo is required")
    if not shutil.which("npm", path="/usr/local/bin:/usr/bin:/bin"):
        raise DemoError("npm is required")
    if not PORTABLE_SH.is_file() or not os.access(PORTABLE_SH, os.X_OK):
        raise DemoError(
            f"missing or non-executable sibling engine24 portable builder: {PORTABLE_SH}"
        )
    tmp = Path(tempfile.mkdtemp(prefix="ozma-chat-demo-build-", dir=_temp_base()))
    try:
        _chmod_private(tmp)
        for name in ("home", "work", "npm-cache", "logs", "targets"):
            directory = tmp / name
            directory.mkdir(mode=0o700)
        modules_info = install_pinned_modules(out, tmp)
        env = _build_environment(tmp)

        engine_out = out / "engine24"
        print(
            "Building host via sibling engine24/portable.sh "
            f"(Node {ENGINE24_NODE_VERSION}, {ENGINE24_LIBNODE_BASENAME})...",
            file=sys.stderr,
        )
        portable_result = subprocess.run(
            [str(PORTABLE_SH), str(engine_out)],
            env=env,
            cwd=str(JS_RUNNER),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=900,
        )
        if portable_result.stderr:
            print(portable_result.stderr.rstrip(), file=sys.stderr)
        if portable_result.returncode != 0:
            raise DemoError(
                "engine24/portable.sh host build failed:\n"
                + (portable_result.stdout or "")
                + (portable_result.stderr or "")
            )
        host_bin = engine_out / "ozma-js"
        libnode = engine_out / "libnode24" / ENGINE24_LIBNODE_BASENAME
        if not host_bin.is_file() or not os.access(host_bin, os.X_OK):
            raise DemoError(f"engine24/portable.sh did not produce executable: {host_bin}")
        if not libnode.is_file() or sha256_file(libnode) != ENGINE24_LIBNODE_SHA256:
            raise DemoError(f"engine24 libnode mismatch or missing: {libnode}")

        artifacts: dict[str, Path] = {}
        specs = [
            ("dispatch", DISPATCH_DIR / "Cargo.toml", "libozma_dispatch.so"),
        ]
        if not host_only:
            specs.append(("profile", PROFILE_DIR / "Cargo.toml", "ozma-chat-run"))
        for label, manifest, filename in specs:
            target = tmp / "targets" / label
            _cargo_build(
                label,
                manifest,
                target,
                tmp / "logs" / f"cargo-{label}.log",
                env,
                online,
            )
            artifact = target / "release" / filename
            if not artifact.is_file():
                raise DemoError(f"expected build artifact was not produced: {artifact}")
            artifacts[label] = artifact
        if not PRELOAD_SRC.is_file():
            raise DemoError(f"missing dispatch preload source: {PRELOAD_SRC}")
        for target in (
            out / "ozma-chat-run",
            out / "libozma_dispatch.so",
            out / "dispatch",
        ):
            if target.exists() or target.is_symlink():
                raise DemoError(f"refusing to overwrite build artifact: {target}")
        shutil.copyfile(artifacts["dispatch"], out / "libozma_dispatch.so")
        os.chmod(out / "libozma_dispatch.so", 0o755)
        dispatch_dir = out / "dispatch"
        dispatch_dir.mkdir(mode=0o700)
        shutil.copyfile(PRELOAD_SRC, dispatch_dir / "preload.cjs")
        os.chmod(dispatch_dir / "preload.cjs", 0o644)
        if not host_only:
            shutil.copyfile(artifacts["profile"], out / "ozma-chat-run")
            os.chmod(out / "ozma-chat-run", 0o755)
        layout = verify_layout(out, require_runner=not host_only)
        layout["host_only"] = host_only
        layout["modules"] = modules_info
        return layout
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def verify_layout(out: Path, require_runner: bool) -> dict[str, Any]:
    out = Path(out)
    if out.is_symlink() or not out.is_dir():
        raise DemoError(f"build layout directory not found: {out}")
    out = out.resolve()
    modules = verify_installed_modules(out)

    def require(path: Path, label: str, executable: bool = False) -> Path:
        if path.is_symlink() or not path.is_file():
            raise DemoError(f"missing build artifact ({label}): {path}")
        if executable and not os.access(path, os.X_OK):
            raise DemoError(f"build artifact is not executable ({label}): {path}")
        return path

    host = require(out / "engine24" / "ozma-js", "host", executable=True)
    libnode = require(
        out / "engine24" / "libnode24" / ENGINE24_LIBNODE_BASENAME, "libnode"
    )
    if sha256_file(libnode) != ENGINE24_LIBNODE_SHA256:
        raise DemoError(f"engine24 libnode SHA-256 mismatch: {libnode}")
    preload = require(out / "dispatch" / "preload.cjs", "preload")
    addon = require(out / "libozma_dispatch.so", "addon")
    entry_loader = require(out / COPILOT_REL / ENTRY_LOADER, "loader entry")
    entry_direct = require(out / COPILOT_REL / ENTRY_DIRECT, "direct entry")
    runner = (
        require(out / "ozma-chat-run", "selector runner", executable=True)
        if require_runner
        else None
    )
    paths = {
        "out": str(out),
        "host": str(host),
        "libnode": str(libnode),
        "preload": str(preload),
        "addon": str(addon),
        "entry_loader": str(out / COPILOT_REL / ENTRY_LOADER),
        "entry_direct": str(out / COPILOT_REL / ENTRY_DIRECT),
        "runner": str(runner) if runner is not None else None,
    }
    # Touch the computed paths so an unexpected regression is caught here.
    assert Path(paths["entry_loader"]) == entry_loader
    assert Path(paths["entry_direct"]) == entry_direct
    return {
        "paths": paths,
        "modules": modules,
        "libnode_sha256": ENGINE24_LIBNODE_SHA256,
    }


def _sensitive_header(name: str) -> bool:
    lower = name.lower()
    return (
        "auth" in lower
        or "token" in lower
        or "api-key" in lower
        or "api_key" in lower
        or lower in {"cookie", "x-goog-api-key", "proxy-authorization"}
    )


class StrictModel(probe.Model):
    """probe.Model plus header-name auditing without recording values."""

    def _record(self, method: str, body: bytes, payload: dict):
        headers = sorted({str(name).lower() for name in self.headers.keys()})
        sensitive = sorted(name for name in headers if _sensitive_header(name))
        with self.server.record_lock:
            self.server.all_header_names.update(headers)
            self.server.sensitive_headers.update(sensitive)
        super()._record(method, body, payload)


@contextmanager
def strict_model_server(reply: str, release_event, on_request=None):
    server = ThreadingHTTPServer(("127.0.0.1", 0), StrictModel)
    server.reply = reply
    server.requests = []
    server.record_lock = threading.Lock()
    server.release_event = release_event
    server.on_request = on_request
    server.all_header_names = set()
    server.sensitive_headers = set()
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield server
    finally:
        if release_event is not None:
            release_event.set()
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def build_selector_argv(
    paths: dict[str, str], disable: bool, low_memory: bool
) -> list[str]:
    argv = [
        paths["runner"],
        "--host",
        paths["host"],
        "--preload",
        paths["preload"],
        "--addon",
        paths["addon"],
        "--stats",
    ]
    if disable:
        argv.append("--disable")
    if low_memory:
        argv.append("--low-memory")
    argv.append(paths["entry"])
    argv.extend(FIXED_APP_ARGS)
    return argv


def build_host_only_command(
    paths: dict[str, str], disable: bool, low_memory: bool
) -> tuple[list[str], dict[str, str]]:
    argv = [paths["host"]]
    extra_env: dict[str, str] = {}
    if low_memory:
        argv.append("--optimize-for-size")
    if disable:
        argv.append(paths["entry"])
    else:
        argv.extend(["--require", paths["preload"], paths["entry"]])
        entry = Path(paths["entry"])
        extra_env = {
            "OZMA_JS_ENTRY": str(entry),
            "OZMA_JS_APP": str(entry.parent / "app.js"),
            "OZMA_JS_DISPATCH": "posix-path-v1",
            "OZMA_JS_ADDON": paths["addon"],
            "OZMA_JS_STATS": "1",
        }
    argv.extend(FIXED_APP_ARGS)
    return argv, extra_env


def _resolve_file(value: str, label: str) -> Path:
    path = Path(value)
    if not path.is_absolute():
        path = (Path.cwd() / path).resolve()
    else:
        path = path.resolve()
    if not path.is_file():
        raise DemoError(f"explicit {label} path is not a regular file: {path}")
    return path


def resolve_explicit_paths(args: argparse.Namespace) -> dict[str, str]:
    values = {
        "host": args.host,
        "preload": args.preload,
        "addon": args.addon,
        "entry": args.entry,
    }
    missing = [name for name, value in values.items() if value is None]
    if missing:
        raise DemoError(
            "--host-only with explicit paths requires --host, --preload, --addon "
            "and --entry; missing: " + ", ".join(missing)
        )
    resolved: dict[str, str] = {}
    for name, value in values.items():
        resolved[name] = str(_resolve_file(value, name))
    if not os.access(resolved["host"], os.X_OK):
        raise DemoError(f"explicit host is not executable: {resolved['host']}")
    entry = Path(resolved["entry"])
    expected_name = entry_label(args.direct_entry)
    if entry.name != expected_name:
        raise DemoError(
            f"explicit entry must be {expected_name} "
            f"({'--direct-entry' if args.direct_entry else 'default loader mode'}); "
            f"got {entry}"
        )
    verify_pinned_package_dir(entry.parent)
    resolved["app"] = str((entry.parent / "app.js").resolve())
    return resolved


def _kill_process_group(proc: subprocess.Popen) -> None:
    if proc.poll() is not None:
        return
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        try:
            proc.kill()
        except ProcessLookupError:
            pass
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        pass


def capture_entry_argument_proof(root_pid: int, expected_entry: Path) -> dict[str, Any]:
    """Record host entry/preamble arguments independently of probe's helper.

    probe.capture_proc_proof picks the first .js/.mjs/.cjs argument, which is
    the --require preload path when dispatch is enabled.  This parser follows
    the fixed host option shape (--optimize-for-size, --require PRELOAD, ENTRY)
    so the actual entry passed to every process is audited as well.
    """
    expected = str(Path(expected_entry).resolve())
    records = []
    for pid in probe.process_tree(root_pid):
        try:
            raw = Path(f"/proc/{pid}/cmdline").read_bytes()
        except OSError:
            continue
        argv = [
            part.decode("utf-8", "surrogateescape")
            for part in raw.split(b"\0")
            if part
        ]
        index = 1
        entry = None
        preload = None
        low_memory = False
        while index < len(argv):
            arg = argv[index]
            if arg == "--require":
                if index + 1 >= len(argv):
                    break
                preload = argv[index + 1]
                index += 2
                continue
            if arg == "--optimize-for-size":
                low_memory = True
                index += 1
                continue
            entry = arg
            break
        records.append(
            {
                "pid": pid,
                "entry": entry,
                "preload": preload,
                "low_memory_flag": low_memory,
            }
        )
    entries = [record["entry"] for record in records]
    preloads = [record["preload"] for record in records]
    return {
        "process_count": len(records),
        "entries": entries,
        "preloads": preloads,
        "all_entries_match_expected": bool(records)
        and all(entry == expected for entry in entries),
        "all_low_memory_flags_match": all(
            record["low_memory_flag"] for record in records
        ),
        "any_low_memory_flag": any(
            record["low_memory_flag"] for record in records
        ),
    }


def run_session(
    command: list[str],
    extra_env: dict[str, str],
    host_path: Path,
    entry_path: Path,
) -> dict[str, Any]:
    package_dir = entry_path.parent
    package_before = probe.tree_digest(package_dir)
    root_ref: Path | None = None
    result: dict[str, Any] = {}
    with probe.disposable() as (root, home, work):
        root_ref = root
        _chmod_private(home)
        _chmod_private(work)
        release = threading.Event()
        request_seen = threading.Event()
        with strict_model_server(
            reply=REPLY,
            release_event=release,
            on_request=lambda _record: request_seen.set(),
        ) as server:
            provider = {
                "COPILOT_PROVIDER_BASE_URL": f"http://127.0.0.1:{server.server_port}",
                "COPILOT_PROVIDER_TYPE": "anthropic",
                "COPILOT_MODEL": MODEL,
            }
            env = probe.child_env(root, home, provider)
            for key in OZMA_ENV_KEYS:
                env.pop(key, None)
            env.update(extra_env)
            credential_env = sorted(key for key in CREDENTIAL_ENV_KEYS if key in env)
            proc = subprocess.Popen(
                command,
                cwd=str(work),
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                start_new_session=True,
            )
            try:
                if not request_seen.wait(timeout=45):
                    release.set()
                    out, err = proc.communicate(timeout=15)
                    raise DemoError(
                        "synthetic provider did not receive a request "
                        f"(exit={proc.returncode}, stderr={err[-500:]!r})"
                    )
                proof = probe.capture_proc_proof(proc.pid, host_path)
                entry_proof = capture_entry_argument_proof(proc.pid, entry_path)
                release.set()
                out, err = proc.communicate(timeout=90)
            except subprocess.TimeoutExpired as exc:
                _kill_process_group(proc)
                raise DemoError(f"application timed out: {exc}") from exc
            finally:
                release.set()
                if proc.poll() is None:
                    _kill_process_group(proc)
            requests = [dict(record) for record in server.requests]
            all_headers = sorted(server.all_header_names)
            sensitive_headers = sorted(server.sensitive_headers)
        log_text = ""
        for log_path in sorted(home.rglob("*.log")):
            log_text += log_path.read_text(encoding="utf-8", errors="replace")
        state = probe.home_state(home, work)
        result = {
            "returncode": proc.returncode,
            "stdout": out,
            "stderr": err,
            "requests": requests,
            "all_header_names": all_headers,
            "sensitive_headers": sensitive_headers,
            "credential_env": credential_env,
            "log_text": log_text,
            "home_state": state,
            "proc_proof": proof,
            "entry_argument_proof": entry_proof,
        }
    result["disposable_cleaned"] = bool(root_ref is not None and not root_ref.exists())
    result["package_tree_before"] = package_before
    result["package_tree_after"] = probe.tree_digest(package_dir)
    return result


def _prefixed_json_lines(lines: list[str], prefix: str) -> tuple[list[str], list[dict]]:
    raw: list[str] = []
    parsed: list[dict] = []
    for line in lines:
        if line.startswith(prefix):
            raw.append(line)
            try:
                value = json.loads(line[len(prefix) :])
            except ValueError as exc:
                raise DemoError(f"invalid {prefix.strip()} line: {line!r}") from exc
            if not isinstance(value, dict):
                raise DemoError(f"{prefix.strip()} line is not a JSON object")
            parsed.append(value)
    return raw, parsed


def run_and_validate(
    mode: str,
    paths: dict[str, str],
    direct_entry: bool,
    disable: bool,
    low_memory: bool,
    network_policy: dict,
    package_info: dict[str, Any],
) -> tuple[dict[str, Any], bytes, bytes]:
    if mode == "selector":
        command = build_selector_argv(paths, disable, low_memory)
        extra_env: dict[str, str] = {}
        host_path = Path(paths["host"])
    elif mode == "host-only":
        command, extra_env = build_host_only_command(paths, disable, low_memory)
        host_path = Path(paths["host"])
    else:
        raise DemoError(f"unsupported run mode: {mode}")
    entry_path = Path(paths["entry"])
    if not entry_path.is_file():
        raise DemoError(f"missing pinned entry: {entry_path}")
    session = run_session(command, extra_env, host_path, entry_path)

    errors: list[str] = []

    def check(condition: bool, message: str) -> None:
        if not condition:
            errors.append(message)

    check(network_policy.get("interfaces") == ["lo"], "network interfaces are not loopback-only")
    check(network_policy.get("default_route_present") is False, "default route present")
    check(network_policy.get("loopback_connect") == "allowed", "loopback connect unavailable")
    check(network_policy.get("external_connect") == "denied", "external connect not denied")
    check(
        network_policy.get("credentials_in_child_env") is False,
        "credentials in child environment",
    )

    stdout = session["stdout"]
    stderr = session["stderr"]
    stdout_text = stdout.decode("utf-8", "replace")
    stderr_text = stderr.decode("utf-8", "replace")
    log_text = session["log_text"]
    check(session["returncode"] == 0, f"exit status was {session['returncode']}")
    check(stdout == EXPECTED_STDOUT, f"stdout was not exact visible reply: {stdout!r}")
    check(stdout_text.strip() == REPLY, "visible reply text is not exactly OK")

    requests = session["requests"]
    check(len(requests) == 1, f"expected exactly 1 provider request, got {len(requests)}")
    for record in requests:
        check(record.get("method") == "POST", f"unexpected provider method: {record.get('method')!r}")
        check(record.get("path") == "/v1/messages", f"unexpected provider path: {record.get('path')!r}")
        check(record.get("model") == MODEL, f"unexpected provider model: {record.get('model')!r}")
        check(record.get("stream") is True, "provider request was not streaming")
        check(
            isinstance(record.get("messages"), int) and record["messages"] >= 1,
            "provider request had no messages",
        )
        check(
            record.get("auth_headers") == [],
            f"provider auth headers present: {record.get('auth_headers')!r}",
        )
    check(
        session["sensitive_headers"] == [],
        f"sensitive provider request headers present: {session['sensitive_headers']!r}",
    )
    check(
        session["credential_env"] == [],
        f"credential environment present: {session['credential_env']!r}",
    )
    all_request_auth = sorted(
        {
            header
            for record in requests
            for header in record.get("auth_headers", [])
        }
    )
    check(all_request_auth == [], f"request auth header set: {all_request_auth!r}")

    login_prompt_seen = (
        "/login" in stdout_text
        or "/login" in stderr_text
        or "/login" in log_text
        or "copilot login" in log_text.lower()
    )
    check(not login_prompt_seen, "login prompt was observed")
    markers = {
        "offline_mode_logged": "Running in offline mode" in log_text,
        "custom_provider_anthropic_logged": (
            "Using custom provider: type=anthropic" in log_text
        ),
        "provider_auth_warning_logged": (
            "typically requires authentication" in log_text
        ),
        "github_login_logged": login_prompt_seen,
    }
    check(markers["offline_mode_logged"], "offline mode log marker missing")
    check(
        markers["custom_provider_anthropic_logged"],
        "custom anthropic provider log marker missing",
    )

    expected_entry = entry_label(direct_entry)
    proof = session["proc_proof"]
    check(proof.get("sample_while_model_waiting") is True, "proc proof not sampled while waiting")
    check(
        proof.get("all_executables_same_as_ozma_js") is True,
        "process tree executable differs from host",
    )
    check(
        proof.get("all_exe_hashes_match_ozma_js") is True,
        "process tree executable hash differs from host",
    )
    check(proof.get("libnode_mapped") is True, "embedded libnode was not mapped")
    check(
        proof.get("libnode_basenames") == [ENGINE24_LIBNODE_BASENAME],
        f"unexpected libnode mappings: {proof.get('libnode_basenames')!r}",
    )
    check(
        proof.get("external_copilot_binary_seen") is False,
        "external Copilot binary observed",
    )
    check(
        proof.get("native_copilot_mappings") == 0,
        "native Copilot mappings observed",
    )
    allowed_probe_entries = {expected_entry}
    if not disable:
        allowed_probe_entries.add("preload.cjs")
    probe_entry_basenames = set(proof.get("entry_script_basenames", []))
    check(
        probe_entry_basenames <= allowed_probe_entries
        and bool(probe_entry_basenames),
        f"unexpected probe entry script basenames: {proof.get('entry_script_basenames')!r}",
    )
    check(proof.get("process_count") == 1, f"unexpected process count: {proof.get('process_count')}")

    entry_proof = session["entry_argument_proof"]
    check(
        entry_proof.get("all_entries_match_expected") is True,
        f"host entry argument mismatch: {entry_proof.get('entries')!r}",
    )
    check(
        entry_proof.get("process_count") == 1,
        f"entry argument proof process count: {entry_proof.get('process_count')}",
    )
    if low_memory:
        check(
            entry_proof.get("all_low_memory_flags_match") is True,
            "--optimize-for-size was not present in the host process arguments",
        )
    else:
        check(
            entry_proof.get("any_low_memory_flag") is False,
            "unexpected --optimize-for-size in host process arguments",
        )
    if disable:
        check(
            entry_proof.get("preloads") == [None],
            f"preload unexpectedly passed in disabled mode: {entry_proof.get('preloads')!r}",
        )
    else:
        check(
            entry_proof.get("preloads") == [paths["preload"]],
            f"unexpected preload argument: {entry_proof.get('preloads')!r}",
        )

    home_state = session["home_state"]
    check(
        home_state.get("trusted_folder_persisted") is False,
        "trusted folder was persisted",
    )
    check(home_state.get("workdir_unchanged") is True, "work directory changed")
    check(session["disposable_cleaned"] is True, "disposable root was not cleaned")

    before = session["package_tree_before"]
    after = session["package_tree_after"]
    check(
        before == (COPILOT_TREE_SHA256, COPILOT_TREE_FILES),
        "package tree changed before run",
    )
    check(before == after, "package tree changed during run")

    stderr_lines = stderr_text.splitlines()
    selection_raw, selection_parsed = _prefixed_json_lines(
        stderr_lines, "OZMA_JS_SELECTION "
    )
    stats_raw, stats_parsed = _prefixed_json_lines(stderr_lines, "OZMA_JS_STATS ")
    selection_obj = selection_parsed[0] if len(selection_parsed) == 1 else None
    stats_obj = stats_parsed[0] if len(stats_parsed) == 1 else None

    if mode == "selector":
        check(
            len(selection_parsed) == 1,
            f"expected exactly one selection stats line, got {selection_raw!r}",
        )
        if disable:
            check(
                selection_obj == {"selected": False, "reason": "disabled"},
                f"unexpected disabled selection outcome: {selection_obj!r}",
            )
        else:
            check(
                selection_obj == {"selected": True, "reason": "selected"},
                f"selector did not select pinned profile: {selection_obj!r}",
            )
    else:
        check(not selection_raw, "unexpected selector line in host-only mode")

    if disable:
        check(not stats_raw, "unexpected dispatch stats line when disabled")
        stats_obj = None
    else:
        check(
            len(stats_raw) == 1,
            f"expected exactly one dispatch stats line, got {stats_raw!r}",
        )
        if stats_obj is not None:
            for key in ("native_calls", "fallback_calls", "peak_scratch_bytes"):
                value = stats_obj.get(key)
                check(
                    isinstance(value, int) and value >= 0,
                    f"stats field {key} invalid: {value!r}",
                )
            check(
                isinstance(stats_obj.get("native_calls"), int)
                and stats_obj.get("native_calls", 0) > 0,
                f"dispatch recorded no native calls: {stats_obj!r}",
            )
            check(
                isinstance(stats_obj.get("peak_scratch_bytes"), int)
                and stats_obj.get("peak_scratch_bytes", 0) > 0,
                f"dispatch scratch bytes invalid: {stats_obj!r}",
            )
            check(
                "direct_entry_calls" not in stats_obj,
                "diagnostic attribution fields were unexpectedly present",
            )

    if low_memory:
        if mode == "selector":
            check(
                "--low-memory" in command
                and command.index("--low-memory") < command.index(paths["entry"]),
                "selector --low-memory flag missing or misplaced",
            )
            check(
                "--optimize-for-size" not in command,
                "raw V8 flag should be passed by the selector, not the demo",
            )
        else:
            check(
                "--optimize-for-size" in command,
                "low-memory host flag missing",
            )
            check(
                command.index("--optimize-for-size")
                < (
                    command.index("--require")
                    if "--require" in command
                    else command.index(paths["entry"])
                ),
                "low-memory flag was not before preload/entry",
            )
    else:
        if mode == "selector":
            check("--low-memory" not in command, "unexpected selector low-memory flag")
        check("--optimize-for-size" not in command, "unexpected low-memory flag")

    if errors:
        detail = "\n".join(f"- {item}" for item in errors)
        raise DemoError(
            "demo validation failed:\n"
            f"{detail}\n"
            f"stdout={stdout!r}\nstderr_tail={stderr[-1200:]!r}"
        )

    report = {
        "ok": True,
        "mode": mode,
        "entry": {
            "kind": "direct" if direct_entry else "loader",
            "basename": entry_path.name,
            "path": str(entry_path),
            "bytes": entry_path.stat().st_size,
            "sha256": sha256_file(entry_path),
        },
        "flags": {
            "disable": disable,
            "low_memory": low_memory,
            "stats": True,
        },
        "network": network_policy,
        "package": {
            "name": "@github/copilot",
            "version": COPILOT_VERSION,
            "commit": COPILOT_COMMIT,
            "files": package_info["files"],
            "tree_sha256_before": before[0],
            "tree_sha256_after": after[0],
            "file_count": before[1],
            "unchanged": before == after,
        },
        "runtime": {
            "embedded_node": ENGINE24_NODE_VERSION,
            "libnode_basename": ENGINE24_LIBNODE_BASENAME,
        },
        "credentials": {
            "github_login_or_token_used": False,
            "provider_credentials_used": False,
            "credential_env": session["credential_env"],
            "request_auth_headers": all_request_auth,
            "sensitive_request_headers": session["sensitive_headers"],
            "all_request_header_names": session["all_header_names"],
        },
        "provider": {
            "type": "anthropic",
            "base_url_scope": "loopback-only private namespace",
            "model": MODEL,
            "prompt": PROMPT,
            "reply": REPLY,
            "requests": [
                {
                    "method": record.get("method"),
                    "path": record.get("path"),
                    "bytes": record.get("bytes"),
                    "model": record.get("model"),
                    "stream": record.get("stream"),
                    "messages": record.get("messages"),
                    "auth_headers": record.get("auth_headers"),
                }
                for record in requests
            ],
        },
        "cli": {
            "exit_status": session["returncode"],
            "stdout_bytes": len(stdout),
            "stdout_sha256": sha256_bytes(stdout),
            "stdout_exact_reply": stdout == EXPECTED_STDOUT,
            "stderr_bytes": len(stderr),
            "stderr_sha256": sha256_bytes(stderr),
            "login_prompt_seen": login_prompt_seen,
            "stats_lines": stats_raw,
            "selection_lines": selection_raw,
        },
        "selection": selection_obj if mode == "selector" else None,
        "stats": stats_obj,
        "log_markers": markers,
        "proc_proof": proof,
        "entry_argument_proof": entry_proof,
        "home_state": home_state,
        "disposable_cleaned": session["disposable_cleaned"],
        "invocation": {
            "argv": command,
            "host_path": str(host_path),
            "host_sha256": sha256_file(host_path),
        },
    }
    return report, stdout, stderr


def ensure_netns() -> None:
    if "--in-netns" in sys.argv:
        return
    unshare = shutil.which("unshare")
    if not unshare:
        raise DemoError("unshare is required for private network namespace")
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


def cmd_build(args: argparse.Namespace) -> int:
    if args.out is None:
        out = Path(
            tempfile.mkdtemp(prefix="ozma-chat-demo-build-", dir=_temp_base())
        )
    else:
        out = Path(args.out)
    layout = build_layout(out, host_only=args.host_only, online=args.online)
    print(
        f"ozma chat demo build ready in {layout['paths']['out']} "
        f"(host-only={args.host_only})",
        file=sys.stderr,
    )
    if args.out is None:
        print(layout["paths"]["out"])
    return 0


def cmd_run(args: argparse.Namespace) -> int:
    ensure_netns()
    policy = probe.enforce_network_policy()
    explicit_values = (args.host, args.preload, args.addon, args.entry)
    has_explicit = any(value is not None for value in explicit_values)
    if args.out is not None and has_explicit:
        raise DemoError("choose either --out or explicit --host/--preload/--addon/--entry")
    if args.out is None and not has_explicit:
        raise DemoError(
            "run requires --out DIR or --host-only with explicit "
            "--host/--preload/--addon/--entry paths"
        )
    if has_explicit and not args.host_only:
        raise DemoError("explicit paths require --host-only")
    if args.out is not None:
        layout = verify_layout(Path(args.out), require_runner=not args.host_only)
        paths = dict(layout["paths"])
        paths["entry"] = (
            paths["entry_direct"] if args.direct_entry else paths["entry_loader"]
        )
        mode = "host-only" if args.host_only else "selector"
    else:
        paths = resolve_explicit_paths(args)
        mode = "host-only"
    package_info = verify_pinned_package_dir(Path(paths["entry"]).parent)
    report, stdout, stderr = run_and_validate(
        mode=mode,
        paths=paths,
        direct_entry=args.direct_entry,
        disable=args.disable,
        low_memory=args.low_memory,
        network_policy=policy,
        package_info=package_info,
    )
    if args.report is not None:
        report_path = Path(args.report)
        report_path.parent.mkdir(parents=True, exist_ok=True)
        report_path.write_text(
            json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
    sys.stdout.buffer.write(stdout)
    sys.stdout.buffer.flush()
    if stderr:
        sys.stderr.buffer.write(stderr)
        if not stderr.endswith(b"\n"):
            sys.stderr.buffer.write(b"\n")
        sys.stderr.buffer.flush()
    stats_brief = report["stats"].get("native_calls") if report.get("stats") else None
    print(
        "\nOzma JS · Copilot 1.0.63 · embedded Node 24\n"
        f"  Entry: {report['entry']['kind']} | V8 size policy: "
        f"{'on' if report['flags']['low_memory'] else 'off'}\n"
        f"  Rust path calls: {stats_brief if stats_brief is not None else 'dispatch disabled'}\n"
        f"  Verified: one local synthetic response ({REPLY!r}), no credentials, unchanged package.",
        file=sys.stderr,
    )
    return 0


def cmd_net_check_only(_args: argparse.Namespace) -> int:
    ensure_netns()
    policy = probe.enforce_network_policy()
    print(json.dumps(policy, indent=2, sort_keys=True))
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="subcommand", required=True)

    build = sub.add_parser("build")
    build.add_argument("--out", type=Path)
    build.add_argument("--host-only", action="store_true")
    build.add_argument("--online", action="store_true")
    build.set_defaults(func=cmd_build)

    run = sub.add_parser("run")
    run.add_argument("--out", type=Path)
    run.add_argument("--host-only", action="store_true")
    run.add_argument("--host")
    run.add_argument("--preload")
    run.add_argument("--addon")
    run.add_argument("--entry")
    run.add_argument("--direct-entry", action="store_true")
    run.add_argument("--disable", action="store_true")
    run.add_argument("--low-memory", action="store_true")
    run.add_argument("--report", type=Path)
    run.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    run.set_defaults(func=cmd_run)

    net = sub.add_parser("net-check-only")
    net.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    net.set_defaults(func=cmd_net_check_only)
    return parser


def main(argv: list[str] | None = None) -> int:
    os.umask(0o077)
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except (DemoError, OSError, subprocess.SubprocessError) as exc:
        print(f"ozma chat demo: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
