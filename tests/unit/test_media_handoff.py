from __future__ import annotations

from pathlib import Path
import subprocess
import sys

import pytest

from scripts import qualify_media_handoff as handoff


pytestmark = pytest.mark.unit

REPO_ROOT = Path(__file__).resolve().parents[2]


def _released(
    session_id: str = "browser-session",
    *,
    state: str = "closed",
    active: bool = False,
    sequence: int = 7,
    position_ms: int = 12345,
) -> dict:
    return {
        "session_id": session_id,
        "state": state,
        "active": active,
        "generation": 1,
        "sequence": sequence,
        "position_ms": position_ms,
    }


def _active(
    session_id: str = "native-session",
    *,
    state: str = "playing",
    active: bool = True,
) -> dict:
    return {
        "session_id": session_id,
        "state": state,
        "active": active,
        "generation": 2,
        "sequence": 1,
        "position_ms": 13000,
    }


def test_parse_native_cli_fields_handles_status_wait_and_stop_lines():
    assert handoff.parse_equals_fields(
        "playing offer_id=offer:one encoder_id=direct destination_id=local "
        "lease_session=sid-1 lease_generation=4"
    ) == {
        "offer_id": "offer:one",
        "encoder_id": "direct",
        "destination_id": "local",
        "lease_session": "sid-1",
        "lease_generation": "4",
    }
    assert handoff.parse_equals_fields(
        "resume: position_ms=12345 source=controller"
    ) == {"position_ms": "12345", "source": "controller"}
    assert handoff.parse_equals_fields(
        "media: offer_id=offer:one work_id=asset:one edition_id=edition:one source=ozma-local:id"
    ) == {
        "offer_id": "offer:one",
        "work_id": "asset:one",
        "edition_id": "edition:one",
        "source": "ozma-local:id",
    }
    assert handoff.parse_colon_fields(
        "state: paused position_ms: 12345"
    ) == {"state": "paused", "position_ms": "12345"}
    assert handoff.parse_colon_fields(
        "stopped position_ms: 13000 state: closed lease: closed"
    ) == {"position_ms": "13000", "state": "closed", "lease": "closed"}


def test_handoff_invariants_require_closed_old_lease_and_inert_old_credentials():
    handoff.assert_handoff_invariants(
        browser_session_id="browser-session",
        native_session_id="native-session",
        old_lease_released=_released(),
        native_active=_active(),
        old_lease_after_native=_released(),
        old_credential_event_status=409,
        old_token_on_new_status=403,
    )

    with pytest.raises(handoff.QualificationError, match="not explicitly closed"):
        handoff.assert_handoff_invariants(
            browser_session_id="browser-session",
            native_session_id="native-session",
            old_lease_released=_released(state="playing", active=True),
            native_active=_active(),
            old_lease_after_native=_released(),
            old_credential_event_status=409,
            old_token_on_new_status=403,
        )

    with pytest.raises(handoff.QualificationError, match="next active writer"):
        handoff.assert_handoff_invariants(
            browser_session_id="browser-session",
            native_session_id="native-session",
            old_lease_released=_released(),
            native_active=_active(state="closed", active=False),
            old_lease_after_native=_released(),
            old_credential_event_status=409,
            old_token_on_new_status=403,
        )

    with pytest.raises(handoff.QualificationError, match="generation did not advance"):
        handoff.assert_handoff_invariants(
            browser_session_id="browser-session",
            native_session_id="native-session",
            old_lease_released={**_released(), "generation": 3},
            native_active={**_active(), "generation": 2},
            old_lease_after_native=_released(),
            old_credential_event_status=409,
            old_token_on_new_status=403,
        )

    with pytest.raises(handoff.QualificationError, match="exposed a lease token"):
        handoff.assert_handoff_invariants(
            browser_session_id="browser-session",
            native_session_id="native-session",
            old_lease_released={**_released(), "lease_token": "secret"},
            native_active=_active(),
            old_lease_after_native=_released(),
            old_credential_event_status=409,
            old_token_on_new_status=403,
        )

    with pytest.raises(handoff.QualificationError, match="terminal/conflicting"):
        handoff.assert_handoff_invariants(
            browser_session_id="browser-session",
            native_session_id="native-session",
            old_lease_released=_released(),
            native_active=_active(),
            old_lease_after_native=_released(),
            old_credential_event_status=200,
            old_token_on_new_status=403,
        )

    with pytest.raises(handoff.QualificationError, match="new native lease"):
        handoff.assert_handoff_invariants(
            browser_session_id="browser-session",
            native_session_id="native-session",
            old_lease_released=_released(),
            native_active=_active(),
            old_lease_after_native=_released(),
            old_credential_event_status=409,
            old_token_on_new_status=409,
        )


