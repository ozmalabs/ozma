# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Optional, viewer-bound Jellyfin catalog synchronization runtime."""

from __future__ import annotations

import asyncio
from dataclasses import replace
from datetime import datetime, timedelta, timezone
import hashlib
import json
import logging
import os
from pathlib import Path
import re
import stat
from typing import Any

import httpx

if __package__:
    from .auth import AuthContext
    from .jellyfin_auth import jellyfin_authorization_header
    from .jellyfin_catalog import JellyfinCatalogAdapter, JellyfinCatalogError
    from .delivery_offers import (
        DeliveryOffer, OfferEvidenceKind, OfferGrant, OfferReadiness, OfferRequest,
    )
    from .media_index import (
        CatalogError, MediaIndex, OptimizationAuthorizationError, ProviderMediaItem,
    )
    from .media_optimization import (
        OptimizationJob, OptimizationJobState, OptimizationPolicy, new_optimization_job,
    )
    from .media_identity import project_media_identity
    from .media_placement import (
        PlacementJob, PlacementJobState, PlacementError, WorkingSetTarget,
        evict_verified_placement_copy, new_placement_job,
        read_indexed_catalog_snapshot, select_indexed_working_set_targets,
        select_working_set_catalog_items, select_working_set_targets,
    )
else:
    from auth import AuthContext
    from jellyfin_auth import jellyfin_authorization_header
    from jellyfin_catalog import JellyfinCatalogAdapter, JellyfinCatalogError
    from delivery_offers import (
        DeliveryOffer, OfferEvidenceKind, OfferGrant, OfferReadiness, OfferRequest,
    )
    from media_index import CatalogError, MediaIndex, OptimizationAuthorizationError, ProviderMediaItem
    from media_optimization import (
        OptimizationJob, OptimizationJobState, OptimizationPolicy, new_optimization_job,
    )
    from media_identity import project_media_identity
    from media_placement import (
        PlacementJob, PlacementJobState, PlacementError, WorkingSetTarget,
        evict_verified_placement_copy, new_placement_job,
        read_indexed_catalog_snapshot, select_indexed_working_set_targets,
        select_working_set_catalog_items, select_working_set_targets,
    )

log = logging.getLogger(__name__)


def configured_runtime(
    environ: dict[str, str] | None = None,
) -> tuple[MediaIndex, JellyfinCatalogAdapter | None, str, str] | None:
    """Build an explicitly scoped native catalog, optionally with Jellyfin."""
    env = os.environ if environ is None else environ
    base_names = ("OZMA_MEDIA_INDEX_PATH", "OZMA_MEDIA_PRINCIPAL_SCOPE", "OZMA_MEDIA_PRINCIPAL_USER_ID")
    provider_names = ("OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_API_KEY", "OZMA_JELLYFIN_USER_ID")
    values = {name: env.get(name, "").strip() for name in (*base_names, *provider_names)}
    if not any(values.values()) and not env.get("OZMA_MEDIA_SOURCE_ROOTS", "").strip():
        return None
    if not all(values[name] for name in base_names):
        raise ValueError("Media catalog runtime requires an index path, principal scope, and bound principal user.")
    scope = values["OZMA_MEDIA_PRINCIPAL_SCOPE"]
    if not re.fullmatch(r"[A-Za-z0-9._:@/-]{1,256}", scope):
        raise ValueError("OZMA_MEDIA_PRINCIPAL_SCOPE has an invalid format.")
    path = Path(values["OZMA_MEDIA_INDEX_PATH"]).expanduser()
    if not path.is_absolute():
        raise ValueError("OZMA_MEDIA_INDEX_PATH must be absolute.")
    index = MediaIndex(path)
    provider_configured = [bool(values[name]) for name in provider_names]
    if any(provider_configured) and not all(provider_configured):
        raise ValueError("Jellyfin catalog runtime requires URL, API key, and viewer ID together.")
    adapter = None
    if all(provider_configured):
        try:
            page_size = int(env.get("OZMA_JELLYFIN_PAGE_SIZE", "200").strip())
        except ValueError as exc:
            raise ValueError("OZMA_JELLYFIN_PAGE_SIZE must be an integer from 1 to 1000.") from exc
        if not 1 <= page_size <= 1000:
            raise ValueError("OZMA_JELLYFIN_PAGE_SIZE must be an integer from 1 to 1000.")
        mappings_raw = env.get("OZMA_JELLYFIN_PATH_MAPPINGS", "").strip()
        try:
            path_mappings = json.loads(mappings_raw) if mappings_raw else {}
        except json.JSONDecodeError as exc:
            raise ValueError("OZMA_JELLYFIN_PATH_MAPPINGS must be a JSON object.") from exc
        if (
            not isinstance(path_mappings, dict) or len(path_mappings) > 64
            or any(not isinstance(server, str) or not isinstance(local, str)
                   for server, local in path_mappings.items())
        ):
            raise ValueError("OZMA_JELLYFIN_PATH_MAPPINGS must map up to 64 server paths to local paths.")
        adapter = JellyfinCatalogAdapter(
            values["OZMA_JELLYFIN_URL"], values["OZMA_JELLYFIN_API_KEY"],
            values["OZMA_JELLYFIN_USER_ID"], page_size=page_size,
            path_mappings=path_mappings,
        )
    else:
        if __package__:
            from .media_delivery import configured_source_roots
        else:
            from media_delivery import configured_source_roots
        roots = configured_source_roots(env)
        if not roots:
            raise ValueError("A native-only catalog requires OZMA_MEDIA_SOURCE_ROOTS.")
    return index, adapter, scope, values["OZMA_MEDIA_PRINCIPAL_USER_ID"]


def configured_placement_storage(
    environ: dict[str, str] | None = None,
) -> tuple[Path, Path, tuple[Path, ...], int, int] | None:
    """Read explicit placement roots and budget without exposing them to clients."""
    env = os.environ if environ is None else environ
    destination = env.get("OZMA_MEDIA_PLACEMENT_DESTINATION_ROOT", "").strip()
    staging = env.get("OZMA_MEDIA_PLACEMENT_STAGING_ROOT", "").strip()
    source_roots = env.get("OZMA_MEDIA_PLACEMENT_SOURCE_ROOTS", "").strip()
    capacity_raw = env.get("OZMA_MEDIA_PLACEMENT_CAPACITY_BYTES", "").strip()
    if not any((destination, staging, source_roots, capacity_raw)):
        return None
    if not all((destination, staging, source_roots, capacity_raw)):
        raise ValueError("Placement storage requires destination, staging, source roots, and capacity settings.")
    try:
        capacity = int(capacity_raw)
        minimum_free = int(env.get("OZMA_MEDIA_PLACEMENT_MINIMUM_FREE_BYTES", "0").strip())
    except ValueError as exc:
        raise ValueError("Placement capacity settings must be integer byte counts.") from exc
    if capacity <= 0 or not 0 <= minimum_free < capacity:
        raise ValueError("Placement capacity or minimum free-space setting is invalid.")

    def directory(value: str) -> Path:
        path = Path(value).expanduser()
        if not path.is_absolute():
            raise ValueError("Placement storage roots must be absolute paths.")
        try:
            info = path.lstat()
            if not stat.S_ISDIR(info.st_mode):
                raise ValueError("Placement storage roots must be real directories.")
            return path.resolve(strict=True)
        except OSError as exc:
            raise ValueError("Placement storage root is unavailable.") from exc

    source_values = tuple(value.strip() for value in source_roots.split(os.pathsep) if value.strip())
    if not source_values:
        raise ValueError("At least one placement source root is required.")
    return (
        directory(destination), directory(staging),
        tuple(directory(value) for value in source_values), capacity, minimum_free,
    )


