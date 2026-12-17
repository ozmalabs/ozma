# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Adapters from the runtime media model to the pinned SDK media profile."""

from __future__ import annotations

import math
from typing import Any, Mapping

from .formats import AudioFormat, MediaPresentationFormat, PropertyEvidence, SubtitleFormat, VideoFormat
from .formats import Format
from .transforms import TransformCapability, TransformEvidence


MEDIA_FORMAT_SCHEMA = "org.ozma.media-format/1"
MEDIA_TRANSFORM_PLAN_SCHEMA = "org.ozma.media-transform-plan/1"


def _fact(value: Any, evidence: PropertyEvidence | None) -> dict[str, Any]:
    """Only export a value as known when its property has a timestamped source."""
    if value is None or evidence is None or evidence.observed_at is None:
        return {"state": "unknown", "reason": "not_observed"}
    return {"state": "known", "value": value, "evidence": evidence.to_dict()}


def _field(component: Any, name: str, *, source_name: str | None = None) -> dict[str, Any]:
    evidence = getattr(component, "evidence", {}).get(source_name or name)
    return _fact(getattr(component, name, None), evidence)


def _enum(value: str | None, evidence: PropertyEvidence | None) -> dict[str, Any]:
    return _fact(value, evidence)


def _video_track(video: VideoFormat, index: int) -> dict[str, Any]:
    video_evidence = video.evidence
    interlace_value = None if video.interlaced is None else (
        "interlaced" if video.interlaced else "progressive"
    )
    return {
        "track_id": f"video:{index}",
        "kind": "video",
        "codec": _field(video, "codec"),
        "profile": _field(video, "profile"),
        "level": _field(video, "level"),
        "tier": {"state": "unknown", "reason": "not_observed"},
        "pixel_format": _field(video, "pixel_format"),
        "width": _field(video, "width"),
        "height": _field(video, "height"),
        "frame_rate": _field(video, "framerate"),
        "frame_rate_mode": {"state": "unknown", "reason": "not_observed"},
        "interlace": _enum(interlace_value, video_evidence.get("interlaced")),
        "chroma_subsampling": _field(video, "chroma_subsampling"),
        "bit_depth": _field(video, "bit_depth"),
        "bitrate_bps": _field(video, "bitrate_bps"),
        "color": {
            "primaries": _field(video, "color_primaries"),
            "transfer": _field(video, "transfer_characteristics"),
            "matrix": _field(video, "matrix_coefficients"),
            "range": _field(video, "color_range"),
        },
        "hdr": {
            "present": _field(video, "hdr"),
            "format": _field(video, "hdr_format"),
            "dolby_vision_profile": _field(video, "dolby_vision_profile"),
            "dolby_vision_level": _field(video, "dolby_vision_level"),
            "dolby_vision_compatibility_id": _field(video, "dolby_vision_compatibility_id"),
            "dolby_vision_rpu_present": _field(video, "dolby_vision_rpu_present"),
            "dolby_vision_base_layer_present": _field(video, "dolby_vision_base_layer_present"),
            "dolby_vision_enhancement_layer_present": _field(video, "dolby_vision_enhancement_layer_present"),
            "mastering_display": _field(video, "mastering_display"),
            "content_light": _field(video, "content_light"),
            "dynamic_metadata": {"state": "unknown", "reason": "not_observed"},
        },
    }


def _audio_track(audio: AudioFormat, index: int) -> dict[str, Any]:
    return {
        "track_id": f"audio:{index}",
        "kind": "audio",
        "language": _field(audio, "language"),
        "role": _field(audio, "role"),
        "codec": _field(audio, "codec"),
        "profile": _field(audio, "profile"),
        "sample_rate": _field(audio, "sample_rate"),
        "channel_layout": _field(audio, "channel_layout"),
        "bit_depth": _field(audio, "bit_depth"),
        "bitrate_bps": _field(audio, "bitrate_bps"),
        "loudness_lufs": _field(audio, "loudness_lufs"),
    }


def _subtitle_track(subtitle: SubtitleFormat, index: int) -> dict[str, Any]:
    evidence = subtitle.evidence
    representation = subtitle.kind
    representation_fact = _enum(representation, evidence.get("kind"))
    sdh = _field(subtitle, "hearing_impaired", source_name="hearing_impaired")
    burn_in = _field(subtitle, "requires_burn_in")
    if burn_in["state"] == "known":
        rendering_value = "server_burn_in" if burn_in["value"] else "receiver"
        rendering = _enum(rendering_value, evidence.get("requires_burn_in"))
    else:
        rendering = {"state": "unknown", "reason": "not_observed"}
    return {
        "track_id": f"subtitle:{subtitle.stream_index if subtitle.stream_index is not None else index}",
        "kind": "subtitle",
        "language": _field(subtitle, "language"),
        "role": _field(subtitle, "role"),
        "codec": _field(subtitle, "codec"),
        "representation": representation_fact,
        "forced": _field(subtitle, "forced"),
        "sdh": sdh,
        "rendering": rendering,
    }


