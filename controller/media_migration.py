# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Credential-free, deterministic preflight for provider viewer migration."""

from __future__ import annotations

from dataclasses import dataclass
import re
import uuid
from pathlib import Path
from typing import Any, Iterable, Mapping


_PROVIDER_USER_ID = re.compile(r"[0-9a-fA-F-]{32,36}\Z")
_PRINCIPAL_SCOPE = re.compile(r"[A-Za-z0-9._:@/-]{1,256}\Z")
JELLYFIN_MIGRATION_POLICY_FIELDS = (
    "IsAdministrator", "IsDisabled", "IsHidden", "EnableMediaPlayback",
    "EnableContentDeletion", "EnableContentDownloading", "EnableRemoteAccess", "EnableAllFolders",
)


@dataclass(frozen=True)
class ViewerObservation:
    """Read-only facts collected for one source viewer, with no credentials."""

    provider_user_id: str
    display_name: str
    principal_scope: str
    permissions: Mapping[str, bool | None]
    item_counts: Mapping[str, int]
    metadata_fields: frozenset[str]
    library_access: Mapping[str, Any] | None = None

    def __post_init__(self) -> None:
        if not _PROVIDER_USER_ID.fullmatch(self.provider_user_id):
            raise ValueError("Provider viewer ID must be a UUID-shaped identifier.")
        if not self.display_name.strip():
            raise ValueError("Provider viewer display name is required.")
        if not _PRINCIPAL_SCOPE.fullmatch(self.principal_scope):
            raise ValueError("Observed principal scope is invalid.")
        if any(not isinstance(key, str) or not key or (value is not None and not isinstance(value, bool))
               for key, value in self.permissions.items()):
            raise ValueError("Viewer permissions must be named boolean or unknown values.")
        if any(not isinstance(key, str) or not key or not isinstance(value, int)
               or isinstance(value, bool) or value < 0
               for key, value in self.item_counts.items()):
            raise ValueError("Viewer item counts must be non-negative integers.")
        if any(not isinstance(value, str) or not value for value in self.metadata_fields):
            raise ValueError("Observed metadata field names must be non-empty strings.")
        if self.library_access is not None:
            if set(self.library_access) != {"enable_all_folders", "enabled_folder_ids"}:
                raise ValueError("Observed library access fields are invalid.")
            all_folders = self.library_access["enable_all_folders"]
            folder_ids = self.library_access["enabled_folder_ids"]
            if not isinstance(all_folders, bool) or not isinstance(folder_ids, (tuple, list)):
                raise ValueError("Observed library access policy is malformed.")
            if any(not isinstance(value, str) or not _PROVIDER_USER_ID.fullmatch(value) for value in folder_ids):
                raise ValueError("Observed Jellyfin library IDs are malformed.")
            if len(set(value.casefold() for value in folder_ids)) != len(folder_ids):
                raise ValueError("Observed Jellyfin library IDs are duplicated.")


@dataclass(frozen=True)
class ViewerPrincipalMapping:
    """Explicit source-viewer to Ozma-account binding; intentionally no token."""

    provider_user_id: str
    ozma_user_id: str
    principal_scope: str

    def __post_init__(self) -> None:
        if not _PROVIDER_USER_ID.fullmatch(self.provider_user_id):
            raise ValueError("Provider viewer ID must be a UUID-shaped identifier.")
        try:
            parsed = uuid.UUID(self.ozma_user_id)
        except (ValueError, TypeError, AttributeError) as exc:
            raise ValueError("Ozma user ID must be a UUID.") from exc
        object.__setattr__(self, "ozma_user_id", str(parsed))
        if not _PRINCIPAL_SCOPE.fullmatch(self.principal_scope):
            raise ValueError("Principal scope is invalid.")