def catalog_user_is_bound(ctx: AuthContext, configured_user_id: str) -> bool:
    """Only a named JWT principal can use a configured viewer catalog."""
    return bool(
        ctx.authenticated and ctx.auth_method == "jwt" and ctx.user_id
        and ctx.user_id == configured_user_id
    )


async def _verify_viewer(adapter: JellyfinCatalogAdapter) -> None:
    """Fail closed unless the token resolves to the configured Jellyfin user."""
    async with httpx.AsyncClient(
        timeout=adapter.timeout_seconds, follow_redirects=False, trust_env=False,
        transport=adapter.transport,
    ) as client:
        response = await client.get(
            f"{adapter.origin}/Users/Me",
            headers={"Authorization": jellyfin_authorization_header(adapter.token)},
        )
    if response.status_code != 200:
        raise JellyfinCatalogError("Jellyfin viewer identity could not be verified.")
    try:
        identity = response.json()
    except ValueError as exc:
        raise JellyfinCatalogError("Jellyfin viewer identity response is invalid.") from exc
    if not isinstance(identity, dict) or identity.get("Id") != adapter.user_id:
        raise JellyfinCatalogError("Jellyfin token does not belong to the configured viewer.")


async def verify_and_publish_optimization_offer(
    index: MediaIndex,
    adapter: JellyfinCatalogAdapter,
    job_id: str,
    offer: DeliveryOffer,
    grant: OfferGrant,
    *,
    title: str,
    year: int | None,
    provider_ids: dict[str, str] | None = None,
    at: datetime | None = None,
) -> DeliveryOffer:
    """Read back a published optimization from Jellyfin, then expose its offer.

    The caller supplies an unpublished offer template with identity and track
    requirements. This operation never starts a library scan: Jellyfin must
    already expose the item before destination readback can succeed.
    """
    job = index.get_optimization_job(job_id)
    if job is None or job.state != OptimizationJobState.published or not job.candidate_sha256:
        raise CatalogError("Only a published optimization can be read back into an offer.")
    if (
        offer.readiness == OfferReadiness.ready
        or offer.verified_readiness_evidence is not None
        or offer.activation_time_ms is not None
        or offer.activation_estimate_evidence is not None
    ):
        raise ValueError("Optimization offer input must be an unpublished offer template.")
    checked_at = at or datetime.now(timezone.utc)
    if checked_at.tzinfo is None or checked_at.utcoffset() is None:
        raise ValueError("Optimization offer publication time must include a timezone.")
    if (
        offer.provider != "jellyfin"
        or offer.work_id != job.work_id
        or offer.source_revision != job.source_revision
        or offer.principal_scope != job.principal_scope
        or grant.offer_id != offer.offer_id
        or grant.principal_scope != offer.principal_scope
        or "playback.read" not in grant.permissions
        or not grant.allows_playback(offer, offer.principal_scope, checked_at)
    ):
        raise CatalogError("Optimization offer template and viewer grant do not match its job.")
    destination = job.destination_root.joinpath(*Path(job.relative_destination).parts)
    evidence = await adapter.verify_placed_item(
        item_id=offer.provider_item_id,
        source_revision=job.source_revision,
        destination_path=destination,
        expected_sha256=job.candidate_sha256,
        title=title,
        year=year,
        provider_ids=provider_ids,
        video_codec=offer.video_codec,
        width=offer.width,
        height=offer.height,
    )
    verified_offer = replace(
        offer, readiness=OfferReadiness.ready, observed_at=evidence.observed_at,
        verified_readiness_evidence=evidence,
    )
    index.publish_optimization_offer(job_id, evidence, verified_offer, grant, at=checked_at)
    return verified_offer


async def plan_placement_from_jellyfin_offer(
    index: MediaIndex,
    adapter: JellyfinCatalogAdapter,
    *,
    principal_scope: str,
    offer_id: str,
    source_grant_id: str,
    allowed_source_roots: tuple[str | Path, ...] | list[str | Path],
    staging_root: str | Path,
    destination_root: str | Path,
    relative_destination: str,
    max_bytes: int,
    minimum_free_bytes: int = 0,
    at: datetime | None = None,
) -> PlacementJob:
    """Resolve a fresh authorized Jellyfin offer into a reserved placement job.

    The configured source roots constrain provider paths. The durable index
    revalidates the source offer, readback fingerprint, grant lifetime, and
    destination capacity transactionally before returning the planned job.
    Copying remains a separate explicit worker operation.
    """
    now = at or datetime.now(timezone.utc)
    if now.tzinfo is None or now.utcoffset() is None:
        raise ValueError("Placement planning time must include a timezone.")
    offer = index.get_delivery_offer(principal_scope, offer_id)
    if offer is None:
        raise CatalogError("Placement source offer is unavailable in this viewer scope.")
    grant = index.get_offer_grant(principal_scope, source_grant_id, offer_id)
    if grant is None or not grant.allows_playback(offer, principal_scope, now):
        raise CatalogError("Placement source offer has no current viewer playback grant.")
    evidence = offer.verified_readiness_evidence
    freshness_cutoff = now.astimezone(timezone.utc) - timedelta(minutes=5)
    if (
        offer.readiness != OfferReadiness.ready
        or offer.provider != "jellyfin"
        or evidence is None
        or evidence.kind.value != "destination_readback"
        or offer.observed_at.astimezone(timezone.utc) < freshness_cutoff
        or evidence.observed_at.astimezone(timezone.utc) < freshness_cutoff
        or evidence.source_revision != offer.source_revision
        or evidence.provider_item_id != offer.provider_item_id
        or evidence.content_sha256 is None
    ):
        raise CatalogError("Placement source offer lacks verified Jellyfin readback evidence.")
    source_path = await adapter.resolve_local_item_path(
        item_id=offer.provider_item_id, allowed_roots=allowed_source_roots,
    )
    job = new_placement_job(
        principal_scope=principal_scope,
        work_id=offer.work_id,
        source_offer_id=offer.offer_id,
        source_grant_id=grant.grant_id,
        source_path=source_path,
        source_revision=offer.source_revision,
        expected_sha256=evidence.content_sha256,
        staging_root=staging_root,
        destination_root=destination_root,
        relative_destination=relative_destination,
        max_bytes=max_bytes,
        minimum_free_bytes=minimum_free_bytes,
        now=now,
    )
    return index.create_placement_job(job)


