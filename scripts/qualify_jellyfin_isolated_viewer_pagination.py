from __future__ import annotations

import asyncio
import json
import os
import re
import secrets
import shutil
import subprocess
import tempfile
import time
import xml.etree.ElementTree as ET
from datetime import UTC, datetime, timedelta
from pathlib import Path
from urllib.parse import parse_qs

import httpx
import requests
from qualify_jellyfin_delta_selectivity import AUTH_SCHEME, LIBRARY_ROOT, auth_viewer

from controller.jellyfin_catalog import JellyfinCatalogAdapter
from controller.media_index import MediaIndex, ProviderMediaItem

PAGE_SIZE = 200
ITEM_COUNT = PAGE_SIZE + 1
STAMP = datetime.now(UTC).strftime("%Y%m%d")
PREFIX = f"Ozma Isolated Pagination {STAMP}"
LIBRARY_NAME = f"Ozma Page Qualification {STAMP}"
HOST_ROOT = Path("/bulk/media/ozma-viewer-pagination")
SERVER_ROOT = "/media/ozma-viewer-pagination"
SCOPE = f"qualification:viewer-pagination:{STAMP}"


class CountingTransport(httpx.AsyncBaseTransport):
    def __init__(self, user_id: str):
        self.delegate = httpx.AsyncHTTPTransport(retries=0)
        self.user_id = user_id
        self.offsets: list[int] = []

    async def handle_async_request(self, request: httpx.Request) -> httpx.Response:
        if request.url.path == "/Items":
            query = parse_qs(request.url.query.decode("ascii", errors="ignore"))
            if (
                query.get("UserId") == [self.user_id]
                and "StartIndex" in query
                and "Limit" in query
            ):
                self.offsets.append(int(query["StartIndex"][0]))
        return await self.delegate.handle_async_request(request)

    async def aclose(self) -> None:
        return None

    async def close_delegate(self) -> None:
        await self.delegate.aclose()


