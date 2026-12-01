# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unit tests for Phase 0 Controller Mobile API (`/api/v1/mobile/*`)."""

from __future__ import annotations

import base64
import ipaddress
import os
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, rsa
from cryptography.x509.oid import NameOID
from fastapi import FastAPI, Request
from fastapi.testclient import TestClient

# Ensure controller/ is importable as top-level (matching controller runtime)
_CONTROLLER_DIR = str(Path(__file__).resolve().parents[3] / "controller")
if _CONTROLLER_DIR not in sys.path:
    sys.path.insert(0, _CONTROLLER_DIR)

from auth import ALL_SCOPES, SCOPE_READ, SCOPE_WRITE, AuthContext  # noqa: E402
from mobile_enrollment import (  # noqa: E402
    DEFAULT_CERT_LIFETIME_DAYS,
    DEFAULT_MAX_DEVICES_PER_USER,
    DEFAULT_TOKEN_TTL_SECONDS,
    MOBILE_WG_SUBNET,
    MobileClientCA,
    MobileEnrollmentManager,
    build_router,
)


def _gen_wg_pubkey() -> str:
    return base64.b64encode(os.urandom(32)).decode("ascii")


def _gen_p256_pubkey_pem() -> tuple[ec.EllipticCurvePrivateKey, str]:
    priv = ec.generate_private_key(ec.SECP256R1())
    pub_pem = priv.public_key().public_bytes(
        serialization.Encoding.PEM,
        serialization.PublicFormat.SubjectPublicKeyInfo,
    ).decode("ascii")
    return priv, pub_pem


def _gen_p256_csr_pem(cn: str = "mobile-device") -> tuple[ec.EllipticCurvePrivateKey, str]:
    priv = ec.generate_private_key(ec.SECP256R1())
    csr = (
        x509.CertificateSigningRequestBuilder()
        .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, cn)]))
        .sign(priv, hashes.SHA256())
    )
    return priv, csr.public_bytes(serialization.Encoding.PEM).decode("ascii")


class FakeClock:
    def __init__(self, start: float = 1_700_000_000.0) -> None:
        self.now = start

    def __call__(self) -> float:
        return self.now

    def advance(self, seconds: float) -> None:
        self.now += seconds


def _make_test_app(
    manager: MobileEnrollmentManager,
    *,
    auth_ctx_factory=None,
) -> FastAPI:
    app = FastAPI()

    @app.middleware("http")
    async def inject_auth(request: Request, call_next):
        if request.url.path not in {"/api/v1/mobile/enroll", "/api/v1/mobile/renew"}:
            if auth_ctx_factory is not None:
                ctx = auth_ctx_factory(request)
                if ctx is not None:
                    request.state.auth = ctx
        return await call_next(request)

    app.include_router(build_router(manager))
    return app


def _admin_ctx(_request: Request) -> AuthContext:
    return AuthContext(
        authenticated=True,
        scopes=ALL_SCOPES,
        source_ip="127.0.0.1",
        auth_method="jwt",
        user_id="admin-1",
    )


def _user_ctx(user_id: str) -> AuthContext:
    return AuthContext(
        authenticated=True,
        scopes=[SCOPE_READ, SCOPE_WRITE],
        source_ip="10.202.0.2",
        auth_method="jwt",
        user_id=user_id,
    )


class TestEnrollmentTokens:
    def test_qr_token_format_entropy_and_ttl(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(
            controller_endpoint="https://ctrl.example.com:8443",
            now_fn=clock,
        )
        tok = mgr.create_enrollment_token(user_id="user-alice")
        assert tok["qr_uri"].startswith(
            f"ozma-enroll://v1/{tok['token']}/{mgr.ca.fingerprint}/https://ctrl.example.com:8443"
        )
        # 160-bit token_urlsafe(20) -> 27 URL-safe chars (20 raw bytes)
        raw = base64.urlsafe_b64decode(tok["token"] + "==")
        assert len(raw) == 20
        assert tok["expires_at"] - tok["created_at"] == DEFAULT_TOKEN_TTL_SECONDS

    def test_token_expires_after_10_minutes(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        tok = mgr.create_enrollment_token(user_id="user-alice")
        clock.advance(DEFAULT_TOKEN_TTL_SECONDS + 1)

        _, pub_pem = _gen_p256_pubkey_pem()
        resp = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": tok["token"],
                "wg_public_key": _gen_wg_pubkey(),
                "mtls_public_key_pem": pub_pem,
            },
        )
        assert resp.status_code == 401
        assert resp.json()["detail"]["code"] == "token_expired"

    def test_token_is_single_use_and_atomic(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        tok = mgr.create_enrollment_token(user_id="user-alice")
        _, pub_pem = _gen_p256_pubkey_pem()

        r1 = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": tok["token"],
                "wg_public_key": _gen_wg_pubkey(),
                "mtls_public_key_pem": pub_pem,
            },
        )
        assert r1.status_code == 201

        r2 = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": tok["token"],
                "wg_public_key": _gen_wg_pubkey(),
                "mtls_public_key_pem": pub_pem,
            },
        )
        assert r2.status_code == 401
        assert r2.json()["detail"]["code"] == "token_already_used"

    def test_concurrent_token_consumption_allows_exactly_one(self) -> None:
        mgr = MobileEnrollmentManager()
        tok = mgr.create_enrollment_token(user_id="user-race")

        def attempt(_i: int) -> bool:
            _, pub_pem = _gen_p256_pubkey_pem()
            try:
                mgr.enroll(
                    token=tok["token"],
                    wg_public_key=_gen_wg_pubkey(),
                    mtls_public_key_pem=pub_pem,
                )
                return True
            except Exception:
                return False

        with ThreadPoolExecutor(max_workers=8) as pool:
            results = list(pool.map(attempt, range(8)))
        assert sum(results) == 1