async def plan_optimization_from_jellyfin_offer(
    index: MediaIndex,
    adapter: JellyfinCatalogAdapter,
    *,
    principal_scope: str,
    offer_id: str,
    source_grant_id: str,
    allowed_source_roots: tuple[str | Path, ...] | list[str | Path],
    policy_id: str,
    policy_revision: str,
    staging_root: str | Path,
    destination_root: str | Path,
    relative_destination: str,
    minimum_savings_fraction: float = 0.25,
    minimum_mean_vmaf: float = 95.0,
    minimum_free_bytes: int = 64 * 1024 * 1024,
    at: datetime | None = None,
) -> OptimizationJob:
    """Plan an optimization against one fresh offer and its exact viewer grant.

    The job remains bound to this offer/grant after planning. The index checks
    the grant again when the worker claims, heartbeats, assesses, and publishes
    the result, so revocation prevents a derived rendition from becoming an
    active offer.
    """
    now = at or datetime.now(timezone.utc)
    if now.tzinfo is None or now.utcoffset() is None:
        raise ValueError("Optimization planning time must include a timezone.")
    offer = index.get_delivery_offer(principal_scope, offer_id)
    if offer is None:
        raise CatalogError("Optimization source offer is unavailable in this viewer scope.")
    grant = index.get_offer_grant(principal_scope, source_grant_id, offer_id)
    if grant is None or not grant.allows_playback(offer, principal_scope, now):
        raise CatalogError("Optimization source offer has no current viewer playback grant.")
    evidence = offer.verified_readiness_evidence
    freshness_cutoff = now.astimezone(timezone.utc) - timedelta(minutes=5)
    if (
        offer.readiness != OfferReadiness.ready
        or offer.provider != "jellyfin"
        or evidence is None
        or evidence.kind != OfferEvidenceKind.destination_readback
        or offer.observed_at.astimezone(timezone.utc) < freshness_cutoff
        or evidence.observed_at.astimezone(timezone.utc) < freshness_cutoff
        or evidence.source_revision != offer.source_revision
        or evidence.provider_item_id != offer.provider_item_id
        or evidence.content_sha256 is None
    ):
        raise CatalogError("Optimization source offer lacks fresh Jellyfin readback evidence.")
    source_path = await adapter.resolve_local_item_path(
        item_id=offer.provider_item_id, allowed_roots=allowed_source_roots,
    )
    job = new_optimization_job(
        principal_scope=principal_scope,
        work_id=offer.work_id,
        policy_id=policy_id,
        policy_revision=policy_revision,
        source_revision=offer.source_revision,
        source_path=source_path,
        source_sha256=evidence.content_sha256,
        source_offer_id=offer.offer_id,
        source_grant_id=grant.grant_id,
        staging_root=staging_root,
        destination_root=destination_root,
        relative_destination=relative_destination,
        minimum_savings_fraction=minimum_savings_fraction,
        minimum_mean_vmaf=minimum_mean_vmaf,
        minimum_free_bytes=minimum_free_bytes,
        now=now,
    )
    return index.create_optimization_job(job)


async def refresh_jellyfin_source_offer(
    index: MediaIndex,
    adapter: JellyfinCatalogAdapter,
    offer_template: DeliveryOffer,
    grant: OfferGrant,
    *,
    allowed_source_roots: tuple[str | Path, ...] | list[str | Path],
    title: str,
    year: int | None,
    provider_ids: dict[str, str] | None = None,
    at: datetime | None = None,
) -> DeliveryOffer:
    """Refresh one known Jellyfin rendition from viewer-authorized readback."""
    now = at or datetime.now(timezone.utc)
    if now.tzinfo is None or now.utcoffset() is None:
        raise ValueError("Source offer refresh time must include a timezone.")
    if (
        offer_template.provider != "jellyfin"
        or offer_template.readiness == OfferReadiness.ready
        or offer_template.verified_readiness_evidence is not None
        or offer_template.activation_time_ms is not None
        or offer_template.activation_estimate_evidence is not None
        or grant.offer_id != offer_template.offer_id
        or grant.principal_scope != offer_template.principal_scope
        or "playback.read" not in grant.permissions
        or not grant.allows_playback(offer_template, offer_template.principal_scope, now)
    ):
        raise CatalogError("Source offer template and viewer playback grant do not agree.")
    source_path = await adapter.resolve_local_item_path(
        item_id=offer_template.provider_item_id, allowed_roots=allowed_source_roots,
    )
    expected_sha256, _first_byte = adapter.hash_stable_local_file(source_path)
    evidence = await adapter.verify_placed_item(
        item_id=offer_template.provider_item_id,
        source_revision=offer_template.source_revision,
        destination_path=source_path,
        expected_sha256=expected_sha256,
        title=title,
        year=year,
        provider_ids=provider_ids,
        video_codec=offer_template.video_codec,
        width=offer_template.width,
        height=offer_template.height,
    )
    verified_offer = replace(
        offer_template, readiness=OfferReadiness.ready,
        observed_at=evidence.observed_at,
        verified_readiness_evidence=evidence,
    )
    index.publish_verified_offer(verified_offer, evidence, grant, at=now)
    return verified_offer


