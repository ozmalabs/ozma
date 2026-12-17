#!/usr/bin/env python3
"""Start the production controller over recovered media in a container."""

from __future__ import annotations

from datetime import datetime, timezone
import hashlib
import os
from pathlib import Path
import signal
import stat
import subprocess
import sys
import time

sys.path.insert(0, "/workspace")
sys.path.insert(0, "/workspace/controller")

import httpx
from controller.delivery_offers import DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness
from controller.media_index import MediaIndex
from controller.users import UserManager


def main() -> int:
    recovery = Path("/recovery")
    media_root = recovery / "media"
    artwork_root = recovery / "restored-artwork"
    os.environ["OZMA_MEDIA_SOURCE_ROOTS"] = '["/recovery/media"]'
    os.environ["OZMA_MEDIA_ARTWORK_ROOT"] = str(artwork_root)

    index = MediaIndex(recovery / "restored-index.sqlite")
    scope = "container-recovery:viewer"
    item = index.get_catalog_item(scope, "jellyfin", "arrival-fixture")
    if item is None or item.get("media_identity") is None:
        raise RuntimeError("Recovered viewer catalog item or media identity is missing.")
    media_path = index.resolve_migration_adoption_path(
        scope, "jellyfin", "arrival-fixture", allowed_roots=[media_root],
    )
    if media_path is None:
        raise RuntimeError("Recovered catalog item does not resolve through its adopted root.")
    media_bytes_hash = hashlib.sha256(media_path.read_bytes()).hexdigest()
    observed = datetime.now(timezone.utc)
    identity = item["media_identity"]
    offer = DeliveryOffer(
        offer_id="offer:container-recovery", work_id=identity["work_id"],
        edition_id=identity["edition_id"], rendition_id="h264-360p",
        provider="jellyfin", provider_item_id="arrival-fixture", principal_scope=scope,
        source_revision="recovery-r1", readiness=OfferReadiness.ready, observed_at=observed,
        width=640, height=360, video_codec="h264",
        verified_readiness_evidence=OfferEvidence(
            kind=OfferEvidenceKind.destination_readback, source_revision="recovery-r1",
            observed_at=observed, reference="container:recovered-adoption",
            provider_item_id="arrival-fixture", content_sha256=media_bytes_hash,
            destination_path_sha256=hashlib.sha256(str(media_path.resolve()).encode()).hexdigest(),
            video_codec="h264", width=640, height=360,
        ),
    )
    index.put_delivery_offer(offer)
    index.put_offer_grant(OfferGrant(
        grant_id="grant:container-recovery", offer_id=offer.offer_id,
        principal_scope=scope, permissions=frozenset({"playback.read"}),
    ))

    users = UserManager(Path("/workspace/controller/users.json"))
    viewer = users.create_user("recovery-viewer", "Recovery Viewer", "recovery-password")
    users.create_user("other-viewer", "Other Viewer", "other-password")
    port = 18798
    environment = os.environ.copy()
    environment.update({
        "OZMA_API_HOST": "127.0.0.1",
        "OZMA_API_PORT": str(port),
        "OZMA_AUTH": "1",
        "OZMA_JWT_KEY_FILE": str(recovery / "controller-jwt.key"),
        "OZMA_MEDIA_INDEX_PATH": str(recovery / "restored-index.sqlite"),
        "OZMA_MEDIA_PRINCIPAL_SCOPE": scope,
        "OZMA_MEDIA_PRINCIPAL_USER_ID": viewer.id,
        "OZMA_MEDIA_SOURCE_ROOTS": '["/recovery/media"]',
        "OZMA_MEDIA_ARTWORK_ROOT": str(artwork_root),
    })
    log_path = recovery / "controller-startup.log"
    log_file = log_path.open("w", encoding="utf-8")
    controller = subprocess.Popen(
        [sys.executable, "/workspace/controller/main.py", "--virtual-only", "--host",
         "127.0.0.1", "--port", str(port)],
        cwd="/workspace/controller", env=environment,
        stdout=log_file, stderr=subprocess.STDOUT, text=True,
    )

    try:
        origin = f"http://127.0.0.1:{port}"
        with httpx.Client(timeout=10) as client:
            deadline = time.monotonic() + 40
            while time.monotonic() < deadline:
                if controller.poll() is not None:
                    raise RuntimeError(
                        "Production controller exited during startup; see "
                        "/recovery/controller-startup.log."
                    )
                try:
                    health = client.get(origin + "/health")
                    if health.status_code == 200:
                        break
                except httpx.HTTPError:
                    pass
                time.sleep(0.1)
            else:
                raise RuntimeError(
                    "Production controller did not become healthy within 40 seconds."
                )
            if client.get(origin + "/health").json() != {"status": "ok"}:
                raise RuntimeError("Recovered controller health endpoint failed.")
            login = client.post(origin + "/api/v1/auth/token", json={
                "username": "recovery-viewer", "password": "recovery-password",
            })
            if login.status_code != 200:
                raise RuntimeError(f"Named viewer login failed: HTTP {login.status_code} {login.text}")
            token = login.json().get("token")
            if not isinstance(token, str) or not token:
                raise RuntimeError("Named viewer login did not return a token.")
            headers = {"Authorization": f"Bearer {token}"}
            other_login = client.post(origin + "/api/v1/auth/token", json={
                "username": "other-viewer", "password": "other-password",
            })
            if other_login.status_code != 200:
                raise RuntimeError(f"Second viewer login failed: HTTP {other_login.status_code}")
            other_token = other_login.json().get("token")
            if not isinstance(other_token, str) or not other_token:
                raise RuntimeError("Second viewer login did not return a token.")
            other_headers = {"Authorization": f"Bearer {other_token}"}
            selection_response = client.get(
                origin + "/api/v1/media/offers/select",
                params={"work_id": identity["work_id"], "edition_id": identity["edition_id"]},
                headers=headers,
            )
            if selection_response.status_code != 200:
                raise RuntimeError(
                    f"Recovered offer selection failed: HTTP {selection_response.status_code} "
                    f"{selection_response.text}"
                )
            selected = selection_response.json()
            other_selection = client.get(
                origin + "/api/v1/media/offers/select",
                params={"work_id": identity["work_id"], "edition_id": identity["edition_id"]},
                headers=other_headers,
            )
            if other_selection.status_code != 403:
                raise RuntimeError(
                    f"Recovered offer leaked across viewers: HTTP {other_selection.status_code}"
                )
            content_response = client.get(
                origin + selected["content_url"], headers={**headers, "Range": "bytes=0-1023"},
            )
            if (
                content_response.status_code != 206 or len(content_response.content) != 1024
                or content_response.headers.get("content-range", "").split("/")[0] != "bytes 0-1023"
            ):
                raise RuntimeError(
                    f"Recovered adopted playback range failed: HTTP {content_response.status_code}"
                )
            other_content = client.get(
                origin + selected["content_url"],
                headers={**other_headers, "Range": "bytes=0-1023"},
            )
            if other_content.status_code != 403:
                raise RuntimeError(
                    f"Recovered adopted media leaked across viewers: HTTP {other_content.status_code}"
                )
            artwork = index.list_migration_artwork()
            if len(artwork) != 1:
                raise RuntimeError("Recovered artwork reference is missing.")
            art_response = client.get(
                origin + "/api/v1/media/catalog/artwork/item/arrival-fixture/Primary/0",
                headers=headers,
            )
            if (
                art_response.status_code != 200
                or hashlib.sha256(art_response.content).hexdigest() != artwork[0]["sha256"]
                or stat.S_IMODE((artwork_root / artwork[0]["relative_path"]).stat().st_mode) != 0o600
            ):
                raise RuntimeError(f"Recovered authenticated artwork read failed: HTTP {art_response.status_code}")
            other_artwork = client.get(
                origin + "/api/v1/media/catalog/artwork/item/arrival-fixture/Primary/0",
                headers=other_headers,
            )
            if other_artwork.status_code != 403:
                raise RuntimeError(
                    f"Recovered artwork leaked across viewers: HTTP {other_artwork.status_code}"
                )
    finally:
        if controller.poll() is None:
            controller.send_signal(signal.SIGTERM)
            try:
                controller.wait(timeout=30)
            except subprocess.TimeoutExpired:
                controller.kill()
                controller.wait(timeout=5)
                raise RuntimeError("Production controller did not shut down cleanly.")
        log_file.close()
        if controller.returncode != 0:
            excerpt = log_path.read_text(encoding="utf-8", errors="replace")[-8_000:]
            raise RuntimeError(
                f"Production controller exited with {controller.returncode}:\n{excerpt}"
            )

    print("Production controller started over recovered media in the network-isolated container.")
    print("Named-viewer login, offer selection, HTTP 206 adopted-media range, and artwork read passed.")
    print("Second-viewer offer, media-range, and artwork requests were denied with HTTP 403.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
