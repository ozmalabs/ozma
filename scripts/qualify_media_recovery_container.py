#!/usr/bin/env python3
"""Restore an indexed media and artwork fixture inside a network-isolated container."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from controller.media_index import MediaIndex, ProviderMediaItem


def _run(command: list[str]) -> str:
    result = subprocess.run(command, capture_output=True, text=True)
    if result.returncode:
        raise RuntimeError(
            f"Command failed ({result.returncode}): {command!r}\n{result.stderr.strip()}"
        )
    return result.stdout.strip()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runtime", default="podman", choices=("podman", "docker"))
    parser.add_argument("--image", default="docker.io/library/python:3.12-slim-bookworm")
    parser.add_argument("--api-image", help="use a prebuilt recovery API image instead of building one")
    args = parser.parse_args()
    runtime = shutil.which(args.runtime)
    if runtime is None:
        raise SystemExit(f"Container runtime is unavailable: {args.runtime}")
    container_user_args = ["--user", f"{os.getuid()}:{os.getgid()}"]
    if args.runtime == "podman":
        # Rootless Podman otherwise maps this numeric UID through the
        # subordinate range, which cannot read the host's mode-0700 workspace.
        container_user_args.insert(0, "--userns=keep-id")

    with tempfile.TemporaryDirectory(prefix="ozma-media-container-recovery-") as temporary:
        work = Path(temporary)
        original_media = work / "original-media"
        original_artwork = work / "original-artwork"
        original_media.mkdir(mode=0o700)
        original_artwork.mkdir(mode=0o700)
        media_bytes = b"isolated-container-recovery-media-fixture\0" * 1024
        media_file = original_media / "Arrival.mkv"
        media_file.write_bytes(media_bytes)
        media_file.chmod(0o600)
        media_hash = hashlib.sha256(media_bytes).hexdigest()
        artwork_bytes = b"container-recovery-artwork-fixture\0"
        artwork_hash = hashlib.sha256(artwork_bytes).hexdigest()
        artwork_relative = f"{artwork_hash[:2]}/{artwork_hash}.png"
        artwork_file = original_artwork / artwork_relative
        artwork_file.parent.mkdir(mode=0o700)
        artwork_file.write_bytes(artwork_bytes)
        artwork_file.chmod(0o600)

        index_path = work / "source-index.sqlite"
        index = MediaIndex(index_path)
        scope = "container-recovery:viewer"
        provider_item = ProviderMediaItem(
            provider="jellyfin", provider_item_id="arrival-fixture", principal_scope=scope,
            title="Arrival", media_type="movie", source_revision="recovery-r1",
            provider_ids={"tmdb": "329865"}, raw_reference={"Id": "arrival-fixture"},
            observed_at=datetime.now(timezone.utc).isoformat(),
        )
        index.sync("jellyfin", scope, [provider_item], cursor="fixture-1", completed=True)
        index.record_migration_import(
            "77777777-7777-4777-8777-777777777777", "a" * 64,
            [{
                "provider_user_id": "11111111-1111-4111-8111-111111111111",
                "ozma_user_id": "22222222-2222-4222-8222-222222222222",
                "principal_scope": scope,
            }],
            [{
                "principal_scope": scope, "provider_item_id": "arrival-fixture",
                "root_id": "movies", "relative_path": "Arrival.mkv",
                "size_bytes": len(media_bytes), "source_revision": "recovery-r1",
                "content_sha256": media_hash,
            }],
            [{
                "principal_scope": scope, "provider_item_id": "arrival-fixture",
                "title": "Arrival", "media_type": "movie", "release_year": 2016,
                "provider_ids": {"tmdb": "329865"},
                "raw_reference": {"Id": "arrival-fixture"},
                "source_revision": "recovery-r1",
                "observed_at": datetime.now(timezone.utc).isoformat(),
            }],
            [{"principal_scope": scope, "root_id": "movies", "local_root": str(original_media)}],
            [],
            [{
                "principal_scope": scope, "entity_type": "item", "entity_id": "arrival-fixture",
                "image_type": "Primary", "image_index": 0, "relative_path": artwork_relative,
                "content_type": "image/png", "size_bytes": len(artwork_bytes),
                "sha256": artwork_hash,
            }],
        )

        index_backup = work / "media-index.sqlite"
        index.backup(index_backup)
        artwork_backup = work / "artwork-backup"
        artwork_tool = ROOT / "scripts" / "media_migration_artwork_store.py"
        _run([
            sys.executable, str(artwork_tool), "backup", str(index_path),
            str(original_artwork), str(artwork_backup),
        ])

        media_root = work / "media"
        media_root.mkdir(mode=0o700)
        recovered_media = media_root / "Arrival.mkv"
        shutil.copyfile(media_file, recovered_media)
        recovered_media.chmod(0o600)
        shutil.rmtree(original_media)
        shutil.rmtree(original_artwork)
        restored_index = work / "restored-index.sqlite"
        restored_artwork = work / "restored-artwork"
        repository_mount = f"{ROOT}:/workspace:ro"
        recovery_mount = f"{work}:/recovery:rw"
        base = [
            runtime, "run", "--rm", "--network=none", "--security-opt=no-new-privileges",
            *container_user_args,
            "-v", repository_mount, "-v", recovery_mount,
            "-w", "/workspace", "-e", "PYTHONPATH=/workspace", args.image,
        ]
        _run([
            *base, "python", "scripts/media_migration_restore.py",
            "/recovery/media-index.sqlite", "/recovery/restored-index.sqlite",
            "--root-map", scope, "movies", "/recovery/media",
        ])
        _run([
            *base, "python", "scripts/media_migration_artwork_store.py", "restore",
            "/recovery/restored-index.sqlite", "/recovery/artwork-backup",
            "/recovery/restored-artwork",
        ])
        api_image = args.api_image
        if api_image is None:
            requirements = (ROOT / "controller" / "requirements.txt").read_bytes()
            build_file = ROOT / "scripts" / "media-recovery" / "Containerfile"
            image_revision = hashlib.sha256(
                requirements + build_file.read_bytes(),
            ).hexdigest()[:12]
            api_image = f"localhost/ozma-media-recovery-api:{image_revision}"
            inspect = [runtime, "image", "exists", api_image]
            if args.runtime == "docker":
                inspect = [runtime, "image", "inspect", api_image]
            if subprocess.run(inspect, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode != 0:
                build_context = work / "api-build-context"
                build_context.mkdir(mode=0o700)
                shutil.copyfile(ROOT / "controller" / "requirements.txt", build_context / "requirements.txt")
                _run([
                    runtime, "build", "-t", api_image, "-f", str(build_file), str(build_context),
                ])
        api_base = [
            runtime, "run", "--rm", "--network=none", "--security-opt=no-new-privileges",
            *container_user_args,
            "-v", recovery_mount,
            "-w", "/workspace", "-e", 'OZMA_MEDIA_SOURCE_ROOTS=["/recovery/media"]',
            "-e", "OZMA_MEDIA_ARTWORK_ROOT=/recovery/restored-artwork", api_image,
        ]
        runtime_workspace = work / "controller-workspace"
        runtime_workspace.mkdir(mode=0o700)
        state_dirs = {
            "audit_logs", "auto_configure_data", "camera_connect_data", "cloud_backup",
            "compliance_data", "dlp_data", "grid_data", "itsm_data", "job_data",
            "key_data", "license_data", "mdm_data", "messaging_channels", "mobile_state",
            "moonlight_data", "msp_data", "parental_data", "recording_data", "saas_data",
            "scan_data", "sunshine_data", "threat_data", "widget_packs",
        }

        def ignore_runtime_state(_directory: str, names: list[str]) -> set[str]:
            excluded = {
                "__pycache__", ".pytest_cache", "tests", "node_modules", "ui", "users.json",
                "users.json.lock",
                "scenarios.json", "cameras.json", "connect_cache.json", "camera_access.log",
            } | state_dirs
            return {
                name for name in names
                if name in excluded or name.endswith((".pyc", ".pem", ".key", ".sqlite", ".db", ".log"))
                or name.endswith(".json") or name.startswith(".env")
            }

        shutil.copytree(
            ROOT / "controller", runtime_workspace / "controller",
            ignore=ignore_runtime_state,
        )
        (runtime_workspace / "controller" / "scenarios.json").write_text(
            '{"scenarios": [], "default": null}\n', encoding="utf-8",
        )
        runtime_script = runtime_workspace / "scripts" / "media-recovery"
        runtime_script.mkdir(mode=0o700, parents=True)
        shutil.copyfile(
            ROOT / "scripts" / "media-recovery" / "serve_restored_media_api.py",
            runtime_script / "serve_restored_media_api.py",
        )
        image_position = api_base.index(api_image)
        api_base[image_position:image_position] = ["-v", f"{runtime_workspace}:/workspace:rw"]
        api_report = _run([*api_base, "python", "scripts/media-recovery/serve_restored_media_api.py"])

        verification_code = "\n".join((
            "from pathlib import Path",
            "import hashlib, os, stat, sys",
            "sys.path.insert(0, '/workspace')",
            "from controller.media_delivery import open_verified_media_file",
            "from controller.media_index import MediaIndex",
            "index = MediaIndex('/recovery/restored-index.sqlite')",
            f"scope = {scope!r}",
            "path = index.resolve_migration_adoption_path(scope, 'jellyfin', 'arrival-fixture', "
            "allowed_roots=[Path('/recovery/media')])",
            "assert path == Path('/recovery/media/Arrival.mkv')",
            f"expected = {media_hash!r}",
            "fd, size, digest, _identity = open_verified_media_file(path, expected_sha256=expected, "
            "expected_path_sha256=hashlib.sha256(str(path.resolve()).encode()).hexdigest())",
            "try:",
            f"    assert size == {len(media_bytes)} and digest == expected",
            f"    assert os.pread(fd, {min(32, len(media_bytes))}, 0) == {media_bytes[:32]!r}",
            "finally:",
            "    os.close(fd)",
            "artwork = index.list_migration_artwork()",
            "assert len(artwork) == 1",
            "art_path = Path('/recovery/restored-artwork') / artwork[0]['relative_path']",
            f"assert art_path.read_bytes() == {artwork_bytes!r}",
            f"assert hashlib.sha256(art_path.read_bytes()).hexdigest() == {artwork_hash!r}",
            "assert stat.S_IMODE(art_path.stat().st_mode) == 0o600",
            "print('Container verified relocated media, artwork references, bytes, hashes, and permissions.')",
        ))
        _run([*base, "python", "-c", verification_code])
        restored = MediaIndex(restored_index)
        artwork = restored.list_migration_artwork()
        if len(artwork) != 1:
            raise RuntimeError("The container-restored index lost its artwork reference.")
        if recovered_media.read_bytes() != media_bytes:
            raise RuntimeError("The container-restored media failed host-side byte verification.")
        restored_artwork_path = restored_artwork / artwork[0]["relative_path"]
        if (
            restored_artwork_path.read_bytes() != artwork_bytes
            or hashlib.sha256(restored_artwork_path.read_bytes()).hexdigest() != artwork_hash
            or stat.S_IMODE(restored_artwork_path.stat().st_mode) != 0o600
        ):
            raise RuntimeError("The container-restored artwork failed host-side verification.")
        print(f"Container runtime: {args.runtime}; image: {args.image}")
        print("Network-isolated container restored the index, rebound media, and restored artwork.")
        print(api_report)
        print("Host-side verification confirmed relocated media and artwork bytes and private file modes.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