async def discover_jellyfin_source_offers(
    index: MediaIndex,
    adapter: JellyfinCatalogAdapter,
    *,
    principal_scope: str,
    allowed_source_roots: tuple[str | Path, ...] | list[str | Path],
    limit: int = 10,
    at: datetime | None = None,
) -> tuple[DeliveryOffer, ...]:
    """Discover a bounded page of viewer-playable local Jellyfin renditions.

    The scan cursor is durable and tied to the provider's complete catalog
    generation. Each offer is published only after exact item/path/rendition
    identity and a matching one-byte viewer-authorized range are read back.
    """
    now = at or datetime.now(timezone.utc)
    if now.tzinfo is None or now.utcoffset() is None:
        raise ValueError("Jellyfin offer discovery time must include a timezone.")
    if not 1 <= limit <= 20:
        raise ValueError("Jellyfin offer discovery batch must contain 1 to 20 items.")
    await _verify_viewer(adapter)
    sync_state = index.sync_state("jellyfin", principal_scope)
    if sync_state is None or sync_state.get("state") != "complete":
        return ()
    catalog_revision = int(sync_state.get("snapshot_revision") or 0)
    if catalog_revision < 1:
        return ()
    position = index.get_offer_discovery_position(principal_scope)
    after_item_id = (
        position[1] if position is not None and position[0] == catalog_revision else None
    )
    items, next_after, observed_revision = index.list_fresh_jellyfin_items_for_offer_discovery(
        principal_scope, after_provider_item_id=after_item_id,
        expected_catalog_revision=catalog_revision, limit=limit,
    )
    if observed_revision != catalog_revision:
        raise CatalogError("Jellyfin catalog changed during offer discovery.")
    published: list[DeliveryOffer] = []
    for item in items:
        item_id = str(item.get("provider_item_id", ""))
        # Discovery is a refresh of this catalog item's source set. Revoke
        # yesterday's grants before any validation so every skip/failure path
        # fails closed; newly verified sources receive fresh short-lived grants.
        index.revoke_delivery_offer_grants_for_item(
            principal_scope, item_id, at=now,
        )
        media_identity = item.get("media_identity") or project_media_identity(
            "jellyfin", str(item.get("provider_item_id", "")),
            str(item.get("media_type", "")),
            item.get("provider_ids") if isinstance(item.get("provider_ids"), dict) else None,
        )
        if not isinstance(media_identity, dict):
            continue
        item_type = str(item.get("media_type", ""))
        provider_ids_raw = item.get("provider_ids")
        if not isinstance(provider_ids_raw, dict):
            continue
        provider_ids = {
            str(key): str(value) for key, value in provider_ids_raw.items()
            if isinstance(key, str) and isinstance(value, (str, int))
        }
        if not provider_ids or not media_identity.get("work_id") or not media_identity.get("edition_id"):
            continue
        try:
            source_path = await adapter.resolve_local_item_path(
                item_id=item_id, allowed_roots=allowed_source_roots,
            )
            inspected = await adapter.inspect_viewer_playback_sources(item_id)
            provider_item = inspected["item"]
            if (
                adapter.resolve_local_path(
                    str(provider_item["Path"]), allowed_roots=allowed_source_roots,
                ) != source_path
                or provider_item.get("Type") != {"movie": "Movie", "episode": "Episode"}.get(item_type)
                or str(provider_item.get("Name", "")).strip().casefold()
                != str(item.get("title", "")).strip().casefold()
                or provider_item.get("ProductionYear") != item.get("release_year")
            ):
                continue
            sources = inspected["sources"]
            for source in sources:
                if not isinstance(source, dict) or not isinstance(source.get("id"), str):
                    continue
                try:
                    if adapter.resolve_local_path(
                        str(source.get("path")), allowed_roots=allowed_source_roots,
                    ) != source_path:
                        continue
                except (OSError, TypeError, ValueError):
                    continue
                video = source.get("video")
                if not isinstance(video, dict):
                    continue
                codec = video.get("Codec")
                width, height = video.get("Width"), video.get("Height")
                if (
                    not isinstance(codec, str)
                    or not isinstance(width, int) or isinstance(width, bool)
                    or not isinstance(height, int) or isinstance(height, bool)
                ):
                    continue
                digest = hashlib.sha256("\0".join((
                    principal_scope, item_id, source["id"],
                )).encode()).hexdigest()[:32]
                offer_id = f"jellyfin:{digest}"
                evidence = await adapter.verify_placed_item(
                    item_id=item_id, source_revision=str(item["source_revision"]),
                    destination_path=source_path,
                    expected_sha256=adapter.hash_stable_local_file(source_path)[0],
                    title=str(item["title"]),
                    year=item.get("release_year") if isinstance(item.get("release_year"), int) else None,
                    provider_ids=provider_ids, media_type=item_type,
                    media_source_id=source["id"], allowed_roots=allowed_source_roots,
                    video_codec=codec,
                    width=width, height=height,
                )
                audio_ids = tuple(sorted({
                    str(stream["Index"]) for stream in source["streams"]
                    if isinstance(stream, dict) and stream.get("Type") == "Audio"
                    and isinstance(stream.get("Index"), int) and not isinstance(stream.get("Index"), bool)
                }))
                subtitle_ids = tuple(sorted({
                    str(stream["Index"]) for stream in source["streams"]
                    if isinstance(stream, dict) and stream.get("Type") == "Subtitle"
                    and isinstance(stream.get("Index"), int) and not isinstance(stream.get("Index"), bool)
                }))
                offer = DeliveryOffer(
                    offer_id=offer_id, work_id=str(media_identity["work_id"]),
                    edition_id=str(media_identity["edition_id"]),
                    rendition_id=f"jellyfin-source:{source['id']}",
                    provider="jellyfin", provider_item_id=item_id,
                    principal_scope=principal_scope,
                    source_revision=str(item["source_revision"]),
                    readiness=OfferReadiness.ready, observed_at=evidence.observed_at,
                    width=width, height=height, video_codec=codec.casefold(),
                    audio_track_ids=audio_ids, subtitle_track_ids=subtitle_ids,
                    verified_readiness_evidence=evidence,
                )
                grant_digest = hashlib.sha256("\0".join((
                    principal_scope, offer_id, evidence.observed_at.isoformat(),
                )).encode()).hexdigest()[:32]
                grant = OfferGrant(
                    grant_id=f"jellyfin-viewer:{grant_digest}", offer_id=offer_id,
                    principal_scope=principal_scope,
                    permissions=frozenset({"playback.read"}),
                    valid_from=evidence.observed_at,
                    valid_until=evidence.observed_at + timedelta(minutes=5),
                )
                if index.publish_verified_offer(
                    offer, evidence, grant, at=evidence.observed_at,
                ):
                    published.append(offer)
        except (CatalogError, JellyfinCatalogError, OSError, ValueError) as exc:
            index.revoke_delivery_offer_grants_for_item(
                principal_scope, item_id, at=now,
            )
            log.debug("Skipping Jellyfin offer discovery for one catalog item: %s", exc)
            continue
    index.set_offer_discovery_position(
        principal_scope, catalog_revision=catalog_revision,
        after_provider_item_id=next_after, at=now,
    )
    return tuple(published)


async def plan_placement_for_request(
    index: MediaIndex,
    adapter: JellyfinCatalogAdapter,
    request: OfferRequest,
    *,
    allowed_source_roots: tuple[str | Path, ...] | list[str | Path],
    staging_root: str | Path,
    destination_root: str | Path,
    relative_destination: str,
    max_bytes: int,
    minimum_free_bytes: int = 0,
    at: datetime | None = None,
) -> PlacementJob:
    """Select an eligible ready source rendition and reserve its placement.

    This only plans a copy. The offer selector remains side-effect-free and
    never wakes an activatable source; a ready authorized source is required.
    """
    now = at or datetime.now(timezone.utc)
    if now.tzinfo is None or now.utcoffset() is None:
        raise ValueError("Placement planning time must include a timezone.")
    selection = index.select_delivery_offer(request, at=now)
    if selection is None or selection.readiness != OfferReadiness.ready:
        raise CatalogError("No currently ready source offer satisfies the placement request.")
    return await plan_placement_from_jellyfin_offer(
        index, adapter,
        principal_scope=request.principal_scope,
        offer_id=selection.offer.offer_id,
        source_grant_id=selection.grant_id,
        allowed_source_roots=allowed_source_roots,
        staging_root=staging_root,
        destination_root=destination_root,
        relative_destination=relative_destination,
        max_bytes=max_bytes,
        minimum_free_bytes=minimum_free_bytes,
        at=now,
    )