def to_sdk_media_format(media: MediaPresentationFormat) -> dict[str, Any]:
    """Return a revision-bound ``org.ozma.media-format/1`` document.

    Values without timestamped property provenance are intentionally emitted
    as unknown, even when the legacy runtime record contains a default value.
    The SDK schema remains the conformance oracle for this adapter.
    """
    if not media.source_revision or not media.source_revision.strip():
        raise ValueError("SDK media formats require a source revision.")
    tracks: list[dict[str, Any]] = []
    if media.video is not None:
        tracks.append(_video_track(media.video, 0))
    tracks.extend(_audio_track(item, index) for index, item in enumerate(media.audio_tracks))
    tracks.extend(_subtitle_track(item, index) for index, item in enumerate(media.subtitle_tracks))
    track_ids = [track["track_id"] for track in tracks]
    if len(track_ids) != len(set(track_ids)):
        raise ValueError("SDK media formats require unique track IDs within a source revision.")
    return {
        "schema": MEDIA_FORMAT_SCHEMA,
        "source_revision": media.source_revision,
        "container": _field(media, "container"),
        "tracks": tracks,
    }


_OPERATION_ALIASES = {
    "video_color_convert": "color_convert",
    "video_tone_map": "tone_map",
}
_RESOURCE_UNITS = {
    "bytes": "bytes", "bytes_per_second": "bytes_per_second",
    "cpu_cores": "cpu_cores", "gpu_units": "gpu_units",
    "memory_bytes": "memory_bytes", "sessions": "sessions",
}
_RESOURCE_CONVERSIONS = {"memory_mib": ("memory_bytes", 1024 * 1024)}


def to_sdk_media_predicate(media_format: Format) -> dict[str, Any]:
    """Project one concrete runtime format as an SDK track predicate."""
    if media_format.media_type.value not in {"video", "audio", "subtitle"}:
        raise ValueError(f"The SDK media transform profile does not support {media_format.media_type.value!r} yet.")
    component = media_format._sub()
    if component is None:
        raise ValueError("Transform format predicate has no typed media component.")
    properties = component.to_dict()
    properties.pop("schema_version", None)
    properties.pop("evidence", None)
    if "framerate" in properties:
        properties["frame_rate"] = properties.pop("framerate")
    properties = {name: value for name, value in properties.items() if value is not None}
    if media_format.subtitle_tracks is not None:
        tracks = sorted(
            ":".join((
                str(track.stream_index) if track.stream_index is not None else "unknown",
                track.codec or "unknown", track.kind or "unknown",
                track.language or "unknown", track.role or "unknown",
            ))
            for track in media_format.subtitle_tracks
        )
        properties["subtitle_tracks"] = tracks or "none"
    if media_format.selected_subtitle_stream_index is not None:
        properties["selected_subtitle_stream_index"] = media_format.selected_subtitle_stream_index
    if not properties:
        raise ValueError("Transform format predicate must contain at least one property.")
    return {"track_kind": media_format.media_type.value, "properties": properties}


def _flat_format_properties(media_format: Format) -> dict[str, Any]:
    return to_sdk_media_predicate(media_format)["properties"]


def to_sdk_transform_plan(plan: Any) -> dict[str, Any]:
    """Project a complete runtime plan into the pinned SDK plan contract."""
    steps = [to_sdk_transform_capability(step) for step in plan.steps]
    if any(capability is None for capability in steps):
        raise ValueError("SDK transform plans require a supported projection for every step.")
    return {
        "schema": MEDIA_TRANSFORM_PLAN_SCHEMA,
        "source": to_sdk_media_predicate(plan.source),
        "target": to_sdk_media_predicate(plan.target),
        "steps": steps,
        "total_quality_loss": plan.total_quality_loss,
        "estimated_latency_ms": plan.estimated_latency_ms,
        "total_resources": dict(sorted(plan.total_resources.items())),
    }


def _evidence_document(value: Mapping[str, Any] | PropertyEvidence | None, *, required: str) -> dict[str, str]:
    if isinstance(value, PropertyEvidence):
        document = value.to_dict()
    else:
        document = dict(value or {})
    if not document.get("source") or not document.get("observed_at"):
        raise ValueError(f"SDK {required} evidence requires a source and observation timestamp.")
    result = {key: str(document[key]) for key in ("source", "observed_at", "expires_at", "reference")
             if document.get(key) is not None}
    return result


