# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Conservative canonical media identity derived from stable provider IDs."""

from __future__ import annotations

from urllib.parse import quote


_NAMESPACE_PRIORITY = {
    "movie": ("tmdb", "imdb"),
    "series": ("tvdb", "tmdb"),
    "episode": ("tvdb",),
}


def project_media_identity(
    provider: str,
    provider_item_id: str,
    media_type: str,
    provider_ids: dict[str, str] | None,
    reviewed_identity: dict[str, str] | None = None,
) -> dict[str, str] | None:
    """Return a stable work and provider edition ID, or leave identity unresolved.

    Titles and years never create identity links. The media type namespaces
    external identifiers, and an edition remains tied to its provider item so
    alternate cuts are not collapsed into one representation.
    """
    if not provider.strip() or not provider_item_id.strip():
        raise ValueError("Provider identity requires a provider and item ID.")
    try:
        provider.encode("utf-8")
        provider_item_id.encode("utf-8")
        media_type.encode("utf-8")
    except UnicodeEncodeError:
        return None
    kind = media_type.casefold()
    if provider.casefold() == "ozma-local":
        if reviewed_identity is not None:
            namespace = reviewed_identity.get("namespace", "").casefold()
            external_id = reviewed_identity.get("value", "").strip()
            if namespace in _NAMESPACE_PRIORITY.get(kind, ()) and external_id:
                try:
                    external_id.encode("utf-8")
                except UnicodeEncodeError:
                    return None
                return {
                    "work_id": f"{kind}:{namespace}:{quote(external_id, safe='')}",
                    "edition_id": f"ozma-local:{quote(provider_item_id, safe='')}",
                    "identity_namespace": namespace,
                    "identity_value": external_id,
                    "identity_source": "reviewed",
                }
        # A native file is a work only in the conservative asset sense: its
        # root-scoped path identity is playable without guessing by title.
        return {
            "work_id": f"asset:ozma-local:{quote(provider_item_id, safe='')}",
            "edition_id": f"ozma-local:{quote(provider_item_id, safe='')}",
            "identity_namespace": "ozma-asset",
            "identity_value": provider_item_id,
        }
    namespaces: dict[str, str] = {}
    for key, value in (provider_ids or {}).items():
        if not isinstance(key, str) or not isinstance(value, str) or not value.strip():
            continue
        namespace = key.casefold()
        external_id = value.strip()
        try:
            external_id.encode("utf-8")
        except UnicodeEncodeError:
            return None
        existing = namespaces.get(namespace)
        if existing is not None and existing != external_id:
            return None
        namespaces[namespace] = external_id
    priority = _NAMESPACE_PRIORITY.get(kind)
    if priority is None:
        return None
    selected = next(((namespace, namespaces[namespace]) for namespace in priority if namespace in namespaces), None)
    if selected is None:
        return None
    namespace, external_id = selected
    work_id = f"{media_type.casefold()}:{namespace}:{quote(external_id, safe='')}"
    edition_id = f"{provider.casefold()}:{quote(provider_item_id, safe='')}"
    return {
        "work_id": work_id,
        "edition_id": edition_id,
        "identity_namespace": namespace,
        "identity_value": external_id,
    }