async def plan_working_set_placements(
    index: MediaIndex,
    adapter: JellyfinCatalogAdapter,
    targets: tuple[WorkingSetTarget, ...] | list[WorkingSetTarget],
    *,
    source_grant_ids: dict[str, str],
    allowed_source_roots: tuple[str | Path, ...] | list[str | Path],
    staging_root: str | Path,
    destination_root: str | Path,
    max_bytes: int,
    minimum_free_bytes: int = 0,
    required_policy_revision: tuple[str, str, int] | None = None,
    at: datetime | None = None,
) -> tuple[PlacementJob, ...]:
    """Turn selected working-set offers into an atomic, capacity-reserved batch.

    Provider path resolution is read-only. The media index then validates all
    grants and reserves the complete batch in one transaction; no copy starts
    here. Destination paths are stable per scope, edition and rendition and
    retain the source container extension for library scanning.
    """
    now = at or datetime.now(timezone.utc)
    if now.tzinfo is None or now.utcoffset() is None:
        raise ValueError("Working-set planning time must include a timezone.")
    if not targets:
        return ()
    if index.placement_capacity_usage(destination_root) is None:
        raise CatalogError("Working-set placement requires configured destination capacity.")
    index.reconcile_placement_capacity(destination_root)
    jobs: list[PlacementJob] = []
    for target in targets:
        offer = target.offer
        grant_id = source_grant_ids.get(offer.offer_id)
        if offer.provider != "jellyfin" or grant_id is None:
            raise CatalogError("Working-set target has no scoped Jellyfin source grant.")
        stored_offer = index.get_delivery_offer(offer.principal_scope, offer.offer_id)
        grant = index.get_offer_grant(offer.principal_scope, grant_id, offer.offer_id)
        if stored_offer != offer or grant is None or not grant.allows_playback(
            offer, offer.principal_scope, now,
        ):
            raise CatalogError("Working-set source offer or viewer grant changed before planning.")
        evidence = offer.verified_readiness_evidence
        freshness_cutoff = now.astimezone(timezone.utc) - timedelta(minutes=5)
        if (
            offer.readiness != OfferReadiness.ready or evidence is None
            or evidence.kind.value != "destination_readback"
            or offer.observed_at.astimezone(timezone.utc) < freshness_cutoff
            or evidence.observed_at.astimezone(timezone.utc) < freshness_cutoff
            or evidence.source_revision != offer.source_revision
            or evidence.provider_item_id != offer.provider_item_id
            or evidence.content_sha256 is None
        ):
            raise CatalogError("Working-set source offer lacks fresh verified readback evidence.")
        source_path = await adapter.resolve_local_item_path(
            item_id=offer.provider_item_id, allowed_roots=allowed_source_roots,
        )
        suffix = Path(source_path).suffix.lower()
        if not re.fullmatch(r"\.(?:mkv|mp4|m4v|mov|webm|avi|ts|m2ts|mpg|mpeg|wmv)", suffix):
            raise CatalogError("Working-set source has no supported library file extension.")
        placement_key = hashlib.sha256("\0".join((
            offer.principal_scope, offer.work_id, offer.edition_id, offer.rendition_id,
            offer.source_revision,
        )).encode()).hexdigest()[:32]
        jobs.append(new_placement_job(
            principal_scope=offer.principal_scope,
            work_id=offer.work_id,
            source_offer_id=offer.offer_id,
            source_grant_id=grant.grant_id,
            source_path=source_path,
            source_revision=offer.source_revision,
            expected_sha256=evidence.content_sha256,
            staging_root=staging_root,
            destination_root=destination_root,
            relative_destination=f"{placement_key}{suffix}",
            max_bytes=max_bytes,
            minimum_free_bytes=minimum_free_bytes,
            now=now,
        ))
    return index.create_placement_jobs(jobs, required_policy_revision=required_policy_revision)


async def plan_stored_working_set(
    index: MediaIndex,
    adapter: JellyfinCatalogAdapter,
    *,
    principal_scope: str,
    policy_id: str,
    offers: list[DeliveryOffer] | None = None,
    source_grant_ids: dict[str, str] | None = None,
    allowed_source_roots: tuple[str | Path, ...] | list[str | Path],
    at: datetime | None = None,
    page_size: int = 500,
) -> tuple[PlacementJob, ...]:
    """Select and reserve placements from a revision-checked durable policy."""
    stored = index.get_placement_policy(principal_scope, policy_id)
    if stored is None:
        raise CatalogError("Working-set policy is unavailable in this viewer scope.")
    policy, revision = stored
    if not policy.enabled:
        return ()
    checked_at = at or datetime.now(timezone.utc)
    if checked_at.tzinfo is None or checked_at.utcoffset() is None:
        raise ValueError("Working-set planning time must include a timezone.")
    if offers is None:
        offers = list(index.list_delivery_offers(principal_scope))
    if source_grant_ids is None:
        authorized_offers: list[DeliveryOffer] = []
        source_grant_ids = {}
        for offer in offers:
            authorized = index.authorize_delivery_offer(
                principal_scope, offer.offer_id, at=checked_at,
            )
            if authorized is None:
                continue
            current_offer, grant = authorized
            if current_offer != offer:
                continue
            authorized_offers.append(offer)
            source_grant_ids[offer.offer_id] = grant.grant_id
        offers = authorized_offers
    targets = select_indexed_working_set_targets(
        index, offers, principal_scope=principal_scope,
        pinned_movie_work_ids=set(policy.pinned_movie_work_ids),
        selected_series_provider_item_id=policy.selected_series_provider_item_id,
        max_height=policy.max_height,
        required_audio_track_ids=policy.required_audio_track_ids,
        required_subtitle_track_ids=policy.required_subtitle_track_ids,
        page_size=page_size,
    )
    if not targets:
        return ()
    return await plan_working_set_placements(
        index, adapter, targets, source_grant_ids=source_grant_ids,
        allowed_source_roots=allowed_source_roots,
        staging_root=policy.staging_root, destination_root=policy.destination_root,
        max_bytes=policy.max_bytes_per_item,
        minimum_free_bytes=policy.minimum_free_bytes,
        required_policy_revision=(principal_scope, policy.policy_id, revision), at=checked_at,
    )