class TestEnrollmentAndIPAllocation:
    def test_enroll_allocates_10_202_ip_and_issues_30d_mtls_cert(self) -> None:
        clock = FakeClock()
        added_peers: list[str] = []
        mgr = MobileEnrollmentManager(
            now_fn=clock,
            on_add_wg_peer=lambda dev: added_peers.append(dev.device_id),
        )
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        tok = mgr.create_enrollment_token(user_id="user-1")
        _, csr_pem = _gen_p256_csr_pem()
        resp = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": tok["token"],
                "wg_public_key": _gen_wg_pubkey(),
                "csr_pem": csr_pem,
                "device_name": "Pixel 9",
                "platform": "android",
                "key_backing_tier": "strongbox",
                "key_attestation": {"chain": ["leaf", "intermediate"]},
                "play_integrity_verdict": {"deviceRecognitionVerdict": ["MEETS_DEVICE_INTEGRITY"]},
            },
        )
        assert resp.status_code == 201
        data = resp.json()
        assigned = ipaddress.IPv4Address(data["assigned_ip"])
        assert assigned in MOBILE_WG_SUBNET
        assert assigned not in ipaddress.IPv4Network("10.200.0.0/16")
        assert data["assigned_ip"] == "10.202.0.2"
        assert data["attestation_verdict"] == "verified"
        assert data["key_backing_tier"] == "strongbox"
        assert data["device_id"] in added_peers
        assert data["wireguard"]["assigned_ip"] == "10.202.0.2/32"

        cert = x509.load_pem_x509_certificate(data["mtls_certificate_pem"].encode("utf-8"))
        cn = cert.subject.get_attributes_for_oid(NameOID.COMMON_NAME)[0].value
        assert cn == f"user-1:{data['device_id']}"
        lifetime = (cert.not_valid_after_utc - cert.not_valid_before_utc).days
        assert lifetime == DEFAULT_CERT_LIFETIME_DAYS

    def test_enroll_rejects_invalid_keys(self) -> None:
        mgr = MobileEnrollmentManager()
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        tok1 = mgr.create_enrollment_token(user_id="user-1")
        _, pub_pem = _gen_p256_pubkey_pem()
        bad_wg = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": tok1["token"],
                "wg_public_key": "not-valid-base64!!!",
                "mtls_public_key_pem": pub_pem,
            },
        )
        assert bad_wg.status_code == 400
        assert bad_wg.json()["detail"]["code"] == "invalid_wg_key"

        # Non-P-256 (RSA) mTLS key rejected
        rsa_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        rsa_pem = rsa_key.public_key().public_bytes(
            serialization.Encoding.PEM,
            serialization.PublicFormat.SubjectPublicKeyInfo,
        ).decode("ascii")
        tok2 = mgr.create_enrollment_token(user_id="user-1")
        bad_mtls = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": tok2["token"],
                "wg_public_key": _gen_wg_pubkey(),
                "mtls_public_key_pem": rsa_pem,
            },
        )
        assert bad_mtls.status_code == 400
        assert bad_mtls.json()["detail"]["code"] == "invalid_mtls_key"

    def test_per_user_device_limit_default_10(self) -> None:
        mgr = MobileEnrollmentManager()
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        enrolled_ids: list[str] = []
        for i in range(DEFAULT_MAX_DEVICES_PER_USER):
            tok = mgr.create_enrollment_token(user_id="user-limit")
            _, pub_pem = _gen_p256_pubkey_pem()
            resp = client.post(
                "/api/v1/mobile/enroll",
                json={
                    "token": tok["token"],
                    "wg_public_key": _gen_wg_pubkey(),
                    "mtls_public_key_pem": pub_pem,
                    "device_name": f"phone-{i}",
                },
            )
            assert resp.status_code == 201
            enrolled_ids.append(resp.json()["device_id"])

        # 11th device must be rejected with 409
        tok_11 = mgr.create_enrollment_token(user_id="user-limit")
        _, pub_pem_11 = _gen_p256_pubkey_pem()
        resp_11 = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": tok_11["token"],
                "wg_public_key": _gen_wg_pubkey(),
                "mtls_public_key_pem": pub_pem_11,
            },
        )
        assert resp_11.status_code == 409
        assert resp_11.json()["detail"]["code"] == "device_limit_reached"

        # Revoking one frees a slot
        del_resp = client.delete(f"/api/v1/mobile/devices/{enrolled_ids[0]}")
        assert del_resp.status_code == 200

        tok_after = mgr.create_enrollment_token(user_id="user-limit")
        _, pub_pem_after = _gen_p256_pubkey_pem()
        resp_after = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": tok_after["token"],
                "wg_public_key": _gen_wg_pubkey(),
                "mtls_public_key_pem": pub_pem_after,
            },
        )
        assert resp_after.status_code == 201

    def test_require_device_integrity_policy_toggle(self) -> None:
        # Default False: unverified/software-backed succeeds with recorded verdict
        mgr_permissive = MobileEnrollmentManager(require_device_integrity=False)
        tok1 = mgr_permissive.create_enrollment_token(user_id="user-1")
        _, pub1 = _gen_p256_pubkey_pem()
        res1 = mgr_permissive.enroll(
            token=tok1["token"],
            wg_public_key=_gen_wg_pubkey(),
            mtls_public_key_pem=pub1,
            key_backing_tier="software",
        )
        assert res1["attestation_verdict"] == "unverified"

        # Strict True: unverified or failed attestation rejected with 403
        mgr_strict = MobileEnrollmentManager(require_device_integrity=True)
        client = TestClient(_make_test_app(mgr_strict, auth_ctx_factory=_admin_ctx))

        tok2 = mgr_strict.create_enrollment_token(user_id="user-1")
        _, pub2 = _gen_p256_pubkey_pem()
        r_fail = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": tok2["token"],
                "wg_public_key": _gen_wg_pubkey(),
                "mtls_public_key_pem": pub2,
                "key_backing_tier": "software",
            },
        )
        assert r_fail.status_code == 403
        assert r_fail.json()["detail"]["code"] == "integrity_required"

        # Verified hardware-backed + Play Integrity passes
        tok3 = mgr_strict.create_enrollment_token(user_id="user-1")
        _, pub3 = _gen_p256_pubkey_pem()
        r_ok = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": tok3["token"],
                "wg_public_key": _gen_wg_pubkey(),
                "mtls_public_key_pem": pub3,
                "platform": "android",
                "key_backing_tier": "tee",
                "key_attestation": {"chain": ["leaf"]},
                "play_integrity_verdict": {"deviceRecognitionVerdict": ["MEETS_STRONG_INTEGRITY"]},
            },
        )
        assert r_ok.status_code == 201
        assert r_ok.json()["attestation_verdict"] == "verified"


class TestRenewalAndRevocation:
    def test_renew_requires_valid_mtls_and_issues_fresh_30d_cert(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        # Unauthenticated renew rejected
        no_cert = client.post("/api/v1/mobile/renew", json={})
        assert no_cert.status_code == 401
        assert no_cert.json()["detail"]["code"] == "mtls_required"

        # Untrusted CA cert rejected
        other_ca = MobileClientCA(common_name="Rogue CA")
        _, rogue_pub = _gen_p256_pubkey_pem()
        rogue_key = serialization.load_pem_public_key(rogue_pub.encode("utf-8"))
        rogue_cert_pem, _, _ = other_ca.issue_client_cert(
            user_id="user-1",
            device_id="dev-1",
            public_key=rogue_key,
        )
        untrusted = client.post(
            "/api/v1/mobile/renew",
            headers={"X-Client-Cert": base64.b64encode(rogue_cert_pem.encode("utf-8")).decode("ascii")},
            json={},
        )
        assert untrusted.status_code == 401
        assert untrusted.json()["detail"]["code"] == "invalid_client_cert"

        # Enroll real device
        tok = mgr.create_enrollment_token(user_id="user-1")
        _, pub_pem = _gen_p256_pubkey_pem()
        enrolled = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": tok["token"],
                "wg_public_key": _gen_wg_pubkey(),
                "mtls_public_key_pem": pub_pem,
            },
        ).json()
        old_cert_pem = enrolled["mtls_certificate_pem"]
        old_serial = enrolled["cert_serial"]

        # Advance 15 days (day-15 renewal window) and renew
        clock.advance(15 * 86400)
        renewed = client.post(
            "/api/v1/mobile/renew",
            headers={"X-Client-Cert": base64.b64encode(old_cert_pem.encode("utf-8")).decode("ascii")},
            json={},
        )
        assert renewed.status_code == 200
        r_data = renewed.json()
        assert r_data["cert_serial"] != old_serial
        assert r_data["last_seen"] == clock.now
        assert old_serial in mgr.revoked_serials

        # Old cert cannot be replayed
        replay = client.post(
            "/api/v1/mobile/renew",
            headers={"X-Client-Cert": base64.b64encode(old_cert_pem.encode("utf-8")).decode("ascii")},
            json={},
        )
        assert replay.status_code == 401
        assert replay.json()["detail"]["code"] == "cert_revoked"

        # Expired new cert rejected
        clock.advance(31 * 86400)
        expired = client.post(
            "/api/v1/mobile/renew",
            headers={"X-Client-Cert": base64.b64encode(r_data["mtls_certificate_pem"].encode("utf-8")).decode("ascii")},
            json={},
        )
        assert expired.status_code == 401
        assert expired.json()["detail"]["code"] == "cert_expired"

    def test_delete_revokes_immediately_and_blocks_renew(self) -> None:
        clock = FakeClock()
        removed_peers: list[str] = []
        dropped_devices: list[str] = []
        mgr = MobileEnrollmentManager(
            now_fn=clock,
            on_remove_wg_peer=lambda dev: removed_peers.append(dev.device_id),
            on_drop_sessions=lambda dev_id: dropped_devices.append(dev_id),
        )
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        tok = mgr.create_enrollment_token(user_id="user-alice")
        _, pub_pem = _gen_p256_pubkey_pem()
        enrolled = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": tok["token"],
                "wg_public_key": _gen_wg_pubkey(),
                "mtls_public_key_pem": pub_pem,
            },
        ).json()
        dev_id = enrolled["device_id"]
        mgr.register_session(dev_id, "relay-sess-1")
        assert dev_id in mgr.wg_peers

        del_resp = client.delete(f"/api/v1/mobile/devices/{dev_id}")
        assert del_resp.status_code == 200
        d_data = del_resp.json()
        assert d_data["revoked"] is True
        assert d_data["dropped_sessions"] == ["relay-sess-1"]
        assert dev_id not in mgr.wg_peers
        assert dev_id in removed_peers
        assert dev_id in dropped_devices
        assert enrolled["cert_serial"] in mgr.revoked_serials
        assert mgr.active_sessions_for(dev_id) == set()

        # Immediate block on renew
        renew_resp = client.post(
            "/api/v1/mobile/renew",
            headers={"X-Client-Cert": base64.b64encode(enrolled["mtls_certificate_pem"].encode("utf-8")).decode("ascii")},
            json={},
        )
        assert renew_resp.status_code == 401
        assert renew_resp.json()["detail"]["code"] == "cert_revoked"