def build_viewer_migration_preflight(
    observations: Iterable[ViewerObservation],
    mappings: Iterable[ViewerPrincipalMapping],
    ozma_user_ids: Iterable[str],
    *,
    required_metadata_fields: Iterable[str] = (),
    required_permission_fields: Iterable[str] = JELLYFIN_MIGRATION_POLICY_FIELDS,
    expected_provider_user_ids: Iterable[str] | None = None,
) -> dict[str, Any]:
    """Report mapping, permissions, and metadata gaps before any cutover effect.

    The caller supplies viewer-scoped observations and an explicit mapping
    manifest. This function performs no provider requests, filesystem access,
    credential handling, or migration writes.
    """
    source_viewers = tuple(observations)
    requested_mappings = tuple(mappings)
    expected_raw = None if expected_provider_user_ids is None else tuple(expected_provider_user_ids)
    if expected_raw is not None and any(
        not isinstance(user_id, str) or not _PROVIDER_USER_ID.fullmatch(user_id)
        for user_id in expected_raw
    ):
        raise ValueError("Discovered provider viewer IDs must be UUID-shaped identifiers.")
    expected_ids = None if expected_raw is None else tuple(user_id.casefold() for user_id in expected_raw)
    known_users: set[str] = set()
    for user_id in ozma_user_ids:
        try:
            known_users.add(str(uuid.UUID(user_id)))
        except (ValueError, TypeError, AttributeError) as exc:
            raise ValueError("Known Ozma account IDs must be UUIDs.") from exc

    by_source: dict[str, list[ViewerPrincipalMapping]] = {}
    for mapping in requested_mappings:
        by_source.setdefault(mapping.provider_user_id.casefold(), []).append(mapping)
    observed_by_id: dict[str, list[ViewerObservation]] = {}
    for observation in source_viewers:
        observed_by_id.setdefault(observation.provider_user_id.casefold(), []).append(observation)
    required_fields = frozenset(required_metadata_fields)
    if any(not isinstance(field, str) or not field for field in required_fields):
        raise ValueError("Required metadata field names must be non-empty strings.")
    permission_fields = frozenset(required_permission_fields)
    if any(not isinstance(field, str) or not field for field in permission_fields):
        raise ValueError("Required permission field names must be non-empty strings.")

    duplicate_source_ids = sorted(
        source_id for source_id, values in observed_by_id.items() if len(values) != 1
    )
    duplicate_mapping_ids = sorted(
        source_id for source_id, values in by_source.items() if len(values) != 1
    )
    duplicate_inventory_ids = sorted(
        source_id for source_id in set(expected_ids or ())
        if (expected_ids or ()).count(source_id) != 1
    )
    inventory_ids = set(expected_ids or ())
    observed_ids = set(observed_by_id)
    unobserved_viewers = sorted(inventory_ids - observed_ids)
    observations_outside_inventory = sorted(observed_ids - inventory_ids) if expected_ids is not None else []
    mapped_accounts: dict[str, set[str]] = {}
    mapped_scopes: dict[str, set[str]] = {}
    viewer_rows: list[dict[str, Any]] = []
    unmapped: list[str] = []
    unknown_account = sorted({
        mapping.provider_user_id.casefold() for mapping in requested_mappings
        if mapping.ozma_user_id not in known_users
    })
    missing_metadata: list[dict[str, Any]] = []
    unknown_permissions: list[dict[str, Any]] = []
    scope_mismatches: list[dict[str, str]] = []

    for source_id in sorted(observed_by_id):
        if len(observed_by_id[source_id]) != 1:
            continue
        observation = observed_by_id[source_id][0]
        candidates = by_source.get(source_id, [])
        mapping = candidates[0] if len(candidates) == 1 else None
        missing = sorted(required_fields - observation.metadata_fields)
        if missing:
            missing_metadata.append({"provider_user_id": source_id, "fields": missing})
        unknown = sorted(
            key for key in permission_fields if observation.permissions.get(key) is None
        )
        if unknown:
            unknown_permissions.append({"provider_user_id": source_id, "fields": unknown})
        if mapping is None:
            unmapped.append(source_id)
            ozma_user_id = None
            scope = None
        else:
            ozma_user_id = mapping.ozma_user_id
            scope = mapping.principal_scope
            if scope != observation.principal_scope:
                scope_mismatches.append({
                    "provider_user_id": source_id,
                    "observed_principal_scope": observation.principal_scope,
                    "mapped_principal_scope": scope,
                })
        viewer_rows.append({
            "provider_user_id": source_id,
            "display_name": observation.display_name,
            "observed_principal_scope": observation.principal_scope,
            "ozma_user_id": ozma_user_id,
            "principal_scope": scope,
            "permissions": dict(sorted(observation.permissions.items())),
            "library_access": (
                {
                    "enable_all_folders": observation.library_access["enable_all_folders"],
                    "enabled_folder_ids": sorted(observation.library_access["enabled_folder_ids"]),
                }
                if observation.library_access is not None else None
            ),
            "item_counts": dict(sorted(observation.item_counts.items())),
            "missing_metadata_fields": missing,
        })

    if expected_ids is not None:
        unmapped.extend(
            source_id for source_id in unobserved_viewers if len(by_source.get(source_id, [])) != 1
        )
    unmapped = sorted(set(unmapped))
    orphan_mappings = sorted(set(by_source) - (observed_ids | inventory_ids))
    for mapping in requested_mappings:
        mapped_accounts.setdefault(mapping.ozma_user_id, set()).add(mapping.provider_user_id.casefold())
        mapped_scopes.setdefault(mapping.principal_scope, set()).add(mapping.provider_user_id.casefold())
    reused_accounts = sorted(
        account_id for account_id, source_ids in mapped_accounts.items()
        if len(source_ids) > 1
    )
    reused_scopes = sorted(
        scope for scope, source_ids in mapped_scopes.items() if len(source_ids) > 1
    )
    issues = {
        "source_inventory_empty": not bool(inventory_ids if expected_ids is not None else source_viewers),
        "duplicate_inventory_viewers": duplicate_inventory_ids,
        "duplicate_source_viewers": duplicate_source_ids,
        "duplicate_mappings": duplicate_mapping_ids,
        "unmapped_viewers": unmapped,
        "inventory_viewers_not_observed": unobserved_viewers,
        "observed_viewers_not_in_inventory": observations_outside_inventory,
        "orphan_mappings": orphan_mappings,
        "unknown_ozma_accounts": sorted(unknown_account),
        "ozma_accounts_reused_by_multiple_viewers": reused_accounts,
        "principal_scope_mismatches": sorted(scope_mismatches, key=lambda row: row["provider_user_id"]),
        "principal_scopes_reused_by_multiple_viewers": reused_scopes,
        "unknown_permissions": unknown_permissions,
        "unknown_library_access": sorted(
            row.provider_user_id.casefold() for row in source_viewers if row.library_access is None
        ),
        "missing_metadata": missing_metadata,
    }
    ready = not any(issues.values())
    return {
        "ready_for_cutover": ready,
        "credentials_included": False,
        "viewer_count": len(inventory_ids) if expected_ids is not None else len(source_viewers),
        "observed_viewer_count": len(source_viewers),
        "mapped_viewer_count": sum(row["ozma_user_id"] is not None for row in viewer_rows),
        "viewers": viewer_rows,
        "issues": issues,
    }