async def verify_and_publish_placement_offer(
    index: MediaIndex,
    adapter: JellyfinCatalogAdapter,
    job_id: str,
    *,
    at: datetime | None = None,
) -> DeliveryOffer:
    """Publish a cache offer only after exact-path viewer readback succeeds."""
    now = at or datetime.now(timezone.utc)
    if now.tzinfo is None or now.utcoffset() is None:
        raise ValueError("Placement verification time must include a timezone.")
    job = index.get_placement_job(job_id)
    if job is None or job.copy_receipt is None or job.state not in {
        PlacementJobState.copied, PlacementJobState.verified,
    }:
        raise CatalogError("Placement copy is not ready for destination readback.")
    if job.state == PlacementJobState.verified:
        existing = index.get_delivery_offer(job.principal_scope, f"placement:{job.job_id}")
        if existing is None or existing.readiness != OfferReadiness.ready:
            raise CatalogError("Verified placement offer is unavailable.")
        return existing
    source_offer = index.get_delivery_offer(job.principal_scope, job.source_offer_id)
    source_grant = index.get_offer_grant(
        job.principal_scope, job.source_grant_id or "", job.source_offer_id,
    )
    if (
        source_offer is None or source_grant is None
        or not source_grant.allows_playback(source_offer, job.principal_scope, now)
        or source_offer.source_revision != job.source_revision
    ):
        raise CatalogError("Placement source grant or offer is no longer current.")
    source_item = index.get_catalog_item(
        job.principal_scope, source_offer.provider, source_offer.provider_item_id,
    )
    if (
        source_item is None or source_item.get("freshness") != "fresh"
        or source_item.get("source_revision") != job.source_revision
        or source_item.get("media_type") not in {"movie", "episode"}
    ):
        raise CatalogError("Placement source catalog identity is stale or unavailable.")
    provider_ids = source_item.get("provider_ids")
    if not isinstance(provider_ids, dict) or not provider_ids:
        raise CatalogError("Placement source lacks stable edition identifiers.")
    expected_ids = {str(key).casefold(): str(value) for key, value in provider_ids.items()}
    destination = job.copy_receipt.destination_path
    item = await adapter.find_viewer_item_at_path(destination)
    observed_ids = item.get("ProviderIds") or {}
    if not isinstance(observed_ids, dict):
        raise JellyfinCatalogError("Jellyfin destination provider identifiers are malformed.")
    normalized_observed_ids = {
        str(key).casefold(): str(value) for key, value in observed_ids.items()
    }
    if any(normalized_observed_ids.get(key) != value for key, value in expected_ids.items()):
        raise JellyfinCatalogError("Jellyfin destination edition identifiers do not match the source.")
    media_type = str(source_item["media_type"])
    title = str(source_item["title"])
    year = source_item.get("release_year")
    destination_title = item.get("Name")
    if (
        not isinstance(destination_title, str)
        or destination_title.strip().casefold() != title.strip().casefold()
        or item.get("ProductionYear") != year
    ):
        raise JellyfinCatalogError("Jellyfin destination title or release year does not match the source.")
    if media_type == "episode":
        source_raw = source_item.get("raw_reference")
        if not isinstance(source_raw, dict):
            raise CatalogError("Episode source coordinates are unavailable.")
        season = source_raw.get("ParentIndexNumber")
        episode = source_raw.get("IndexNumber")
        source_series_id = source_raw.get("SeriesId")
        if (
            not isinstance(season, int) or isinstance(season, bool)
            or not isinstance(episode, int) or isinstance(episode, bool)
            or not isinstance(source_series_id, str)
            or item.get("ParentIndexNumber") != season or item.get("IndexNumber") != episode
        ):
            raise JellyfinCatalogError("Jellyfin destination episode coordinates do not match the source.")
        source_series = index.get_catalog_item(job.principal_scope, "jellyfin", source_series_id)
        if source_series is None or source_series.get("media_type") != "series":
            raise CatalogError("Source episode series identity is unavailable.")
        expected_series_ids = source_series.get("provider_ids")
        destination_series_id = item.get("SeriesId")
        if not isinstance(expected_series_ids, dict) or not expected_series_ids or not isinstance(destination_series_id, str):
            raise CatalogError("Series provider identity is required for destination episode readback.")
        destination_series_ids = await adapter.get_viewer_series_provider_ids(destination_series_id)
        normalized_destination_series_ids = {
            str(key).casefold(): str(value) for key, value in destination_series_ids.items()
        }
        if any(
            normalized_destination_series_ids.get(str(key).casefold()) != str(value)
            for key, value in expected_series_ids.items()
        ):
            raise JellyfinCatalogError("Jellyfin destination episode belongs to a different series.")
    evidence = await adapter.verify_placed_item(
        item_id=str(item["Id"]), source_revision=job.source_revision,
        destination_path=destination, expected_sha256=job.copy_receipt.sha256,
        title=title, year=year if isinstance(year, int) else None,
        provider_ids={str(key): str(value) for key, value in provider_ids.items()},
        media_type=media_type, video_codec=source_offer.video_codec,
        width=source_offer.width, height=source_offer.height,
    )
    offer_id = f"placement:{job.job_id}"
    destination_offer = replace(
        source_offer, offer_id=offer_id, provider_item_id=str(item["Id"]),
        readiness=OfferReadiness.ready, observed_at=evidence.observed_at,
        verified_readiness_evidence=evidence,
    )
    placement_grant_id = (
        f"placement-grant:{job.job_id}"
        if job.attempts <= 1 else f"placement-grant:{job.job_id}:{job.attempts}"
    )
    destination_grant = OfferGrant(
        grant_id=placement_grant_id, offer_id=offer_id,
        principal_scope=job.principal_scope,
        permissions=frozenset({"playback.read"}),
        valid_from=source_grant.valid_from, valid_until=source_grant.valid_until,
        revoked_at=source_grant.revoked_at,
    )
    safe_raw_reference: dict[str, Any] = {
        "Id": str(item["Id"]), "Type": "Movie" if media_type == "movie" else "Episode",
        "Name": title, "ProviderIds": {str(key): str(value) for key, value in provider_ids.items()},
    }
    if isinstance(year, int) and not isinstance(year, bool):
        safe_raw_reference["ProductionYear"] = year
    if media_type == "episode":
        safe_raw_reference.update({
            "ParentIndexNumber": item["ParentIndexNumber"],
            "IndexNumber": item["IndexNumber"], "SeriesId": item["SeriesId"],
        })
    destination_catalog_item = ProviderMediaItem(
        provider="jellyfin", provider_item_id=str(item["Id"]),
        principal_scope=job.principal_scope, title=title, media_type=media_type,
        release_year=year if isinstance(year, int) and not isinstance(year, bool) else None,
        provider_ids={str(key): str(value) for key, value in provider_ids.items()},
        source_revision=job.source_revision, raw_reference=safe_raw_reference,
        observed_at=evidence.observed_at.isoformat(),
    )
    index.complete_placement_offer(
        job.job_id, evidence, destination_offer, destination_grant,
        destination_catalog_item, at=now,
    )
    return destination_offer


