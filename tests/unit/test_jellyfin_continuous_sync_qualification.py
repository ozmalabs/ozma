from datetime import datetime, timedelta, timezone

from scripts.qualify_jellyfin_continuous_viewer_sync import (
    observation_targets,
    qualification_complete,
)


UTC = timezone.utc


def test_observation_target_requires_full_scan_and_full_day_window() -> None:
    started = datetime(2026, 12, 16, 0, 0, tzinfo=UTC)
    baseline = datetime(2026, 12, 15, 14, 10, tzinfo=UTC)
    scheduled_scan, minimum_until = observation_targets(
        started,
        baseline,
        full_scan_interval_seconds=86_400,
        minimum_observation_seconds=86_400,
    )

    assert scheduled_scan == datetime(2026, 12, 16, 14, 10, tzinfo=UTC)
    assert minimum_until == datetime(2026, 12, 17, 0, 0, tzinfo=UTC)


def test_qualification_waits_after_early_scan_for_full_observation_window() -> None:
    baseline = datetime(2026, 12, 15, 14, 10, tzinfo=UTC)
    scheduled = baseline + timedelta(days=1)
    minimum_until = datetime(2026, 12, 17, 0, 0, tzinfo=UTC)
    scan = scheduled + timedelta(seconds=5)

    assert not qualification_complete(
        now=scan,
        full_scan=scan,
        baseline_full_scan=baseline,
        scheduled_scan=scheduled,
        minimum_observation_until=minimum_until,
    )
    assert qualification_complete(
        now=minimum_until,
        full_scan=scan,
        baseline_full_scan=baseline,
        scheduled_scan=scheduled,
        minimum_observation_until=minimum_until,
    )


def test_qualification_rejects_early_scan_after_full_observation_window() -> None:
    baseline = datetime(2026, 12, 15, 14, 10, tzinfo=UTC)
    scheduled = baseline + timedelta(days=1)
    minimum_until = datetime(2026, 12, 16, 0, 0, tzinfo=UTC)
    early_scan = scheduled - timedelta(seconds=1)

    assert not qualification_complete(
        now=minimum_until,
        full_scan=early_scan,
        baseline_full_scan=baseline,
        scheduled_scan=scheduled,
        minimum_observation_until=minimum_until,
    )