def save(path: Path, report: dict[str, object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    path.chmod(0o600)


def get_json(session: requests.Session, url: str, **kwargs):
    response = session.get(url, timeout=30, **kwargs)
    response.raise_for_status()
    return response.json()


def main() -> None:
    required = (
        "OZMA_JELLYFIN_URL",
        "OZMA_JELLYFIN_ADMIN_API_KEY",
        "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD",
    )
    if any(not os.environ.get(k) for k in required):
        raise RuntimeError("qualification credentials are not loaded")
    origin = os.environ["OZMA_JELLYFIN_URL"].rstrip("/")
    admin_token = os.environ["OZMA_JELLYFIN_ADMIN_API_KEY"]
    configured_viewer_id = os.environ["OZMA_JELLYFIN_USER_ID"]
    admin_header = AUTH_SCHEME + f', Token="{admin_token}"'
    admin_headers = {"Authorization": admin_header}
    admin = requests.Session()
    admin.trust_env = False
    configured_token = auth_viewer(
        origin,
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME"],
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD"],
    )
    configured_headers = {
        "Authorization": AUTH_SCHEME + f', Token="{configured_token}"'
    }

    if HOST_ROOT.exists():
        raise RuntimeError("isolated pagination library root already exists")
    if not LIBRARY_ROOT.is_dir() or any(LIBRARY_ROOT.iterdir()):
        raise RuntimeError("deployed qualification library must be empty")
    HOST_ROOT.mkdir(mode=0o700)

    username = "ozma-page-" + STAMP + "-" + secrets.token_hex(3)
    password = secrets.token_urlsafe(32)
    user_id: str | None = None
    folder_id: str | None = None
    library_created = False
    transport: CountingTransport | None = None
    seed_temp: tempfile.TemporaryDirectory[str] | None = None
    expected_names = {f"{PREFIX} {i:03d}" for i in range(ITEM_COUNT)}
    dirs: list[Path] = []
    found_ids: dict[str, str] = {}
    report: dict[str, object] = {
        "captured_at": datetime.now(UTC).isoformat(),
        "scope": "temporary Jellyfin viewer restricted to one temporary virtual folder",
        "adapter": "production JellyfinCatalogAdapter",
        "page_size": PAGE_SIZE,
        "expected_items": ITEM_COUNT,
        "provider_item_records_saved": False,
        "credentials_saved": False,
        "passed": False,
        "cleanup": {},
    }
    phase = "create_library"
    try:
        vf = admin.post(
            origin + "/Library/VirtualFolders",
            params={
                "name": LIBRARY_NAME,
                "collectionType": "movies",
                "paths": SERVER_ROOT,
                "refreshLibrary": "false",
            },
            json={},
            headers=admin_headers,
            timeout=30,
        )
        if vf.status_code not in {200, 201, 204}:
            raise RuntimeError(f"virtual folder create returned HTTP {vf.status_code}")
        library_created = True
        folders = get_json(
            admin, origin + "/Library/VirtualFolders", headers=admin_headers
        )
        matches = [
            f
            for f in folders
            if f.get("Name") == LIBRARY_NAME
            and SERVER_ROOT in (f.get("Locations") or [])
        ]
        if len(matches) != 1 or not isinstance(matches[0].get("ItemId"), str):
            raise RuntimeError("temporary library identity was not unique")
        folder_id = matches[0]["ItemId"]

        phase = "create_restricted_viewer"
        created = admin.post(
            origin + "/Users/New",
            json={"Name": username, "Password": password},
            headers={**admin_headers, "Content-Type": "application/json"},
            timeout=30,
        )
        if created.status_code not in {200, 201}:
            raise RuntimeError(
                f"temporary viewer create returned HTTP {created.status_code}"
            )
        created.raise_for_status()
        user = created.json()
        user_id = user.get("Id")
        if not isinstance(user_id, str) or not user_id:
            raise RuntimeError("temporary viewer has no user ID")
        user_doc = get_json(admin, origin + f"/Users/{user_id}", headers=admin_headers)
        policy = user_doc.get("Policy")
        if not isinstance(policy, dict):
            raise TypeError("temporary viewer policy is missing")
        policy["IsAdministrator"] = False
        policy["EnableAllFolders"] = False
        policy["EnabledFolders"] = [folder_id]
        policy["EnableContentDeletion"] = False
        policy["EnableRemoteControlOfOtherUsers"] = False
        policy["EnableSharedDeviceControl"] = False
        update = admin.post(
            origin + f"/Users/{user_id}/Policy",
            json=policy,
            headers={**admin_headers, "Content-Type": "application/json"},
            timeout=30,
        )
        if update.status_code not in {200, 204}:
            raise RuntimeError(
                f"temporary viewer policy update returned HTTP {update.status_code}"
            )
        verify_user = get_json(
            admin, origin + f"/Users/{user_id}", headers=admin_headers
        )
        verify_policy = verify_user["Policy"]
        if (
            verify_policy.get("IsAdministrator") is not False
            or verify_policy.get("EnableAllFolders") is not False
            or verify_policy.get("EnabledFolders") != [folder_id]
        ):
            raise RuntimeError(
                "temporary viewer policy is not restricted to the test library"
            )
        if folder_id in (
            get_json(
                admin, origin + f"/Users/{configured_viewer_id}", headers=admin_headers
            ).get("Policy")
            or {}
        ).get("EnabledFolders", []):
            raise RuntimeError(
                "temporary library unexpectedly belongs to deployed viewer policy"
            )
        token = auth_viewer(origin, username, password)
        viewer_headers = {"Authorization": AUTH_SCHEME + f', Token="{token}"'}
        own = get_json(admin, origin + "/Users/Me", headers=viewer_headers)
        if own.get("Id") != user_id:
            raise RuntimeError(
                "temporary credentials authenticated as the wrong viewer"
            )
        report["temporary_viewer_restricted_to_test_library"] = True
        report["deployed_viewer_excludes_test_library"] = True

        phase = "stage_media"
        seed_temp = tempfile.TemporaryDirectory(
            prefix="ozma-isolated-page-seed-", dir="/bulk/media"
        )
        seed = Path(seed_temp.name) / "seed.mp4"
        subprocess.run(
            [
                "ffmpeg",
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=navy:s=160x90:r=10:d=2",
                "-an",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                str(seed),
            ],
            check=True,
            timeout=60,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        seed.chmod(0o600)
        for title in sorted(expected_names):
            d = HOST_ROOT / title
            d.mkdir(mode=0o700)
            dirs.append(d)
            video = d / f"{title}.mp4"
            os.link(seed, video)
            nfo = ET.Element("movie")
            ET.SubElement(nfo, "title").text = title
            ET.SubElement(nfo, "year").text = "2026"
            ET.SubElement(nfo, "plot").text = "Sanitized catalog pagination fixture."
            nfo_path = d / f"{title}.nfo"
            ET.ElementTree(nfo).write(nfo_path, encoding="utf-8", xml_declaration=True)
            nfo_path.chmod(0o600)
        refresh = admin.post(
            origin + "/Library/Refresh", headers=admin_headers, timeout=30
        )
        if refresh.status_code not in {200, 202, 204}:
            raise RuntimeError(f"library refresh returned HTTP {refresh.status_code}")
        report["staged_items"] = len(dirs)
        report["library_refresh_status"] = refresh.status_code
        phase = "wait_viewer_index"
        deadline = time.monotonic() + 300
        matching = []
        while time.monotonic() < deadline:
            doc = get_json(
                admin,
                origin + f"/Users/{user_id}/Items",
                headers=viewer_headers,
                params={
                    "Recursive": "true",
                    "SearchTerm": PREFIX,
                    "IncludeItemTypes": "Movie",
                    "Limit": ITEM_COUNT + 10,
                },
            )
            matching = [
                x for x in doc.get("Items", []) if x.get("Name") in expected_names
            ]
            for item in matching:
                if isinstance(item.get("Id"), str):
                    found_ids[item["Name"]] = item["Id"]
            if len(matching) == ITEM_COUNT and set(found_ids) == expected_names:
                break
            time.sleep(2)
        else:
            raise RuntimeError("restricted viewer did not receive all staged media")
        if len({x.get("Id") for x in matching}) != ITEM_COUNT:
            raise RuntimeError("provider returned duplicate IDs for staged titles")
        deployed_query = get_json(
            admin,
            origin + f"/Users/{configured_viewer_id}/Items",
            headers=configured_headers,
            params={
                "Recursive": "true",
                "SearchTerm": PREFIX,
                "IncludeItemTypes": "Movie",
                "Limit": ITEM_COUNT + 10,
            },
        )
        deployed_matches = [
            x
            for x in deployed_query.get("Items", [])
            if x.get("Name") in expected_names
        ]
        if deployed_matches:
            raise RuntimeError("deployed viewer can see isolated test media")
        report["test_viewer_items_visible"] = len(matching)
        report["deployed_viewer_test_item_matches"] = 0

        phase = "production_adapter_full_scan"
        with tempfile.TemporaryDirectory(prefix="ozma-jf-isolated-pages-") as td:
            index = MediaIndex(Path(td) / "catalog.sqlite")
            watermark = datetime.now(UTC) - timedelta(days=1, seconds=5)
            index.sync(
                "jellyfin",
                SCOPE,
                [
                    ProviderMediaItem(
                        provider="jellyfin",
                        provider_item_id="ozma-absent-pagination-sentinel",
                        principal_scope=SCOPE,
                        title="Absent pagination sentinel",
                        media_type="movie",
                        source_revision="expired-watermark",
                        raw_reference={
                            "Id": "ozma-absent-pagination-sentinel",
                            "Type": "Movie",
                        },
                        observed_at=watermark.isoformat(),
                    )
                ],
                cursor=watermark.isoformat(),
                completed=True,
                full_scan=True,
                checked_at=watermark,
            )
            transport = CountingTransport(user_id)
            adapter = JellyfinCatalogAdapter(
                origin,
                token,
                user_id,
                page_size=PAGE_SIZE,
                max_items=1000,
                transport=transport,
            )

            async def run_scan():
                start = time.perf_counter()
                try:
                    result = await adapter.sync_incremental(index, SCOPE)
                    return result, time.perf_counter() - start
                finally:
                    await transport.close_delegate()
                    report["transport_closed"] = True

            result, elapsed = asyncio.run(run_scan())
            page_offsets = transport.offsets.copy()
            transport = None
            sentinel = index.get_catalog_item(
                SCOPE, "jellyfin", "ozma-absent-pagination-sentinel", include_stale=True
            )
            fresh = index.count_catalog_items(SCOPE, provider="jellyfin")
            expected_offsets = [0, PAGE_SIZE]
            if (
                not result.completed
                or not result.full_scan
                or result.received != ITEM_COUNT
                or fresh != ITEM_COUNT
                or result.stale_marked != 1
                or sentinel is None
                or sentinel["freshness"] != "stale"
                or page_offsets != expected_offsets
            ):
                raise RuntimeError(
                    "production adapter failed multi-page full-scan assertions"
                )
            report.update(
                {
                    "full_scan_completed": True,
                    "adapter_items_received": result.received,
                    "fresh_items_published": fresh,
                    "page_request_offsets": page_offsets,
                    "absent_sentinel_marked_stale": True,
                    "stale_items_marked": result.stale_marked,
                    "elapsed_seconds": round(elapsed, 3),
                    "passed": True,
                }
            )
        phase = "cleanup"
    except Exception as exc:  # noqa: BLE001 - cleanup/qualification boundary
        report["failure_type"] = type(exc).__name__
        report["failure_phase"] = phase
    finally:
        cleanup: dict[str, object] = {}
        item_pattern = re.compile(re.escape(PREFIX) + r" (\d{3})$")
        # Remove exact test provider records, retrying asynchronous Jellyfin deletes.
        for attempt in range(1, 5):
            try:
                doc = get_json(
                    admin,
                    origin + "/Items",
                    headers=admin_headers,
                    params={
                        "Recursive": "true",
                        "SearchTerm": PREFIX,
                        "IncludeItemTypes": "Movie",
                        "Limit": 1000,
                    },
                )
                items = [
                    x
                    for x in doc.get("Items", [])
                    if isinstance(x.get("Name"), str)
                    and item_pattern.fullmatch(x["Name"])
                    and int(x["Name"][-3:]) < ITEM_COUNT
                ]
                for item in items:
                    if isinstance(item.get("Id"), str):
                        found_ids[item.get("Name", "")] = item["Id"]
                codes = []
                for iid in set(found_ids.values()):
                    response = admin.delete(
                        origin + f"/Items/{iid}",
                        headers=admin_headers,
                        params={"DeleteFileLocation": "false"},
                        timeout=30,
                    )
                    codes.append(response.status_code)
                cleanup["provider_delete_attempt_" + str(attempt)] = {
                    "found": len(items),
                    "accepted": sum(code in {200, 202, 204} for code in codes),
                }
                for d in dirs:
                    shutil.rmtree(d, ignore_errors=True)
                refresh = admin.post(
                    origin + "/Library/Refresh", headers=admin_headers, timeout=30
                )
                if refresh.status_code not in {200, 202, 204}:
                    raise RuntimeError("cleanup library refresh failed")
                time.sleep(3)
                remaining_doc = get_json(
                    admin,
                    origin + "/Items",
                    headers=admin_headers,
                    params={
                        "Recursive": "true",
                        "SearchTerm": PREFIX,
                        "IncludeItemTypes": "Movie",
                        "Limit": 1000,
                    },
                )
                remaining = [
                    x
                    for x in remaining_doc.get("Items", [])
                    if isinstance(x.get("Name"), str)
                    and item_pattern.fullmatch(x["Name"])
                    and int(x["Name"][-3:]) < ITEM_COUNT
                ]
                if not remaining:
                    break
            except Exception as exc:  # noqa: BLE001 - cleanup/qualification boundary
                cleanup["provider_cleanup_error_type"] = type(exc).__name__
                for d in dirs:
                    shutil.rmtree(d, ignore_errors=True)
                break
        if seed_temp is not None:
            seed_temp.cleanup()
        cleanup["test_root_empty"] = not HOST_ROOT.exists() or not any(
            HOST_ROOT.iterdir()
        )
        if library_created:
            try:
                deleted = admin.delete(
                    origin + "/Library/VirtualFolders",
                    headers=admin_headers,
                    params={"name": LIBRARY_NAME, "refreshLibrary": "false"},
                    timeout=30,
                )
                cleanup["library_delete_status"] = deleted.status_code
                library_created = False
            except Exception as exc:  # noqa: BLE001 - cleanup/qualification boundary
                cleanup["library_delete_error_type"] = type(exc).__name__
        shutil.rmtree(HOST_ROOT, ignore_errors=True)
        cleanup["test_root_removed"] = not HOST_ROOT.exists()
        try:
            folders = get_json(
                admin, origin + "/Library/VirtualFolders", headers=admin_headers
            )
            cleanup["library_removed"] = not any(
                f.get("Name") == LIBRARY_NAME for f in folders
            )
        except Exception as exc:  # noqa: BLE001 - cleanup/qualification boundary
            cleanup["library_verify_error_type"] = type(exc).__name__
        if user_id:
            try:
                response = admin.delete(
                    origin + f"/Users/{user_id}", headers=admin_headers, timeout=30
                )
                cleanup["viewer_delete_status"] = response.status_code
                verify = admin.get(
                    origin + f"/Users/{user_id}", headers=admin_headers, timeout=30
                )
                cleanup["viewer_removed"] = verify.status_code == 404
            except Exception as exc:  # noqa: BLE001 - cleanup/qualification boundary
                cleanup["viewer_cleanup_error_type"] = type(exc).__name__
        if transport is not None:
            try:
                asyncio.run(transport.close_delegate())
            except Exception:  # noqa: BLE001 - cleanup must continue after transport failure
                cleanup["transport_closed"] = False
        cleanup["provider_items_remaining"] = (
            len(remaining) if "remaining" in locals() else None
        )
        cleanup["cleanup_verified"] = (
            cleanup.get("provider_items_remaining") == 0
            and cleanup.get("test_root_removed") is True
            and cleanup.get("library_removed") is True
            and cleanup.get("viewer_removed") is True
            and "provider_cleanup_error_type" not in cleanup
            and "library_delete_error_type" not in cleanup
            and "viewer_cleanup_error_type" not in cleanup
        )
        report["cleanup"] = cleanup
        report["cleanup_verified"] = cleanup["cleanup_verified"]
        report["passed"] = report.get("passed") is True and cleanup["cleanup_verified"]
        report["credentials_saved"] = False
        report["provider_item_records_saved"] = False
        save(
            Path(
                "/home/matt/.config/ozma/media-qualification/evidence/jellyfin-isolated-viewer-pagination-2026-12-16.json"
            ),
            report,
        )
    print(json.dumps(report, indent=2))
    if report.get("passed") is not True:
        raise SystemExit("isolated viewer pagination qualification failed")


if __name__ == "__main__":
    main()