def evict_out_of_policy_placement_copies(
    index: MediaIndex,
    *,
    principal_scope: str,
    policies: tuple[tuple[Any, int], ...],
    destination_root: str | Path,
    at: datetime | None = None,
    page_size: int = 500,
) -> tuple[PlacementJob, ...]:
    """Evict verified cache jobs outside every complete enabled working set.

    All enabled policies must opt in. Pins in enabled or disabled policies are
    retained. Selected catalog items without an eligible replacement, and
    selected revisions whose replacement has not passed readback, retain the
    prior verified copy. An incomplete or changing snapshot produces no
    eviction candidates.
    """
    enabled = [policy for policy, _revision in policies if policy.enabled]
    if not enabled or not all(policy.evict_out_of_policy for policy in enabled):
        return ()
    now = at or datetime.now(timezone.utc)
    snapshot = read_indexed_catalog_snapshot(index, principal_scope, page_size=page_size)
    if snapshot is None:
        return ()
    stored_offers = list(index.list_delivery_offers(principal_scope))
    offers: list[DeliveryOffer] = []
    for offer in stored_offers:
        authorized = index.authorize_delivery_offer(principal_scope, offer.offer_id, at=now)
        if authorized is not None and authorized[0] == offer:
            offers.append(offer)

    selected_item_ids: set[str] = set()
    target_keys: set[tuple[str, str]] = set()
    target_items_by_key: dict[tuple[str, str], set[str]] = {}
    protected_work_ids = {
        work_id for policy, _revision in policies
        for work_id in policy.pinned_movie_work_ids
    }
    for policy in enabled:
        selected_items = select_working_set_catalog_items(
            list(snapshot), principal_scope=principal_scope,
            pinned_movie_work_ids=set(policy.pinned_movie_work_ids),
            selected_series_provider_item_id=policy.selected_series_provider_item_id,
            snapshot_complete=True,
        )
        if selected_items is None:
            return ()
        selected_item_ids.update(str(item.get("provider_item_id", "")) for _, item in selected_items)
        targets = select_working_set_targets(
            list(snapshot), offers, principal_scope=principal_scope,
            pinned_movie_work_ids=set(policy.pinned_movie_work_ids),
            selected_series_provider_item_id=policy.selected_series_provider_item_id,
            snapshot_complete=True, max_height=policy.max_height,
            required_audio_track_ids=policy.required_audio_track_ids,
            required_subtitle_track_ids=policy.required_subtitle_track_ids,
        )
        for target in targets:
            key = (target.offer.offer_id, target.offer.source_revision)
            represented_item_ids = {target.offer.provider_item_id}
            if target.offer.offer_id.startswith("placement:"):
                target_job = index.get_placement_job(target.offer.offer_id.removeprefix("placement:"))
                if (
                    target_job is not None
                    and target_job.state == PlacementJobState.verified
                    and target_job.source_revision == target.offer.source_revision
                ):
                    key = (target_job.source_offer_id, target_job.source_revision)
                    source_offer = index.get_delivery_offer(
                        principal_scope, target_job.source_offer_id,
                    )
                    if source_offer is not None:
                        represented_item_ids.add(source_offer.provider_item_id)
            target_keys.add(key)
            target_items_by_key.setdefault(key, set()).update(represented_item_ids)

    jobs: list[PlacementJob] = []
    offset = 0
    while True:
        page = index.list_placement_jobs(principal_scope, limit=100, offset=offset)
        jobs.extend(page)
        if len(page) < 100:
            break
        offset += len(page)
    verified = [
        job for job in jobs
        if job.state == PlacementJobState.verified
        and job.destination_root.resolve(strict=False) == Path(destination_root).resolve(strict=False)
    ]
    verified_keys = {
        (job.source_offer_id, job.source_revision) for job in verified
    }
    replacement_pending = {
        item_id for key in target_keys if key not in verified_keys
        for item_id in target_items_by_key[key]
    }
    target_items = {
        item_id for item_ids in target_items_by_key.values() for item_id in item_ids
    }
    hold_items = (selected_item_ids - target_items) | replacement_pending
    evicted: list[PlacementJob] = []
    for job in verified:
        if job.work_id in protected_work_ids:
            continue
        source_offer = index.get_delivery_offer(principal_scope, job.source_offer_id)
        if source_offer is None:
            continue
        item_id = source_offer.provider_item_id
        if (job.source_offer_id, job.source_revision) in target_keys or item_id in hold_items:
            continue
        try:
            evicted.append(evict_verified_placement_copy(index, job.job_id, at=now))
        except (CatalogError, PlacementError):
            continue
    return tuple(evicted)


async def plan_stored_optimization_policy(
    index: MediaIndex,
    adapter: JellyfinCatalogAdapter,
    policy: OptimizationPolicy,
    policy_revision: int,
    *,
    catalog_snapshot: tuple[dict[str, object], ...],
    offers: tuple[DeliveryOffer, ...],
    at: datetime,
) -> tuple[OptimizationJob, ...]:
    """Select authorized H.264 1080p offers from one complete snapshot and reserve jobs."""
    if at.tzinfo is None or at.utcoffset() is None:
        raise ValueError("Optimization planning time must include a timezone.")
    if policy_revision < 1:
        raise ValueError("Optimization policy revision must be positive.")
    if index.placement_capacity_usage(policy.destination_root) is None:
        raise CatalogError("Optimization policy requires configured destination capacity.")
    catalog_rows = {
        (str(row.get("provider_item_id")), str(row.get("source_revision"))): row
        for row in catalog_snapshot
        if row.get("provider") == "jellyfin" and row.get("freshness") == "fresh"
    }
    checked_at = at.astimezone(timezone.utc)
    eligible: dict[tuple[str, str], tuple[DeliveryOffer, OfferGrant]] = {}
    for offer in offers:
        if (
            offer.provider != "jellyfin"
            or offer.principal_scope != policy.principal_scope
            or offer.readiness != OfferReadiness.ready
            or offer.video_codec.casefold() != policy.source_video_codec.casefold()
            or (offer.width, offer.height) != (policy.source_width, policy.source_height)
            or (offer.provider_item_id, offer.source_revision) not in catalog_rows
        ):
            continue
        authorized = index.authorize_delivery_offer(
            policy.principal_scope, offer.offer_id, at=checked_at,
        )
        if authorized is None or authorized[0] != offer:
            continue
        key = (offer.work_id, offer.edition_id)
        current = eligible.get(key)
        if current is None or (offer.rendition_id, offer.offer_id) < (
            current[0].rendition_id, current[0].offer_id,
        ):
            eligible[key] = (offer, authorized[1])

    jobs: list[OptimizationJob] = []
    for (work_id, edition_id), (offer, grant) in sorted(eligible.items())[:policy.max_jobs_per_run]:
        evidence = offer.verified_readiness_evidence
        if evidence is None or evidence.content_sha256 is None:
            continue
        source_path = await adapter.resolve_local_item_path(
            item_id=offer.provider_item_id,
            allowed_roots=policy.allowed_source_roots,
        )
        suffix = Path(source_path).suffix.lower()
        if suffix not in {".mp4", ".m4v"}:
            continue
        destination_key = hashlib.sha256("\0".join((
            policy.principal_scope, policy.policy_id, work_id, edition_id,
            offer.source_revision, str(policy_revision), policy.target_video_codec,
        )).encode()).hexdigest()[:32]
        job = new_optimization_job(
            principal_scope=policy.principal_scope, work_id=work_id,
            policy_id=policy.policy_id, policy_revision=str(policy_revision),
            source_revision=offer.source_revision, source_path=source_path,
            source_sha256=evidence.content_sha256,
            source_offer_id=offer.offer_id, source_grant_id=grant.grant_id,
            staging_root=policy.staging_root, destination_root=policy.destination_root,
            relative_destination=f"{destination_key}.mp4",
            target_video_codec=policy.target_video_codec,
            minimum_savings_fraction=policy.minimum_savings_fraction,
            minimum_mean_vmaf=policy.minimum_mean_vmaf,
            minimum_free_bytes=policy.minimum_free_bytes, now=checked_at,
        )
        try:
            persisted = index.create_optimization_job(
                job,
                required_policy_revision=(policy.principal_scope, policy.policy_id, policy_revision),
            )
        except OptimizationAuthorizationError:
            continue
        jobs.append(persisted)
    return tuple(jobs)