def to_sdk_transform_capability(
    capability: TransformCapability,
    *,
    latency_evidence: Mapping[str, Any] | PropertyEvidence | None = None,
    verification_scope: str | None = None,
    verification_evidence: Mapping[str, Any] | PropertyEvidence | None = None,
    resource_units: Mapping[str, str] | None = None,
    effect_evidence: Mapping[str, Mapping[str, Any] | PropertyEvidence] | None = None,
    latency_basis: str = "declared",
) -> dict[str, Any]:
    """Project one runtime operation into the SDK transform schema.

    Latency and verification provenance come from the capability's timestamped
    evidence or explicit arguments. The adapter refuses to manufacture claims.
    """
    latency_evidence = latency_evidence or capability.latency_evidence
    verification_evidence = verification_evidence or capability.verification_evidence
    verification_scope = verification_scope or capability.verification_scope
    if capability.execution_instance_id is None:
        raise ValueError("SDK transform capabilities require an exact execution instance.")
    operation = _OPERATION_ALIASES.get(capability.operation, capability.operation)
    operations = {
        "passthrough", "remux", "video_encode", "audio_encode", "color_convert",
        "tone_map", "subtitle_convert", "subtitle_burn_in",
    }
    if operation not in operations:
        raise ValueError(f"Transform operation {capability.operation!r} has no SDK profile mapping.")
    if len(capability.inputs) != 1 or len(capability.outputs) != 1:
        raise ValueError("SDK transform capabilities currently require one input and one output format.")
    if capability.inputs[0].media_type != capability.outputs[0].media_type:
        raise ValueError("SDK transform capabilities must preserve their media track kind.")
    if latency_basis not in {"declared", "measured"}:
        raise ValueError("SDK transform latency basis must be declared or measured.")

    latency_ms = math.ceil(capability.latency_ms)
    latency = {
        "estimate_ms": latency_ms,
        "basis": latency_basis,
        "evidence": _evidence_document(latency_evidence, required="latency"),
    }
    if latency_basis == "measured" and isinstance(latency_evidence, PropertyEvidence) \
            and latency_evidence.basis.value != "measured":
        raise ValueError("Measured SDK latency requires measured evidence.")

    if capability.evidence == TransformEvidence.verified:
        if not verification_scope:
            raise ValueError("Verified SDK transforms require a verification scope.")
        verification = {
            "status": "locally_verified",
            "scope": verification_scope,
            "evidence": _evidence_document(verification_evidence, required="verification"),
        }
    elif capability.evidence == TransformEvidence.discovered:
        verification = {"status": "discovered"}
    else:
        verification = {"status": "declared"}

    source_properties = _flat_format_properties(capability.inputs[0])
    target_properties = _flat_format_properties(capability.outputs[0])
    effects: list[dict[str, Any]] = []
    for name in sorted(source_properties.keys() | target_properties.keys()):
        present_in, present_out = name in source_properties, name in target_properties
        same = present_in and present_out and source_properties[name] == target_properties[name]
        effect = "preserve" if same else "drop" if present_in and not present_out else "change"
        row: dict[str, Any] = {
            "property": f"{capability.inputs[0].media_type.value}.{name}",
            "effect": effect,
            "quality_loss": "none" if same else "not_applicable",
        }
        evidence_key = name
        supplied = (effect_evidence or {}).get(evidence_key)
        if supplied is None and name == "quality.perceptual":
            supplied = capability.quality_loss_evidence
        if supplied is not None and not same:
            row["evidence"] = _evidence_document(supplied, required="effect")
        effects.append(row)
    quality_effect: dict[str, Any] = {
        "property": "quality.perceptual",
        "effect": "change" if capability.quality_loss > 0 else "preserve",
        "quality_loss": "bounded" if capability.quality_loss > 0 else "none",
    }
    if capability.quality_loss > 0:
        quality_effect["quality_loss_bound"] = capability.quality_loss
    if capability.quality_loss_evidence is not None:
        quality_effect["evidence"] = _evidence_document(
            capability.quality_loss_evidence, required="quality-loss",
        )
    effects.append(quality_effect)
    if not effects:
        raise ValueError("SDK transform capabilities must declare at least one format effect.")

    units = dict(_RESOURCE_UNITS)
    units.update(resource_units or {})
    resources = []
    for name, amount in sorted(capability.resources.items()):
        if amount == 0:
            continue
        converted = _RESOURCE_CONVERSIONS.get(name)
        if converted is not None:
            sdk_name, scale = converted
            unit = units[sdk_name]
            resources.append({
                "resource_id": f"{capability.execution_instance_id}:{sdk_name}",
                "amount": amount * scale,
                "unit": unit,
            })
            continue
        unit = units.get(name)
        if unit is None:
            raise ValueError(f"SDK transform resource {name!r} requires an explicit unit mapping.")
        resources.append({
            "resource_id": f"{capability.execution_instance_id}:{name}",
            "amount": amount,
            "unit": unit,
        })

    return {
        "schema": "org.ozma.media-transform-capability/1",
        "capability_id": capability.id,
        "revision": capability.revision,
        "provider": capability.provider,
        "execution_instance": capability.execution_instance_id,
        "operation": operation,
        "input": to_sdk_media_predicate(capability.inputs[0]),
        "output": to_sdk_media_predicate(capability.outputs[0]),
        "effects": effects,
        "resources": resources,
        "latency": latency,
        "verification": verification,
    }