class TestDeviceManagementPermissions:
    def test_list_get_delete_scoped_to_owner_or_admin(self) -> None:
        mgr = MobileEnrollmentManager()
        current_user = {"ctx": _admin_ctx(None)}  # type: ignore[arg-type]

        app = _make_test_app(mgr, auth_ctx_factory=lambda _req: current_user["ctx"])
        client = TestClient(app)

        _, pub_a = _gen_p256_pubkey_pem()
        tok_a = mgr.create_enrollment_token(user_id="alice")
        dev_a = mgr.enroll(token=tok_a["token"], wg_public_key=_gen_wg_pubkey(), mtls_public_key_pem=pub_a)

        _, pub_b = _gen_p256_pubkey_pem()
        tok_b = mgr.create_enrollment_token(user_id="bob")
        dev_b = mgr.enroll(token=tok_b["token"], wg_public_key=_gen_wg_pubkey(), mtls_public_key_pem=pub_b)

        # Admin sees both
        r_admin = client.get("/api/v1/mobile/devices")
        assert r_admin.status_code == 200
        assert r_admin.json()["count"] == 2

        # Alice sees only Alice's device
        current_user["ctx"] = _user_ctx("alice")
        r_alice = client.get("/api/v1/mobile/devices")
        assert r_alice.status_code == 200
        assert r_alice.json()["count"] == 1
        assert r_alice.json()["devices"][0]["device_id"] == dev_a["device_id"]

        # Alice cannot read or delete Bob's device
        assert client.get(f"/api/v1/mobile/devices/{dev_b['device_id']}").status_code == 403
        assert client.delete(f"/api/v1/mobile/devices/{dev_b['device_id']}").status_code == 403

        # Alice can read and delete her own device
        assert client.get(f"/api/v1/mobile/devices/{dev_a['device_id']}").status_code == 200
        assert client.delete(f"/api/v1/mobile/devices/{dev_a['device_id']}").status_code == 200