def test_lease_expiry_evidence_requires_around_sixty_seconds_and_multiple_heartbeats():
    handoff.assert_lease_expiry_evidence(
        no_heartbeat_active_before_ttl=True,
        no_heartbeat_expired_at_seconds=60.25,
        heartbeat_offsets=[20.1, 40.2, 55.3],
        heartbeat_active_at_seconds=61.6,
        heartbeat_sequences=[2, 3, 4],
    )

    with pytest.raises(handoff.QualificationError, match="before the expected"):
        handoff.assert_lease_expiry_evidence(
            no_heartbeat_active_before_ttl=False,
            no_heartbeat_expired_at_seconds=60.25,
            heartbeat_offsets=[20.1, 40.2],
            heartbeat_active_at_seconds=61.6,
            heartbeat_sequences=[2, 3],
        )

    with pytest.raises(handoff.QualificationError, match="~60s window"):
        handoff.assert_lease_expiry_evidence(
            no_heartbeat_active_before_ttl=True,
            no_heartbeat_expired_at_seconds=55.0,
            heartbeat_offsets=[20.0, 40.0],
            heartbeat_active_at_seconds=61.0,
            heartbeat_sequences=[2, 3],
        )

    with pytest.raises(handoff.QualificationError, match="~60s window"):
        handoff.assert_lease_expiry_evidence(
            no_heartbeat_active_before_ttl=True,
            no_heartbeat_expired_at_seconds=70.0,
            heartbeat_offsets=[20.0, 40.0],
            heartbeat_active_at_seconds=71.0,
            heartbeat_sequences=[2, 3],
        )

    with pytest.raises(handoff.QualificationError, match="multiple heartbeats"):
        handoff.assert_lease_expiry_evidence(
            no_heartbeat_active_before_ttl=True,
            no_heartbeat_expired_at_seconds=60.0,
            heartbeat_offsets=[20.0],
            heartbeat_active_at_seconds=61.0,
            heartbeat_sequences=[2],
        )

    with pytest.raises(handoff.QualificationError, match="past the original TTL"):
        handoff.assert_lease_expiry_evidence(
            no_heartbeat_active_before_ttl=True,
            no_heartbeat_expired_at_seconds=60.0,
            heartbeat_offsets=[20.0, 40.0],
            heartbeat_active_at_seconds=59.0,
            heartbeat_sequences=[2, 3],
        )

    with pytest.raises(handoff.QualificationError, match="strictly increasing"):
        handoff.assert_lease_expiry_evidence(
            no_heartbeat_active_before_ttl=True,
            no_heartbeat_expired_at_seconds=60.0,
            heartbeat_offsets=[20.0, 40.0],
            heartbeat_active_at_seconds=61.0,
            heartbeat_sequences=[3, 2],
        )


def test_secret_redaction_removes_overlapping_credentials():
    text = "password=pw123 token=tok-abcdef lease=tok-abcdef-extra error"
    redacted = handoff.redact_secrets(text, ["pw123", "tok-abcdef", "tok-abcdef-extra", "", None])
    assert "pw123" not in redacted
    assert "tok-abcdef" not in redacted
    assert "<redacted>" in redacted
    assert redacted.count("<redacted>") == 3


def test_native_command_keeps_credentials_out_of_argv_and_environment(tmp_path, monkeypatch):
    token_file = tmp_path / "viewer.token"
    token_file.write_text("bearer-secret-value\n", encoding="utf-8")
    command = handoff.build_native_command(
        handoff.NATIVE_BINARY,
        origin="http://127.0.0.1:17480",
        token_file=token_file,
        state_dir=tmp_path / "state",
        mpv="/usr/bin/mpv",
    )
    joined = " ".join(command)
    assert "--headless" in command
    assert "--token-file" in command and str(token_file) in command
    assert "bearer-secret-value" not in joined
    assert command[-1] == "repl"

    monkeypatch.setenv("OZMA_MEDIA_TOKEN", "ambient-token-secret")
    monkeypatch.setenv("OZMA_MEDIA_TOKEN_FILE", str(token_file))
    monkeypatch.setenv("HTTP_PROXY", "http://proxy.example.invalid:8080")
    env = handoff.clean_child_env()
    assert not any(key.startswith("OZMA_") for key in env)
    assert "HTTP_PROXY" not in env
    assert "ambient-token-secret" not in repr(env)


def test_loopback_origin_validation_rejects_remote_and_credentialed_urls():
    handoff.assert_loopback_origin("http://127.0.0.1:17480")
    handoff.assert_loopback_origin("http://localhost:8080/")
    for bad in (
        "https://127.0.0.1:17480",
        "http://example.invalid:17480",
        "http://user:pass@127.0.0.1:17480",
        "http://127.0.0.1:17480/path",
        "http://127.0.0.1:17480/?query=1",
    ):
        with pytest.raises(handoff.QualificationError):
            handoff.assert_loopback_origin(bad)


def test_script_cli_help_works_without_importing_playwright_or_accepting_secret_flags():
    completed = subprocess.run(
        [sys.executable, str(REPO_ROOT / "scripts" / "qualify_media_handoff.py"), "--help"],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        timeout=20,
    )
    assert completed.returncode == 0, completed.stderr
    assert "handoff" in completed.stdout.lower()
    for forbidden in ("--password", "--token ", "--token-file", "--lease-token"):
        assert forbidden not in completed.stdout


def test_native_repl_helper_reads_commands_and_cleans_up_child_process():
    code = (
        "import sys\n"
        "print('ready', flush=True)\n"
        "for line in sys.stdin:\n"
        "    line = line.strip()\n"
        "    if line == 'quit':\n"
        "        break\n"
        "    print('state: playing position_ms: 1500 duration_ms: 45000 lease: active', flush=True)\n"
    )
    repl = handoff.NativeRepl([sys.executable, "-u", "-c", code], handoff.clean_child_env())
    try:
        assert repl.wait_contains("ready", timeout=5) == "ready"
        repl.send("play example")
        line = repl.wait_regex(r"^state: .* position_ms:", timeout=5)
        assert handoff.parse_colon_fields(line)["position_ms"] == "1500"
    finally:
        repl.close(timeout=5)
    assert repl.proc.poll() is not None