async def collect_jellyfin_viewer_observation(
    adapter: Any,
    index: Any,
    principal_scope: str,
) -> ViewerObservation:
    """Build a preflight observation from one token-bound viewer and full sync.

    Each viewer must be inspected through an adapter whose token is bound to
    that exact Jellyfin user. Tokens are used for the request only and never
    enter the returned observation.
    """
    if not principal_scope.strip():
        raise ValueError("Migration observation requires an explicit principal scope.")
    profile = await adapter.inspect_viewer_migration_profile()
    if profile.get("provider_user_id") != adapter.user_id:
        raise ValueError("Viewer profile identity does not match its adapter binding.")
    state = index.sync_state("jellyfin", principal_scope)
    if not state or state.get("state") != "complete" or not state.get("snapshot_revision"):
        raise ValueError("Migration observation requires a complete Jellyfin catalog sync.")

    counts: dict[str, int] = {}
    common_fields: set[str] | None = None
    cursor = None
    while True:
        page = index.browse_page(
            principal_scope, provider="jellyfin", include_stale=False,
            limit=1000, cursor=cursor,
        )
        for item in page.items:
            counts[item["media_type"]] = counts.get(item["media_type"], 0) + 1
            raw = item.get("raw_reference")
            if not isinstance(raw, dict):
                raise ValueError("Catalog metadata is malformed during migration observation.")
            fields = set(raw)
            common_fields = fields if common_fields is None else common_fields & fields
        cursor = page.next_cursor
        if cursor is None:
            break
    final_state = index.sync_state("jellyfin", principal_scope)
    if (
        not final_state or final_state.get("state") != "complete"
        or final_state.get("snapshot_revision") != state["snapshot_revision"]
    ):
        raise ValueError("Jellyfin catalog changed during migration observation.")
    final_profile = await adapter.inspect_viewer_migration_profile()
    if final_profile != profile:
        raise ValueError("Jellyfin viewer profile changed during migration observation.")

    return ViewerObservation(
        provider_user_id=profile["provider_user_id"],
        display_name=profile["display_name"],
        principal_scope=principal_scope,
        permissions=profile["permissions"],
        item_counts=counts,
        metadata_fields=frozenset(common_fields or ()),
        library_access=profile.get("library_access"),
    )