async def plan_enabled_optimizations(
    index: MediaIndex,
    adapter: JellyfinCatalogAdapter,
    *,
    principal_scope: str,
    at: datetime | None = None,
    page_size: int = 500,
) -> tuple[OptimizationJob, ...]:
    """Refresh the viewer catalog and plan enabled optimization policies."""
    now = at or datetime.now(timezone.utc)
    if now.tzinfo is None or now.utcoffset() is None:
        raise ValueError("Optimization dispatch time must include a timezone.")
    await _verify_viewer(adapter)
    sync_result = await adapter.sync_incremental(index, principal_scope)
    if not sync_result.completed:
        return ()
    enabled = [
        (policy, revision) for policy, revision in index.list_optimization_policies(principal_scope)
        if policy.enabled
    ]
    if not enabled:
        return ()
    discovery_roots = tuple(sorted({
        root for policy, _revision in enabled for root in policy.allowed_source_roots
    }))
    if discovery_roots and callable(getattr(adapter, "inspect_viewer_playback_sources", None)):
        await discover_jellyfin_source_offers(
            index, adapter, principal_scope=principal_scope,
            allowed_source_roots=discovery_roots, limit=20, at=now,
        )
    capacity_by_root: dict[Path, tuple[int, int]] = {}
    for policy, _revision in enabled:
        settings = (policy.capacity_bytes, policy.minimum_free_bytes)
        if policy.destination_root in capacity_by_root and capacity_by_root[policy.destination_root] != settings:
            raise CatalogError("Optimization policies sharing a destination must use the same capacity settings.")
        capacity_by_root[policy.destination_root] = settings
    for root, (capacity, minimum_free) in capacity_by_root.items():
        index.configure_placement_capacity(
            root, capacity_bytes=capacity, minimum_free_bytes=minimum_free, at=now,
        )
        index.reconcile_placement_capacity(root)
    snapshot = read_indexed_catalog_snapshot(index, principal_scope, page_size=page_size)
    if snapshot is None:
        return ()
    offers = index.list_delivery_offers(principal_scope)
    jobs: list[OptimizationJob] = []
    for policy, revision in enabled:
        jobs.extend(await plan_stored_optimization_policy(
            index, adapter, policy, revision, catalog_snapshot=snapshot,
            offers=offers, at=now,
        ))
    return tuple(jobs)


async def plan_enabled_working_sets(
    index: MediaIndex,
    adapter: JellyfinCatalogAdapter,
    *,
    principal_scope: str,
    at: datetime | None = None,
    page_size: int = 500,
    environ: dict[str, str] | None = None,
) -> tuple[PlacementJob, ...]:
    """Refresh one bound catalog and dispatch all enabled stored policies.

    This is a bounded planning pass. It never wakes a centre or starts copies;
    the placement worker executes the resulting durable jobs separately.
    """
    now = at or datetime.now(timezone.utc)
    if now.tzinfo is None or now.utcoffset() is None:
        raise ValueError("Working-set dispatch time must include a timezone.")
    storage = configured_placement_storage(environ)
    if storage is None:
        raise CatalogError("Placement storage is not configured.")
    destination_root, staging_root, source_roots, capacity_bytes, minimum_free = storage
    await _verify_viewer(adapter)
    sync_result = await adapter.sync_incremental(index, principal_scope)
    if not sync_result.completed:
        return ()
    index.configure_placement_capacity(
        destination_root, capacity_bytes=capacity_bytes,
        minimum_free_bytes=minimum_free, at=now,
    )
    jobs: list[PlacementJob] = []
    policies = index.list_placement_policies(principal_scope)
    for policy, _revision in policies:
        if not policy.enabled:
            continue
        if (
            policy.destination_root != destination_root
            or policy.staging_root != staging_root
            or policy.minimum_free_bytes < minimum_free
        ):
            raise CatalogError("Stored placement policy does not match operator storage settings.")
        jobs.extend(await plan_stored_working_set(
            index, adapter, principal_scope=principal_scope,
            policy_id=policy.policy_id, allowed_source_roots=source_roots,
            at=now, page_size=page_size,
        ))
    evict_out_of_policy_placement_copies(
        index, principal_scope=principal_scope, policies=policies,
        destination_root=destination_root, at=now, page_size=page_size,
    )
    return tuple(jobs)


async def run_catalog_sync(index: MediaIndex, adapter: JellyfinCatalogAdapter, scope: str) -> None:
    """Sync immediately, then poll incrementally; periodically reverify identity."""
    while True:
        try:
            await _verify_viewer(adapter)
            result = await adapter.sync_incremental(index, scope)
            log.info("Jellyfin catalog sync complete: provider=jellyfin items=%d full=%s", result.received, result.full_scan)
            if result.completed:
                if __package__:
                    from .media_delivery import configured_source_roots
                else:
                    from media_delivery import configured_source_roots
                source_roots = configured_source_roots()
                if source_roots:
                    discovered = await discover_jellyfin_source_offers(
                        index, adapter, principal_scope=scope,
                        allowed_source_roots=source_roots, limit=10,
                    )
                    if discovered:
                        log.info("Jellyfin playback offers refreshed: count=%d", len(discovered))
        except asyncio.CancelledError:
            raise
        except Exception as exc:
            # Adapter errors contain no credentials, and never log provider response bodies.
            log.warning("Jellyfin catalog sync unavailable: %s", type(exc).__name__)
        await asyncio.sleep(60)