class TestNodeOnboardingAndPhoneRegistration:
    def test_onboard_node_json_and_token_reuse_rejected(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        tok = mgr.create_enrollment_token(user_id="admin-1")
        resp = client.post(
            "/api/v1/nodes/onboard",
            json={
                "token": tok["token"],
                "node_id": "display-stick-01",
                "machine_class": "display-stick-v1",
                "endpoint": "10.200.0.55:7381",
                "payload": "ozma-node-enroll://v1/ignored/display-stick-v1",
            },
        )
        assert resp.status_code == 200
        data = resp.json()
        assert data["ok"] is True
        assert data["node_id"] == "display-stick-01"
        assert data["machine_class"] == "display-stick-v1"
        assert ipaddress.IPv4Address(data["assigned_ip"]) in MOBILE_WG_SUBNET
        assert "display-stick-01" in mgr.onboarded_nodes

        # Token is single-use
        reuse = client.post(
            "/api/v1/nodes/onboard",
            json={"token": tok["token"], "node_id": "display-stick-02"},
        )
        assert reuse.status_code == 401
        assert reuse.json()["detail"]["code"] == "token_already_used"

    def test_onboard_node_raw_uri_and_validation_errors(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        tok = mgr.create_enrollment_token(user_id="admin-1")
        raw_uri = (
            f"ozma-node-enroll://v1/{tok['token']}/display-stick-v1/"
            "ctrl.ozma.local:8443?name=stick-lab-01"
        )
        resp = client.post(
            "/api/v1/nodes/onboard",
            content=raw_uri,
            headers={"Content-Type": "text/plain"},
        )
        assert resp.status_code == 200
        data = resp.json()
        assert data["ok"] is True
        assert data["node_id"] == "stick-lab-01"
        assert data["machine_class"] == "display-stick-v1"
        assert data["endpoint"] == "ctrl.ozma.local:8443"
        assert ipaddress.IPv4Address(data["assigned_ip"]) in MOBILE_WG_SUBNET

        # Unsupported URI version
        bad_ver = client.post(
            "/api/v1/nodes/onboard",
            content="ozma-node-enroll://v2/tok_12345678",
            headers={"Content-Type": "text/plain"},
        )
        assert bad_ver.status_code == 400
        assert bad_ver.json()["detail"]["code"] == "invalid_payload"

        # Expired token
        exp_tok = mgr.create_enrollment_token(user_id="admin-1", ttl_seconds=10)
        clock.advance(11)
        expired = client.post(
            "/api/v1/nodes/onboard",
            json={"token": exp_tok["token"], "node_id": "stick-late"},
        )
        assert expired.status_code == 401
        assert expired.json()["detail"]["code"] == "token_expired"

    def test_register_phone_node_create_update_and_validation(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        payload = {
            "device_id": "pixel-9-pro",
            "mesh_ip": "10.202.0.12",
            "capabilities": {"camera": True, "microphone": True, "uac2_audio": True},
            "ports": [
                {"id": "camera", "direction": "source", "media_type": "video"},
                {"id": "audio_in", "direction": "source", "media_type": "audio"},
                {"id": "audio_out", "direction": "sink", "media_type": "audio"},
                {"id": "battery", "direction": "source", "media_type": "data"},
            ],
        }
        resp = client.post("/api/v1/nodes/register-phone", json=payload)
        assert resp.status_code == 200
        data = resp.json()
        assert data["ok"] is True
        assert data["node_id"] == "pixel-9-pro"
        assert data["mesh_ip"] == "10.202.0.12"
        assert "pixel-9-pro" in mgr.phone_nodes
        first_reg = mgr.phone_nodes["pixel-9-pro"].registered_at

        # Update existing phone node (also using Android `id` alias)
        clock.advance(5)
        upd = client.post(
            "/api/v1/nodes/register-phone",
            json={
                "id": "pixel-9-pro",
                "mesh_ip": "10.202.0.13",
                "capabilities": {"camera": False, "microphone": True},
                "ports": [{"id": "audio_in", "direction": "source", "media_type": "audio"}],
            },
        )
        assert upd.status_code == 200
        assert upd.json()["ok"] is True
        assert upd.json()["node_id"] == "pixel-9-pro"
        assert mgr.phone_nodes["pixel-9-pro"].mesh_ip == "10.202.0.13"
        assert mgr.phone_nodes["pixel-9-pro"].registered_at == first_reg
        assert mgr.phone_nodes["pixel-9-pro"].updated_at == first_reg + 5

        # Validation errors
        bad_id = client.post("/api/v1/nodes/register-phone", json={"device_id": "  ", "mesh_ip": "10.202.0.12"})
        assert bad_id.status_code == 400
        assert bad_id.json()["detail"]["code"] == "invalid_device_id"

        bad_ip = client.post("/api/v1/nodes/register-phone", json={"device_id": "p1", "mesh_ip": "not-an-ip"})
        assert bad_ip.status_code == 400
        assert bad_ip.json()["detail"]["code"] == "invalid_mesh_ip"

        # Unauthenticated request rejected
        unauth_client = TestClient(_make_test_app(mgr, auth_ctx_factory=None))
        unauth = unauth_client.post("/api/v1/nodes/register-phone", json=payload)
        assert unauth.status_code == 401

    def test_phone_audio_uplink_and_status(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        reg = client.post(
            "/api/v1/nodes/register-phone",
            json={
                "device_id": "pixel-9-pro",
                "mesh_ip": "10.202.0.12",
                "capabilities": {"microphone": True},
                "ports": [{"id": "audio_in", "direction": "source", "media_type": "audio"}],
            },
        )
        assert reg.status_code == 200

        initial_status = client.get("/api/v1/nodes/pixel-9-pro/phone-status")
        assert initial_status.status_code == 200
        s0 = initial_status.json()
        assert s0["ok"] is True
        assert s0["node_id"] == "pixel-9-pro"
        assert s0["mesh_ip"] == "10.202.0.12"
        assert s0["frames_received"] == 0
        assert s0["bytes_received"] == 0
        assert s0["last_seq"] is None
        assert s0["last_audio_at"] is None

        frame1 = b"\x01\x02" * 320
        b64_1 = base64.b64encode(frame1).decode("ascii")
        clock.advance(2)
        up1 = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-audio",
            json={
                "sample_rate_hz": 16000,
                "channels": 1,
                "pcm_base64": b64_1,
                "seq": 1,
            },
        )
        assert up1.status_code == 200
        assert up1.json() == {
            "ok": True,
            "node_id": "pixel-9-pro",
            "frames_received": 1,
            "bytes_received": len(frame1),
            "last_seq": 1,
        }

        frame2 = b"\x03\x04" * 480
        b64_2 = base64.b64encode(frame2).decode("ascii")
        clock.advance(3)
        up2 = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-audio",
            json={
                "sample_rate_hz": 48000,
                "channels": 2,
                "pcm_base64": b64_2,
                "seq": 2,
            },
        )
        assert up2.status_code == 200
        assert up2.json() == {
            "ok": True,
            "node_id": "pixel-9-pro",
            "frames_received": 2,
            "bytes_received": len(frame1) + len(frame2),
            "last_seq": 2,
        }

        status_after = client.get("/api/v1/nodes/pixel-9-pro/phone-status")
        assert status_after.status_code == 200
        s1 = status_after.json()
        assert s1["frames_received"] == 2
        assert s1["bytes_received"] == len(frame1) + len(frame2)
        assert s1["last_seq"] == 2
        assert s1["last_audio_at"] == clock()

        # Re-registering preserves uplink stats
        rereg = client.post(
            "/api/v1/nodes/register-phone",
            json={"device_id": "pixel-9-pro", "mesh_ip": "10.202.0.15"},
        )
        assert rereg.status_code == 200
        s2 = client.get("/api/v1/nodes/pixel-9-pro/phone-status").json()
        assert s2["mesh_ip"] == "10.202.0.15"
        assert s2["frames_received"] == 2
        assert s2["bytes_received"] == len(frame1) + len(frame2)
        assert s2["last_seq"] == 2

    def test_phone_audio_uplink_validation_and_404(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        valid_b64 = base64.b64encode(b"\x00\x01" * 160).decode("ascii")

        # Unknown node returns 404 on both endpoints
        missing_audio = client.post(
            "/api/v1/nodes/unknown-phone/phone-audio",
            json={"sample_rate_hz": 16000, "channels": 1, "pcm_base64": valid_b64, "seq": 0},
        )
        assert missing_audio.status_code == 404
        assert missing_audio.json()["detail"]["code"] == "phone_node_not_found"

        missing_status = client.get("/api/v1/nodes/unknown-phone/phone-status")
        assert missing_status.status_code == 404
        assert missing_status.json()["detail"]["code"] == "phone_node_not_found"

        # Register node for payload validation tests
        assert (
            client.post(
                "/api/v1/nodes/register-phone",
                json={"device_id": "pixel-9-pro", "mesh_ip": "10.202.0.12"},
            ).status_code
            == 200
        )

        # Oversized payload (> 65536 bytes) rejected
        oversized_b64 = base64.b64encode(b"\x01" * 65537).decode("ascii")
        too_big = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-audio",
            json={"sample_rate_hz": 16000, "channels": 1, "pcm_base64": oversized_b64, "seq": 1},
        )
        assert too_big.status_code == 400
        assert too_big.json()["detail"]["code"] == "audio_payload_too_large"

        # Invalid base64 rejected
        bad_b64 = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-audio",
            json={"sample_rate_hz": 16000, "channels": 1, "pcm_base64": "not!valid!b64", "seq": 1},
        )
        assert bad_b64.status_code == 400
        assert bad_b64.json()["detail"]["code"] == "invalid_audio_payload"

        # Empty base64 rejected
        empty_b64 = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-audio",
            json={"sample_rate_hz": 16000, "channels": 1, "pcm_base64": "", "seq": 1},
        )
        assert empty_b64.status_code == 400
        assert empty_b64.json()["detail"]["code"] == "invalid_audio_payload"

        # Invalid sample rate rejected
        bad_rate = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-audio",
            json={"sample_rate_hz": 4000, "channels": 1, "pcm_base64": valid_b64, "seq": 1},
        )
        assert bad_rate.status_code == 400
        assert bad_rate.json()["detail"]["code"] == "invalid_sample_rate"

        # Invalid channel count rejected
        bad_ch = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-audio",
            json={"sample_rate_hz": 16000, "channels": 3, "pcm_base64": valid_b64, "seq": 1},
        )
        assert bad_ch.status_code == 400
        assert bad_ch.json()["detail"]["code"] == "invalid_channels"

        # Invalid seq rejected
        bad_seq = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-audio",
            json={"sample_rate_hz": 16000, "channels": 1, "pcm_base64": valid_b64, "seq": -1},
        )
        assert bad_seq.status_code == 400
        assert bad_seq.json()["detail"]["code"] == "invalid_seq"

        # Unauthenticated requests rejected
        unauth_client = TestClient(_make_test_app(mgr, auth_ctx_factory=None))
        assert (
            unauth_client.post(
                "/api/v1/nodes/pixel-9-pro/phone-audio",
                json={"sample_rate_hz": 16000, "channels": 1, "pcm_base64": valid_b64, "seq": 1},
            ).status_code
            == 401
        )
        assert unauth_client.get("/api/v1/nodes/pixel-9-pro/phone-status").status_code == 401

    def test_phone_video_uplink_latest_and_status(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        reg = client.post(
            "/api/v1/nodes/register-phone",
            json={
                "device_id": "pixel-9-pro",
                "mesh_ip": "10.202.0.12",
                "capabilities": {"camera": True},
                "ports": [{"id": "video_in", "direction": "source", "media_type": "video"}],
            },
        )
        assert reg.status_code == 200

        s0 = client.get("/api/v1/nodes/pixel-9-pro/phone-status").json()
        assert s0["video_frames_received"] == 0
        assert s0["video_bytes_received"] == 0
        assert s0["last_video_seq"] is None
        assert s0["last_video_at"] is None
        assert s0["last_video_width"] is None
        assert s0["last_video_height"] is None
        assert s0["last_video_codec"] is None

        # No frame yet -> 404
        empty_latest = client.get("/api/v1/nodes/pixel-9-pro/phone-video/latest")
        assert empty_latest.status_code == 404
        assert empty_latest.json()["detail"]["code"] == "video_frame_not_found"

        # Upload JPEG frame
        jpeg_bytes = b"\xff\xd8\xff\xe0" + b"\x11\x22" * 128
        b64_jpeg = base64.b64encode(jpeg_bytes).decode("ascii")
        clock.advance(2)
        up1 = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-video",
            json={
                "width": 1280,
                "height": 720,
                "codec": "jpeg",
                "frame_base64": b64_jpeg,
                "seq": 1,
            },
        )
        assert up1.status_code == 200
        assert up1.json() == {
            "ok": True,
            "node_id": "pixel-9-pro",
            "video_frames_received": 1,
            "video_bytes_received": len(jpeg_bytes),
            "last_video_seq": 1,
        }

        latest_jpeg = client.get("/api/v1/nodes/pixel-9-pro/phone-video/latest")
        assert latest_jpeg.status_code == 200
        assert latest_jpeg.headers["content-type"].startswith("image/jpeg")
        assert latest_jpeg.content == jpeg_bytes

        # Upload H264 frame
        h264_bytes = b"\x00\x00\x00\x01\x67" + b"\xab\xcd" * 64
        b64_h264 = base64.b64encode(h264_bytes).decode("ascii")
        clock.advance(3)
        up2 = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-video",
            json={
                "width": 1920,
                "height": 1080,
                "codec": "h264",
                "frame_base64": b64_h264,
                "seq": 2,
            },
        )
        assert up2.status_code == 200
        assert up2.json() == {
            "ok": True,
            "node_id": "pixel-9-pro",
            "video_frames_received": 2,
            "video_bytes_received": len(jpeg_bytes) + len(h264_bytes),
            "last_video_seq": 2,
        }

        latest_h264 = client.get("/api/v1/nodes/pixel-9-pro/phone-video/latest")
        assert latest_h264.status_code == 200
        assert latest_h264.headers["content-type"].startswith("application/octet-stream")
        assert latest_h264.content == h264_bytes

        # Upload H265 frame
        h265_bytes = b"\x00\x00\x00\x01\x40" + b"\xef" * 32
        b64_h265 = base64.b64encode(h265_bytes).decode("ascii")
        clock.advance(1)
        up3 = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-video",
            json={
                "width": 3840,
                "height": 2160,
                "codec": "h265",
                "frame_base64": b64_h265,
                "seq": 3,
            },
        )
        assert up3.status_code == 200
        total_bytes = len(jpeg_bytes) + len(h264_bytes) + len(h265_bytes)
        assert up3.json() == {
            "ok": True,
            "node_id": "pixel-9-pro",
            "video_frames_received": 3,
            "video_bytes_received": total_bytes,
            "last_video_seq": 3,
        }

        s1 = client.get("/api/v1/nodes/pixel-9-pro/phone-status").json()
        assert s1["video_frames_received"] == 3
        assert s1["video_bytes_received"] == total_bytes
        assert s1["last_video_seq"] == 3
        assert s1["last_video_at"] == clock()
        assert s1["last_video_width"] == 3840
        assert s1["last_video_height"] == 2160
        assert s1["last_video_codec"] == "h265"

        # Re-registering preserves video stats and latest frame
        rereg = client.post(
            "/api/v1/nodes/register-phone",
            json={"device_id": "pixel-9-pro", "mesh_ip": "10.202.0.15"},
        )
        assert rereg.status_code == 200
        s2 = client.get("/api/v1/nodes/pixel-9-pro/phone-status").json()
        assert s2["video_frames_received"] == 3
        assert s2["video_bytes_received"] == total_bytes
        assert s2["last_video_seq"] == 3
        latest_after_rereg = client.get("/api/v1/nodes/pixel-9-pro/phone-video/latest")
        assert latest_after_rereg.status_code == 200
        assert latest_after_rereg.content == h265_bytes

    def test_phone_video_uplink_validation_and_404(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        valid_b64 = base64.b64encode(b"\xff\xd8\xff\xd9").decode("ascii")

        # Unknown node returns 404 on both endpoints
        missing_post = client.post(
            "/api/v1/nodes/unknown-phone/phone-video",
            json={"width": 640, "height": 480, "codec": "jpeg", "frame_base64": valid_b64, "seq": 0},
        )
        assert missing_post.status_code == 404
        assert missing_post.json()["detail"]["code"] == "phone_node_not_found"

        missing_latest = client.get("/api/v1/nodes/unknown-phone/phone-video/latest")
        assert missing_latest.status_code == 404
        assert missing_latest.json()["detail"]["code"] == "phone_node_not_found"

        # Register node for payload validation tests
        assert (
            client.post(
                "/api/v1/nodes/register-phone",
                json={"device_id": "pixel-9-pro", "mesh_ip": "10.202.0.12"},
            ).status_code
            == 200
        )

        # Invalid codec rejected
        bad_codec = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-video",
            json={"width": 640, "height": 480, "codec": "vp9", "frame_base64": valid_b64, "seq": 1},
        )
        assert bad_codec.status_code == 400
        assert bad_codec.json()["detail"]["code"] == "invalid_video_codec"

        # Invalid dimensions rejected (0, > 4096, bool)
        for bad_w, bad_h in [(0, 480), (640, 4097), (True, 480), (640, "480")]:
            bad_dim = client.post(
                "/api/v1/nodes/pixel-9-pro/phone-video",
                json={
                    "width": bad_w,
                    "height": bad_h,
                    "codec": "jpeg",
                    "frame_base64": valid_b64,
                    "seq": 1,
                },
            )
            assert bad_dim.status_code == 400
            assert bad_dim.json()["detail"]["code"] == "invalid_video_dimensions"

        # Invalid seq rejected
        bad_seq = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-video",
            json={"width": 640, "height": 480, "codec": "jpeg", "frame_base64": valid_b64, "seq": -1},
        )
        assert bad_seq.status_code == 400
        assert bad_seq.json()["detail"]["code"] == "invalid_seq"

        # Empty base64 rejected
        empty_b64 = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-video",
            json={"width": 640, "height": 480, "codec": "jpeg", "frame_base64": "", "seq": 1},
        )
        assert empty_b64.status_code == 400
        assert empty_b64.json()["detail"]["code"] == "invalid_video_payload"

        # Invalid base64 rejected
        bad_b64 = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-video",
            json={
                "width": 640,
                "height": 480,
                "codec": "jpeg",
                "frame_base64": "not!valid!b64",
                "seq": 1,
            },
        )
        assert bad_b64.status_code == 400
        assert bad_b64.json()["detail"]["code"] == "invalid_video_payload"

        # Oversized payload (> 524288 bytes) rejected
        oversized_b64 = base64.b64encode(b"\x01" * 524289).decode("ascii")
        too_big = client.post(
            "/api/v1/nodes/pixel-9-pro/phone-video",
            json={"width": 640, "height": 480, "codec": "jpeg", "frame_base64": oversized_b64, "seq": 1},
        )
        assert too_big.status_code == 400
        assert too_big.json()["detail"]["code"] == "video_payload_too_large"

        # Unauthenticated requests rejected
        unauth_client = TestClient(_make_test_app(mgr, auth_ctx_factory=None))
        assert (
            unauth_client.post(
                "/api/v1/nodes/pixel-9-pro/phone-video",
                json={"width": 640, "height": 480, "codec": "jpeg", "frame_base64": valid_b64, "seq": 1},
            ).status_code
            == 401
        )
        assert unauth_client.get("/api/v1/nodes/pixel-9-pro/phone-video/latest").status_code == 401