class MigrationObservationError(RuntimeError):
    """At least one configured viewer could not be safely observed."""


async def collect_jellyfin_migration_preflight(
    viewer_bindings: Iterable[tuple[Any, str]],
    mappings: Iterable[ViewerPrincipalMapping],
    index: Any,
    ozma_user_ids: Iterable[str],
    *,
    inventory_adapter: Any,
    file_roots_by_viewer: Mapping[str, Mapping[str, tuple[str | Path, str | Path]]],
    required_metadata_fields: Iterable[str] = (),
) -> dict[str, Any]:
    """Collect every configured viewer before evaluating household readiness.

    ``viewer_bindings`` contains one independently viewer-bound adapter and
    catalog scope per source viewer. A failed observation aborts the report so
    a partial household cannot appear ready. No tokens are accepted as mapping
    values or copied into the result.
    """
    observations: list[ViewerObservation] = []
    file_inventories: list[dict[str, Any]] = []
    try:
        inventory = await inventory_adapter.inspect_jellyfin_viewer_inventory()
        for adapter, principal_scope in viewer_bindings:
            observation = await collect_jellyfin_viewer_observation(
                adapter, index, principal_scope,
            )
            observations.append(observation)
            roots = file_roots_by_viewer.get(observation.provider_user_id.casefold())
            if not roots:
                raise MigrationObservationError(
                    "A configured viewer has no mapped media roots; no cutover report was produced."
                )
            file_inventories.append(await adapter.inspect_migration_file_inventory(roots))
        final_inventory = await inventory_adapter.inspect_jellyfin_viewer_inventory()
        if final_inventory != inventory:
            raise MigrationObservationError(
                "Jellyfin viewer inventory changed during preflight; no cutover report was produced."
            )
        inventory_by_id = {
            row["provider_user_id"].casefold(): row for row in final_inventory
        }
        for observation in observations:
            discovered = inventory_by_id.get(observation.provider_user_id.casefold())
            if discovered is None or (
                discovered["display_name"] != observation.display_name
                or discovered["permissions"] != dict(observation.permissions)
                or discovered.get("library_access") != (
                    {
                        "enable_all_folders": observation.library_access["enable_all_folders"],
                        "enabled_folder_ids": sorted(observation.library_access["enabled_folder_ids"]),
                    }
                    if observation.library_access is not None else None
                )
            ):
                raise MigrationObservationError(
                    "Viewer-scoped identity or permissions disagree with the admin inventory; "
                    "no cutover report was produced."
                )
    except MigrationObservationError:
        raise
    except Exception as exc:
        raise MigrationObservationError(
            "A configured Jellyfin viewer could not be completely observed; no cutover report was produced."
        ) from exc
    report = build_viewer_migration_preflight(
        observations, mappings, ozma_user_ids,
        required_metadata_fields=required_metadata_fields,
        expected_provider_user_ids=(row["provider_user_id"] for row in final_inventory),
    )
    report["provider_viewer_inventory"] = list(final_inventory)
    observed_by_id = {row.provider_user_id.casefold(): row for row in observations}
    file_inventory_issues: list[dict[str, Any]] = []
    for file_inventory in file_inventories:
        provider_user_id = file_inventory["provider_user_id"].casefold()
        observation = observed_by_id[provider_user_id]
        expected_count = observation.item_counts.get("movie", 0) + observation.item_counts.get("episode", 0)
        reasons = []
        if file_inventory["source_item_count"] != expected_count:
            reasons.append("catalog_file_count_mismatch")
        if file_inventory["unavailable_items"]:
            reasons.append("files_unavailable_or_outside_roots")
        if file_inventory["duplicate_file_references"]:
            reasons.append("duplicate_file_references_require_review")
        if reasons:
            file_inventory_issues.append({
                "provider_user_id": provider_user_id,
                "reasons": reasons,
                "unavailable_items": file_inventory["unavailable_items"],
                "duplicate_file_references": file_inventory["duplicate_file_references"],
            })
    report["file_inventories"] = file_inventories
    report["issues"]["file_inventory"] = file_inventory_issues
    report["ready_for_cutover"] = report["ready_for_cutover"] and not file_inventory_issues
    return report