class TestAgentApprovalsAndPauseResume:
    def test_agent_status_pause_and_resume(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        # Initial status is running with 0 pending approvals
        st0 = client.get("/api/v1/agent/status")
        assert st0.status_code == 200
        assert st0.json()["paused"] is False
        assert st0.json()["state"] == "running"
        assert st0.json()["pending_count"] == 0

        # Pause with empty body
        p1 = client.post("/api/v1/agent/pause")
        assert p1.status_code == 200
        assert p1.json()["paused"] is True
        assert p1.json()["state"] == "paused"
        assert p1.json()["updated_by"] == "admin-1"

        # Resume via /api/v1/agent/resume
        r1 = client.post("/api/v1/agent/resume")
        assert r1.status_code == 200
        assert r1.json()["paused"] is False
        assert r1.json()["state"] == "running"

        # ControllerFleetClient.setAgentPaused(true/false) sends {"paused": bool}
        p2 = client.post("/api/v1/agent/pause", json={"paused": True})
        assert p2.status_code == 200
        assert p2.json()["paused"] is True

        p3 = client.post("/api/v1/agent/pause", json={"paused": False})
        assert p3.status_code == 200
        assert p3.json()["paused"] is False

    def test_agent_approvals_pending_and_decisions(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        a1 = mgr.enqueue_agent_approval(
            "Run apt upgrade on workstation-1",
            agent_name="ozma-agent",
            workstation="workstation-1",
            action_type="shell.exec",
        )
        a2 = mgr.enqueue_agent_approval(
            "Delete /tmp/cache on workstation-2",
            workstation="workstation-2",
        )
        a3 = mgr.enqueue_agent_approval(
            "Read /var/log/syslog",
            workstation="workstation-1",
            action_type="log.read",
        )

        # List pending via /api/v1/agent/approvals/pending and /api/v1/approvals/pending
        pending_resp = client.get("/api/v1/agent/approvals/pending")
        assert pending_resp.status_code == 200
        pending_data = pending_resp.json()
        assert pending_data["count"] == 3
        assert [item["id"] for item in pending_data["approvals"]] == [a1["id"], a2["id"], a3["id"]]
        assert pending_data["approvals"][0]["agent_name"] == "ozma-agent"
        assert pending_data["approvals"][0]["workstation"] == "workstation-1"

        fleet_pending = client.get("/api/v1/approvals/pending")
        assert fleet_pending.status_code == 200
        assert fleet_pending.json()["count"] == 3

        # Approve a1
        r_app = client.post(f"/api/v1/agent/approvals/{a1['id']}/approve")
        assert r_app.status_code == 200
        assert r_app.json()["decision"] == "approve"
        assert r_app.json()["status"] == "approved"
        assert r_app.json()["approval"]["decided_by"] == "admin-1"

        # Deny a2
        r_deny = client.post(f"/api/v1/agent/approvals/{a2['id']}/deny")
        assert r_deny.status_code == 200
        assert r_deny.json()["decision"] == "deny"
        assert r_deny.json()["status"] == "denied"

        # Always-allow a3
        r_aa = client.post(f"/api/v1/agent/approvals/{a3['id']}/always-allow")
        assert r_aa.status_code == 200
        assert r_aa.json()["decision"] == "always_allow"
        assert r_aa.json()["status"] == "always_allowed"

        # Pending list is now empty, status reflects always_allowed_rules
        assert client.get("/api/v1/agent/approvals/pending").json()["count"] == 0
        st = client.get("/api/v1/agent/status").json()
        assert st["pending_count"] == 0
        assert "log.read" in st["always_allowed_rules"]

        # Fleet decide endpoint also works
        a4 = mgr.enqueue_agent_approval("Restart nginx", workstation="web-1")
        r_decide = client.post(f"/api/v1/approvals/{a4['id']}/decide", json={"decision": "always_allow"})
        assert r_decide.status_code == 200
        assert r_decide.json()["status"] == "always_allowed"

    def test_agent_approvals_validation_auth_and_concurrency(self) -> None:
        mgr = MobileEnrollmentManager()
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        # Unknown approval -> 404
        missing = client.post("/api/v1/agent/approvals/apr_missing/approve")
        assert missing.status_code == 404
        assert missing.json()["detail"]["code"] == "approval_not_found"

        # Invalid decision on /decide -> 400
        item = mgr.enqueue_agent_approval("Reboot node", workstation="node-1")
        bad_dec = client.post(f"/api/v1/approvals/{item['id']}/decide", json={"decision": "maybe"})
        assert bad_dec.status_code == 400
        assert bad_dec.json()["detail"]["code"] == "invalid_decision"

        # Concurrent decision: exactly one thread wins, others get 409
        def _decide_once(_idx: int) -> int:
            return client.post(f"/api/v1/agent/approvals/{item['id']}/approve").status_code

        with ThreadPoolExecutor(max_workers=6) as pool:
            statuses = list(pool.map(_decide_once, range(6)))
        assert statuses.count(200) == 1
        assert statuses.count(409) == 5

        # Unauthenticated requests rejected
        unauth_client = TestClient(_make_test_app(mgr, auth_ctx_factory=None))
        assert unauth_client.get("/api/v1/agent/status").status_code == 401
        assert unauth_client.get("/api/v1/agent/approvals/pending").status_code == 401
        assert unauth_client.post("/api/v1/agent/approvals", json={"action_summary": "test"}).status_code == 401
        assert unauth_client.post("/api/v1/agent/pause").status_code == 401
        assert unauth_client.post("/api/v1/agent/resume").status_code == 401
        assert unauth_client.post(f"/api/v1/agent/approvals/{item['id']}/deny").status_code == 401

    def test_agent_approval_enqueue_endpoint(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        resp = client.post(
            "/api/v1/agent/approvals",
            json={
                "agent_name": "ozma-agent-win",
                "action_summary": "Install security update KB5034441",
                "workstation": "ws-finance-01",
            },
        )
        assert resp.status_code == 201
        data = resp.json()
        assert data["ok"] is True
        approval = data["approval"]
        assert approval["agent_name"] == "ozma-agent-win"
        assert approval["action_summary"] == "Install security update KB5034441"
        assert approval["workstation"] == "ws-finance-01"
        assert approval["status"] == "pending"

        pending = client.get("/api/v1/agent/approvals/pending").json()
        assert pending["count"] == 1
        assert pending["approvals"][0]["id"] == approval["id"]

        bad = client.post(
            "/api/v1/agent/approvals",
            json={"agent_name": "ozma-agent", "action_summary": "   ", "workstation": "ws-1"},
        )
        assert bad.status_code == 400
        assert bad.json()["detail"]["code"] == "invalid_approval"


class TestDisplayIrEndpoints:
    @staticmethod
    def _collect_nodes(nodes: list[dict]) -> list[dict]:
        flat: list[dict] = []
        for node in nodes:
            flat.append(node)
            flat.extend(TestDisplayIrEndpoints._collect_nodes(node.get("children", [])))
        return flat

    def test_fleet_and_node_display_ir_scenes(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        # Register a phone node so fleet and node Display IR reflect real node state
        reg = client.post(
            "/api/v1/nodes/register-phone",
            json={"device_id": "pixel-9-pro", "mesh_ip": "10.202.0.15", "vendor": "Google"},
        )
        assert reg.status_code == 200

        fleet_resp = client.get("/api/v1/display/ir")
        assert fleet_resp.status_code == 200
        fleet_scene = fleet_resp.json()
        assert fleet_scene["viewport"]["width"] == 1080
        assert fleet_scene["viewport"]["height"] >= 420
        assert len(fleet_scene["nodes"]) >= 2

        flat_fleet = self._collect_nodes(fleet_scene["nodes"])
        roles = {n["role"] for n in flat_fleet}
        assert "card" in roles
        assert "text" in roles
        assert "button" in roles
        assert all("source" in n and "bounds" in n for n in flat_fleet)
        interactive_buttons = [n for n in flat_fleet if n["role"] == "button" and n.get("interactive")]
        assert len(interactive_buttons) >= 2

        node_resp = client.get("/api/v1/nodes/pixel-9-pro/display-ir")
        assert node_resp.status_code == 200
        node_scene = node_resp.json()
        assert node_scene["node_id"] == "pixel-9-pro"
        flat_node = self._collect_nodes(node_scene["nodes"])
        assert any(n["role"] == "card" and "pixel-9-pro" in (n.get("label") or "") for n in flat_node)
        assert any(n["role"] == "text" and n.get("value") == "online" for n in flat_node)
        assert any(n["role"] == "button" and n.get("interactive") is True for n in flat_node)

        # Unknown/whitespace node_id validation and generic node fallback
        generic_resp = client.get("/api/v1/nodes/workstation-42/display-ir")
        assert generic_resp.status_code == 200
        assert generic_resp.json()["node_id"] == "workstation-42"

        blank_resp = client.get("/api/v1/nodes/%20%20/display-ir")
        assert blank_resp.status_code == 400
        assert blank_resp.json()["detail"]["code"] == "invalid_node_id"

    def test_display_ir_action_and_auth(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        act = client.post(
            "/api/v1/display/ir/action",
            json={"node_id": "pixel-9-pro", "action_id": "node-action-inspect-pixel-9-pro"},
        )
        assert act.status_code == 200
        body = act.json()
        assert body["ok"] is True
        assert body["action_id"] == "node-action-inspect-pixel-9-pro"
        assert body["node_id"] == "pixel-9-pro"
        assert "recorded_at" in body

        recorded = mgr.list_display_ir_actions()
        assert len(recorded) == 1
        assert recorded[0]["actor"] == "admin-1"
        assert recorded[0]["action_id"] == "node-action-inspect-pixel-9-pro"

        bad = client.post("/api/v1/display/ir/action", json={"node_id": "n1", "action_id": "  "})
        assert bad.status_code == 400
        assert bad.json()["detail"]["code"] == "invalid_action"

        unauth_client = TestClient(_make_test_app(mgr, auth_ctx_factory=None))
        assert unauth_client.get("/api/v1/display/ir").status_code == 401
        assert unauth_client.get("/api/v1/nodes/n1/display-ir").status_code == 401
        assert unauth_client.post("/api/v1/display/ir/action", json={"action_id": "a1"}).status_code == 401


class TestAndroidEndToEndLifecycle:
    def test_full_android_lifecycle_end_to_end(self) -> None:
        clock = FakeClock()
        added_peers: list[str] = []
        removed_peers: list[str] = []
        mgr = MobileEnrollmentManager(
            controller_endpoint="https://ctrl.example.com:8443",
            now_fn=clock,
            on_add_wg_peer=lambda dev: added_peers.append(dev.device_id),
            on_remove_wg_peer=lambda dev: removed_peers.append(dev.device_id),
        )
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        # 1. Generate ozma-enroll://v1/... QR
        qr_resp = client.post(
            "/api/v1/mobile/enrollment-tokens",
            json={"user_id": "android-user-1"},
        )
        assert qr_resp.status_code == 201
        qr_data = qr_resp.json()
        qr_uri = qr_data["qr_uri"]
        prefix = "ozma-enroll://v1/"
        assert qr_uri.startswith(prefix)
        token, ca_fp, endpoint = qr_uri[len(prefix) :].split("/", 2)
        assert token == qr_data["token"]
        assert ca_fp == mgr.ca.fingerprint
        assert endpoint == "https://ctrl.example.com:8443"

        # 2. POST /api/v1/mobile/enroll
        _, csr_pem = _gen_p256_csr_pem(cn="pixel-9-e2e")
        enroll_resp = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": token,
                "wg_public_key": _gen_wg_pubkey(),
                "csr_pem": csr_pem,
                "device_name": "Pixel 9 Pro",
                "platform": "android",
                "key_backing_tier": "strongbox",
            },
        )
        assert enroll_resp.status_code == 201
        enrolled = enroll_resp.json()
        device_id = enrolled["device_id"]
        mesh_ip = enrolled["assigned_ip"]
        cert_pem_v1 = enrolled["mtls_certificate_pem"]
        cert_serial_v1 = enrolled["cert_serial"]
        assert ipaddress.IPv4Address(mesh_ip) in MOBILE_WG_SUBNET
        assert device_id in added_peers

        # 3. GET /api/v1/display/ir + POST /api/v1/display/ir/action
        ir_resp = client.get("/api/v1/display/ir")
        assert ir_resp.status_code == 200
        ir_scene = ir_resp.json()
        assert ir_scene["viewport"]["width"] == 1080
        assert len(ir_scene["nodes"]) >= 1

        ir_act_resp = client.post(
            "/api/v1/display/ir/action",
            json={"node_id": device_id, "action_id": "fleet-refresh"},
        )
        assert ir_act_resp.status_code == 200
        assert ir_act_resp.json()["ok"] is True
        assert ir_act_resp.json()["action_id"] == "fleet-refresh"

        # 4. POST /api/v1/nodes/register-phone
        reg_resp = client.post(
            "/api/v1/nodes/register-phone",
            json={"device_id": device_id, "mesh_ip": mesh_ip, "vendor": "Google"},
        )
        assert reg_resp.status_code == 200
        reg_data = reg_resp.json()
        assert reg_data["ok"] is True
        assert reg_data["node_id"] == device_id
        assert reg_data["mesh_ip"] == mesh_ip

        # 5. POST phone-audio + POST phone-video + GET phone-status
        pcm_bytes = b"\x01\x02" * 320
        audio_resp = client.post(
            f"/api/v1/nodes/{device_id}/phone-audio",
            json={
                "sample_rate_hz": 16000,
                "channels": 1,
                "pcm_base64": base64.b64encode(pcm_bytes).decode("ascii"),
                "seq": 1,
            },
        )
        assert audio_resp.status_code == 200
        assert audio_resp.json()["frames_received"] == 1

        h264_bytes = b"\x00\x00\x00\x01\x67" + b"\xab\xcd" * 32
        video_resp = client.post(
            f"/api/v1/nodes/{device_id}/phone-video",
            json={
                "width": 1920,
                "height": 1080,
                "codec": "h264",
                "frame_base64": base64.b64encode(h264_bytes).decode("ascii"),
                "seq": 1,
            },
        )
        assert video_resp.status_code == 200
        assert video_resp.json()["video_frames_received"] == 1

        status_resp = client.get(f"/api/v1/nodes/{device_id}/phone-status")
        assert status_resp.status_code == 200
        phone_status = status_resp.json()
        assert phone_status["frames_received"] == 1
        assert phone_status["bytes_received"] == len(pcm_bytes)
        assert phone_status["video_frames_received"] == 1
        assert phone_status["video_bytes_received"] == len(h264_bytes)

        # 6. POST /api/v1/agent/approvals + POST /api/v1/approvals/{id}/decide
        enq_resp = client.post(
            "/api/v1/agent/approvals",
            json={
                "agent_name": "ozma-agent-linux",
                "action_summary": "Reboot node for kernel update",
                "workstation": device_id,
            },
        )
        assert enq_resp.status_code == 201
        approval_id = enq_resp.json()["approval"]["id"]

        decide_resp = client.post(
            f"/api/v1/approvals/{approval_id}/decide",
            json={"decision": "approve"},
        )
        assert decide_resp.status_code == 200
        assert decide_resp.json()["approval"]["status"] == "approved"

        # 7. POST /api/v1/mobile/renew (day-15 renewal)
        clock.advance(15 * 86400)
        renew_resp = client.post(
            "/api/v1/mobile/renew",
            headers={
                "X-Client-Cert": base64.b64encode(cert_pem_v1.encode("utf-8")).decode("ascii"),
            },
            json={},
        )
        assert renew_resp.status_code == 200
        renewed = renew_resp.json()
        cert_pem_v2 = renewed["mtls_certificate_pem"]
        assert renewed["cert_serial"] != cert_serial_v1
        assert cert_serial_v1 in mgr.revoked_serials

        # 8. DELETE /api/v1/mobile/devices/{id}
        del_resp = client.delete(f"/api/v1/mobile/devices/{device_id}")
        assert del_resp.status_code == 200
        assert del_resp.json()["revoked"] is True
        assert device_id in removed_peers

        post_revoke_renew = client.post(
            "/api/v1/mobile/renew",
            headers={
                "X-Client-Cert": base64.b64encode(cert_pem_v2.encode("utf-8")).decode("ascii"),
            },
            json={},
        )
        assert post_revoke_renew.status_code == 401
        assert post_revoke_renew.json()["detail"]["code"] == "cert_revoked"


class TestE2ETestControllerHarness:
    def test_create_e2e_app_serves_required_endpoints(self) -> None:
        import importlib.util

        script_path = Path(__file__).resolve().parents[3] / "tests" / "e2e-mobile" / "start_test_controller.py"
        spec = importlib.util.spec_from_file_location("start_test_controller", script_path)
        assert spec is not None and spec.loader is not None
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)

        app = module.create_e2e_app()
        assert app.state.initial_enrollment_token["qr_uri"].startswith("ozma-enroll://v1/")

        client = TestClient(app)

        health_resp = client.get("/healthz")
        assert health_resp.status_code == 200
        assert health_resp.json()["ok"] is True

        nodes_resp = client.get("/api/v1/nodes")
        assert nodes_resp.status_code == 200
        nodes_payload = nodes_resp.json()
        machine_classes = {node["machine_class"] for node in nodes_payload["nodes"]}
        assert "milkv-duo-s" in machine_classes
        assert "raspberry-pi" in machine_classes

        ir_resp = client.get("/api/v1/display/ir")
        assert ir_resp.status_code == 200

        approvals_resp = client.get("/api/v1/agent/approvals/pending")
        assert approvals_resp.status_code == 200
        assert "approvals" in approvals_resp.json()


class TestTwoWayVideoDoorbellIntegration:
    @staticmethod
    def _load_e2e_module() -> object:
        import importlib.util

        script_path = Path(__file__).resolve().parents[3] / "tests" / "e2e-mobile" / "start_test_controller.py"
        spec = importlib.util.spec_from_file_location("start_test_controller", script_path)
        assert spec is not None and spec.loader is not None
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    @staticmethod
    def _index_ir_nodes(scene: dict) -> dict[str, dict]:
        flat = TestDisplayIrEndpoints._collect_nodes(scene["nodes"])
        return {node["id"]: node for node in flat}

    def test_two_way_video_doorbell_and_widget_ui_lifecycle(self) -> None:
        module = self._load_e2e_module()
        app = module.create_e2e_app()
        client = TestClient(app)

        # Verify seeded doorbell-front-01 is exposed and serves the Doorbell Widget UI immediately
        nodes_resp = client.get("/api/v1/nodes")
        assert nodes_resp.status_code == 200
        seeded_ids = {node["id"]: node for node in nodes_resp.json()["nodes"]}
        assert "doorbell-front-01" in seeded_ids
        assert seeded_ids["doorbell-front-01"]["name"] == "Front Doorbell"

        seeded_ir = client.get("/api/v1/nodes/doorbell-front-01/display-ir")
        assert seeded_ir.status_code == 200
        seeded_nodes = self._index_ir_nodes(seeded_ir.json())
        assert "doorbell-widget-card" in seeded_nodes
        assert seeded_nodes["doorbell-status-badge"]["value"] == "Idle"

        # 1. Enroll a phone and register it as a doorbell node
        token = app.state.initial_enrollment_token["token"]
        _, csr_pem = _gen_p256_csr_pem(cn="doorbell-phone-e2e")
        enroll_resp = client.post(
            "/api/v1/mobile/enroll",
            json={
                "token": token,
                "wg_public_key": _gen_wg_pubkey(),
                "csr_pem": csr_pem,
                "device_name": "Front Porch Phone",
                "platform": "android",
                "key_backing_tier": "strongbox",
            },
        )
        assert enroll_resp.status_code == 201
        enrolled = enroll_resp.json()
        node_id = enrolled["device_id"]
        mesh_ip = enrolled["assigned_ip"]

        reg_resp = client.post(
            "/api/v1/nodes/register-phone",
            json={
                "device_id": node_id,
                "mesh_ip": mesh_ip,
                "capabilities": {"camera": True, "microphone": True, "speaker": True, "doorbell": True},
                "vendor": "Google",
            },
        )
        assert reg_resp.status_code == 200
        assert reg_resp.json()["node_id"] == node_id

        # 2. Fetch Display IR and verify widget UI nodes & actions
        ir_resp = client.get(f"/api/v1/nodes/{node_id}/display-ir")
        assert ir_resp.status_code == 200
        ir_nodes = self._index_ir_nodes(ir_resp.json())
        assert "doorbell-widget-card" in ir_nodes
        assert ir_nodes["doorbell-status-badge"]["value"] == "Idle"
        assert ir_nodes["doorbell-talkback-badge"]["value"] == "Off"
        assert ir_nodes["doorbell-lock-badge"]["value"] == "Locked"
        assert ir_nodes["doorbell-uplink-metrics"]["value"] == "video=0 audio=0"
        assert ir_nodes["doorbell-downlink-metrics"]["value"] == "video=0 audio=0"
        for action_id in (
            "doorbell-ring",
            "doorbell-answer",
            "doorbell-talk",
            "doorbell-unlock",
            "doorbell-hangup",
        ):
            assert action_id in ir_nodes
            assert ir_nodes[action_id]["role"] == "button"
            assert ir_nodes[action_id]["interactive"] is True

        # 3. Dispatch doorbell-ring -> verify widget UI reflects Ringing
        ring_resp = client.post(
            "/api/v1/display/ir/action",
            json={"node_id": node_id, "action_id": "doorbell-ring"},
        )
        assert ring_resp.status_code == 200
        assert ring_resp.json()["doorbell_state"]["state"] == "ringing"

        ir_ring = self._index_ir_nodes(client.get(f"/api/v1/nodes/{node_id}/display-ir").json())
        assert ir_ring["doorbell-status-badge"]["value"] == "Ringing"

        # 4. Dispatch doorbell-answer & doorbell-talk -> verify Two-Way Active & talkback
        ans_resp = client.post(
            "/api/v1/display/ir/action",
            json={"node_id": node_id, "action_id": "doorbell-answer"},
        )
        assert ans_resp.status_code == 200
        assert ans_resp.json()["doorbell_state"]["state"] == "active"

        talk_resp = client.post(
            "/api/v1/display/ir/action",
            json={"node_id": node_id, "action_id": "doorbell-talk"},
        )
        assert talk_resp.status_code == 200
        assert talk_resp.json()["doorbell_state"]["talkback_active"] is True

        ir_active = self._index_ir_nodes(client.get(f"/api/v1/nodes/{node_id}/display-ir").json())
        assert ir_active["doorbell-status-badge"]["value"] == "Two-Way Active"
        assert ir_active["doorbell-talkback-badge"]["value"] == "On"

        # 5. Stream phone camera & mic uplink AND operator return video & talkback audio downlink
        up_video_bytes = b"\xff\xd8\xff\xe0" + b"\x11\x22" * 24
        up_audio_bytes = b"\x01\x02" * 160
        dl_video_bytes = b"\xff\xd8\xff\xe0" + b"\x33\x44" * 24
        dl_audio_bytes = b"\x05\x06" * 160

        up_v_resp = client.post(
            f"/api/v1/nodes/{node_id}/phone-video",
            json={
                "width": 1280,
                "height": 720,
                "codec": "jpeg",
                "frame_base64": base64.b64encode(up_video_bytes).decode("ascii"),
                "seq": 1,
            },
        )
        assert up_v_resp.status_code == 200
        assert up_v_resp.json()["video_frames_received"] == 1

        up_a_resp = client.post(
            f"/api/v1/nodes/{node_id}/phone-audio",
            json={
                "sample_rate_hz": 16000,
                "channels": 1,
                "pcm_base64": base64.b64encode(up_audio_bytes).decode("ascii"),
                "seq": 1,
            },
        )
        assert up_a_resp.status_code == 200
        assert up_a_resp.json()["frames_received"] == 1

        dl_v_resp = client.post(
            f"/api/v1/nodes/{node_id}/phone-video-downlink",
            json={
                "width": 640,
                "height": 480,
                "codec": "jpeg",
                "frame_base64": base64.b64encode(dl_video_bytes).decode("ascii"),
                "seq": 10,
            },
        )
        assert dl_v_resp.status_code == 200
        assert dl_v_resp.json()["video_frames_sent"] == 1
        assert dl_v_resp.json()["video_bytes_sent"] == len(dl_video_bytes)

        dl_a_resp = client.post(
            f"/api/v1/nodes/{node_id}/phone-audio-downlink",
            json={
                "sample_rate_hz": 16000,
                "channels": 1,
                "pcm_base64": base64.b64encode(dl_audio_bytes).decode("ascii"),
                "seq": 10,
            },
        )
        assert dl_a_resp.status_code == 200
        assert dl_a_resp.json()["frames_sent"] == 1
        assert dl_a_resp.json()["bytes_sent"] == len(dl_audio_bytes)

        # Verify latest endpoints in both directions
        up_v_latest = client.get(f"/api/v1/nodes/{node_id}/phone-video/latest")
        assert up_v_latest.status_code == 200
        assert up_v_latest.headers["content-type"].startswith("image/jpeg")
        assert up_v_latest.content == up_video_bytes

        dl_v_latest = client.get(f"/api/v1/nodes/{node_id}/phone-video-downlink/latest")
        assert dl_v_latest.status_code == 200
        assert dl_v_latest.headers["content-type"].startswith("image/jpeg")
        assert dl_v_latest.content == dl_video_bytes

        dl_a_latest = client.get(f"/api/v1/nodes/{node_id}/phone-audio-downlink/latest")
        assert dl_a_latest.status_code == 200
        assert dl_a_latest.content == dl_audio_bytes
        assert dl_a_latest.headers["x-sample-rate-hz"] == "16000"
        assert dl_a_latest.headers["x-channels"] == "1"

        # Verify phone-status reflects both uplink and downlink
        status_resp = client.get(f"/api/v1/nodes/{node_id}/phone-status")
        assert status_resp.status_code == 200
        status = status_resp.json()
        assert status["frames_received"] == 1
        assert status["video_frames_received"] == 1
        assert status["audio_downlink_frames"] == 1
        assert status["audio_downlink_bytes"] == len(dl_audio_bytes)
        assert status["video_downlink_frames"] == 1
        assert status["video_downlink_bytes"] == len(dl_video_bytes)
        assert status["doorbell"]["state"] == "active"
        assert status["doorbell"]["talkback_active"] is True

        # Verify Display IR metrics updated
        ir_streamed = self._index_ir_nodes(client.get(f"/api/v1/nodes/{node_id}/display-ir").json())
        assert ir_streamed["doorbell-uplink-metrics"]["value"] == "video=1 audio=1"
        assert ir_streamed["doorbell-downlink-metrics"]["value"] == "video=1 audio=1"

        # 6. Dispatch doorbell-unlock & doorbell-hangup -> verify widget UI returns to Idle
        unlock_resp = client.post(
            "/api/v1/display/ir/action",
            json={"node_id": node_id, "action_id": "doorbell-unlock"},
        )
        assert unlock_resp.status_code == 200
        assert unlock_resp.json()["doorbell_state"]["unlocked"] is True

        ir_unlocked = self._index_ir_nodes(client.get(f"/api/v1/nodes/{node_id}/display-ir").json())
        assert ir_unlocked["doorbell-lock-badge"]["value"] == "Unlocked"

        hangup_resp = client.post(
            "/api/v1/display/ir/action",
            json={"node_id": node_id, "action_id": "doorbell-hangup"},
        )
        assert hangup_resp.status_code == 200
        assert hangup_resp.json()["doorbell_state"]["state"] == "idle"
        assert hangup_resp.json()["doorbell_state"]["talkback_active"] is False
        assert hangup_resp.json()["doorbell_state"]["unlocked"] is False

        ir_idle = self._index_ir_nodes(client.get(f"/api/v1/nodes/{node_id}/display-ir").json())
        assert ir_idle["doorbell-status-badge"]["value"] == "Idle"
        assert ir_idle["doorbell-talkback-badge"]["value"] == "Off"
        assert ir_idle["doorbell-lock-badge"]["value"] == "Locked"

    def test_downlink_validation_404_and_auth(self) -> None:
        clock = FakeClock()
        mgr = MobileEnrollmentManager(now_fn=clock)
        client = TestClient(_make_test_app(mgr, auth_ctx_factory=_admin_ctx))

        assert client.get("/api/v1/nodes/missing-phone/phone-audio-downlink/latest").status_code == 404
        assert client.get("/api/v1/nodes/missing-phone/phone-video-downlink/latest").status_code == 404

        reg = client.post(
            "/api/v1/nodes/register-phone",
            json={"device_id": "doorbell-test", "mesh_ip": "10.202.0.99"},
        )
        assert reg.status_code == 200

        # Empty frame latest returns 404
        assert client.get("/api/v1/nodes/doorbell-test/phone-audio-downlink/latest").status_code == 404
        assert client.get("/api/v1/nodes/doorbell-test/phone-video-downlink/latest").status_code == 404

        # Validation errors
        bad_audio = client.post(
            "/api/v1/nodes/doorbell-test/phone-audio-downlink",
            json={"sample_rate_hz": 123, "channels": 1, "pcm_base64": "AQID"},
        )
        assert bad_audio.status_code == 400
        assert bad_audio.json()["detail"]["code"] == "invalid_sample_rate"

        bad_video = client.post(
            "/api/v1/nodes/doorbell-test/phone-video-downlink",
            json={"width": 640, "height": 480, "codec": "vp9", "frame_base64": "AQID"},
        )
        assert bad_video.status_code == 400
        assert bad_video.json()["detail"]["code"] == "invalid_video_codec"

        unauth = TestClient(_make_test_app(mgr, auth_ctx_factory=None))
        assert unauth.post("/api/v1/nodes/doorbell-test/phone-audio-downlink", json={}).status_code == 401
        assert unauth.get("/api/v1/nodes/doorbell-test/phone-audio-downlink/latest").status_code == 401
        assert unauth.post("/api/v1/nodes/doorbell-test/phone-video-downlink", json={}).status_code == 401
        assert unauth.get("/api/v1/nodes/doorbell-test/phone-video-downlink/latest").status_code == 401



