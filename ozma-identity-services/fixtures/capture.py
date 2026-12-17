#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Capture the identity-services fixtures from the Python controller code.

Follows ozma-mesh-connect/fixtures/capture.py: the FastAPI app is built in
process (AppState, scratch working directory, no managers started apart from
the Vaultwarden manager, no startup events) with auth enabled and a JWT key
generated for this run only, against a copy of the controller sources. It
wires identity-services the way controller/main.py does
(``IdentityProvider(IdPConfig, UserManager, signing_key=jwt_keypair)``,
``VaultwardenManager(VaultwardenConfig, controller_dir)``) and never contacts
a running controller, a social provider or Docker, and never binds 7380.

Three app instances (``scenario`` in each step):
  off    IdP disabled (``idp=None``), Vaultwarden disabled
  http   IdP enabled, issuer ``http://ctrl.example.test``, Google and GitHub
         configured; Vaultwarden enabled with a fake Docker CLI and a fake
         health endpoint
  https  IdP enabled, issuer ``https://ctrl.example.test``

Differences from production wiring, recorded here:
  * ``vaultwarden.asyncio.create_subprocess_exec`` is replaced by a recorder
    that answers ``docker info`` (0), ``docker inspect`` (1: no container),
    ``docker rm`` (0) and ``docker run`` (0, a fixed container ID); the
    health endpoint is a fake on an ephemeral 127.0.0.1 port, which is also
    the configured Vaultwarden port;
  * the users file, the token file and the Vaultwarden data directory are in
    the scratch directory.

Writes, next to this file:
  http.json      ordered steps (HTTP requests, ``idp.validate_session`` on the
                 legacy object, session expiry), each with the answer
  interop.json   this run's JWT key seed (test only), the Python JWKS, a
                 Python controller JWT, Python session IDs and cookies

Run (needs the controller's Python dependencies):

  python3 ozma-identity-services/fixtures/capture.py [--ozma-repo PATH]
  python3 ozma-identity-services/fixtures/capture.py [--ozma-repo PATH] --check
"""
from __future__ import annotations

import argparse
import asyncio
import base64
import hashlib
import json
import os
import shutil
import sys
import tempfile
import threading
import types
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.dont_write_bytecode = True

HERE = Path(__file__).resolve().parent
PRINCIPALS = {"read": ["read"], "write": ["read", "write"], "admin": ["admin"]}
USERS = [
    # username, display name, password, email, role
    ("alice", "Alice Example", "correct horse+1", "alice@example.test", "owner"),
    ("bob", "Bob", "bob-pw", "", "member"),
    ("gus", "Gus Guest", "gus-pw", "gus@example.test", "guest"),
]
ISSUER_HTTP = "http://ctrl.example.test"
ISSUER_HTTPS = "https://ctrl.example.test"
SOCIAL = [
    {"type": "google", "client_id": "google-client", "client_secret": "google-secret"},
    {"type": "github", "client_id": "github-client", "client_secret": "github-secret"},
]
CONTAINER_ID = "c0ffee" + "0" * 58
FORM = "application/x-www-form-urlencoded"

STEPS: list[dict] = []


def http(sid, scenario, method, path, query=None, body=None, ctype=None, principal=None, cookie=None,
         save_cookie=None, bind_state=None, family=""):
    STEPS.append({"kind": "http", "id": sid, "scenario": scenario, "family": family, "method": method,
                  "path": path, "query": query, "body": body, "content_type": ctype, "principal": principal,
                  "cookie": cookie, "save_cookie": save_cookie, "bind_state": bind_state})


def rpc(sid, scenario, session):
    STEPS.append({"kind": "rpc", "id": sid, "scenario": scenario, "family": "rpc",
                  "method": "idp.validate_session", "session": session})


def expire(sid, scenario, session):
    STEPS.append({"kind": "expire", "id": sid, "scenario": scenario, "family": "rpc", "session": session})


def form(**kv):
    return urllib.parse.urlencode(kv)


def multipart(fields: dict, boundary="fixtureBoundary7MA4YWxk") -> tuple[str, str]:
    parts = []
    for k, v in fields.items():
        parts.append(f"--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
    parts.append(f"--{boundary}--\r\n")
    return "".join(parts), f"multipart/form-data; boundary={boundary}"


def build_steps() -> None:
    A = "/auth"
    alice = form(username="alice", password="correct horse+1", redirect_to="/home")
    # ---- IdP disabled
    for p in ("read", None):
        http(f"off-discovery-{p or 'anon'}", "off", "GET", "/.well-known/openid-configuration", principal=p,
             family="discovery")
    http("off-jwks", "off", "GET", f"{A}/jwks", family="off")
    http("off-login-page", "off", "GET", f"{A}/login", family="off")
    http("off-login-post", "off", "POST", f"{A}/login", body=alice, ctype=FORM, family="off")
    http("off-social", "off", "GET", f"{A}/login/google", family="off")
    http("off-callback", "off", "GET", f"{A}/callback/google", query="code=x&state=y", family="off")
    http("off-token", "off", "POST", f"{A}/token", body="grant_type=authorization_code", ctype=FORM, family="off")
    http("off-userinfo-jwt", "off", "GET", f"{A}/userinfo", principal="alice", family="off")
    http("off-logout-jwt", "off", "POST", f"{A}/logout", principal="alice", family="off")
    http("off-vault-status", "off", "GET", "/api/v1/vault/status", principal="read", family="vault")
    http("off-vault-backup-paths", "off", "GET", "/api/v1/vault/backup-paths", principal="read", family="vault")

    # ---- IdP enabled, plain http issuer
    S = "http"
    http("discovery", S, "GET", "/.well-known/openid-configuration", family="discovery")
    http("jwks", S, "GET", f"{A}/jwks", family="jwks")
    http("login-page", S, "GET", f"{A}/login", family="login-page")
    http("login-page-error", S, "GET", f"{A}/login", query="error=Bad+%3Cb%3Ename%3C%2Fb%3E+%27x%27+%22y%22",
         family="login-page")
    for i, target in enumerate(["/dashboard?x=1&y=\"2\"", "//evil.example/x", "https://evil.example/",
                                "javascript:alert(1)", "dashboard", "/a:b", "", "/caf\u00e9 <x>"]):
        http(f"login-page-redirect-{i}", S, "GET", f"{A}/login",
             query=urllib.parse.urlencode({"redirect_to": target}), family="login-page")
    http("login-wrong-password", S, "POST", f"{A}/login",
         body=form(username="alice", password="nope", redirect_to="/x"), ctype=FORM, family="login")
    http("login-unknown-user", S, "POST", f"{A}/login", body=form(username="mallory", password="x"), ctype=FORM,
         family="login")
    http("login-empty-form", S, "POST", f"{A}/login", body="", ctype=FORM, family="login")
    http("login-json-body", S, "POST", f"{A}/login",
         body=json.dumps({"username": "alice", "password": "correct horse+1"}), ctype="application/json",
         family="login")
    http("login-plus-unencoded", S, "POST", f"{A}/login", body="username=alice&password=correct+horse+1",
         ctype=FORM, family="login")
    http("login-semicolon", S, "POST", f"{A}/login", body="username=bob;password=bob-pw", ctype=FORM,
         family="login")
    http("login-alice", S, "POST", f"{A}/login", body=alice, ctype=FORM, save_cookie="alice", family="login")
    http("login-alice-evil-redirect", S, "POST", f"{A}/login",
         body=form(username="alice", password="correct horse+1", redirect_to="//evil.example"), ctype=FORM,
         save_cookie="alice2", family="login")
    http("login-bob", S, "POST", f"{A}/login", body=form(username="bob", password="bob-pw"), ctype=FORM,
         save_cookie="bob", family="login")
    body, ct = multipart({"username": "gus", "password": "gus-pw", "redirect_to": "/g"})
    http("login-multipart", S, "POST", f"{A}/login", body=body, ctype=ct, save_cookie="gus", family="login")
    http("login-duplicate-fields", S, "POST", f"{A}/login",
         body="username=nobody&username=bob&password=bob-pw&redirect_to=/1&redirect_to=/2", ctype=FORM,
         save_cookie="bob2", family="login")
    http("userinfo-alice", S, "GET", f"{A}/userinfo", cookie="alice", family="userinfo")
    http("userinfo-bob", S, "GET", f"{A}/userinfo", cookie="bob", family="userinfo")
    http("userinfo-gus", S, "GET", f"{A}/userinfo", cookie="gus", family="userinfo")
    http("userinfo-bogus-cookie", S, "GET", f"{A}/userinfo", cookie="bogus", family="userinfo")
    http("userinfo-none", S, "GET", f"{A}/userinfo", family="userinfo")
    http("userinfo-jwt", S, "GET", f"{A}/userinfo", principal="alice", family="userinfo")
    http("token", S, "POST", f"{A}/token", body=form(grant_type="authorization_code", code="x"), ctype=FORM,
         family="token")
    http("token-empty", S, "POST", f"{A}/token", family="token")
    http("social-google", S, "GET", f"{A}/login/google", query="redirect_to=/after", bind_state="g1",
         family="social")
    http("social-google-2", S, "GET", f"{A}/login/google", query="redirect_to=//evil.example",
         bind_state="g2", family="social")
    http("social-github", S, "GET", f"{A}/login/github", bind_state="h1", family="social")
    http("social-unknown", S, "GET", f"{A}/login/twitter", family="social")
    http("callback-google", S, "GET", f"{A}/callback/google", query="code=abc&state={g1}", family="social")
    http("callback-google-replay", S, "GET", f"{A}/callback/google", query="code=abc&state={g1}",
         family="social")
    http("callback-wrong-provider", S, "GET", f"{A}/callback/github", query="code=abc&state={g2}",
         family="social")
    http("callback-after-wrong-provider", S, "GET", f"{A}/callback/google", query="code=abc&state={g2}",
         family="social")
    http("callback-no-params", S, "GET", f"{A}/callback/github", family="social")
    http("callback-github", S, "GET", f"{A}/callback/github", query="state={h1}&error=access_denied",
         family="social")
    rpc("rpc-validate-bob", S, "bob")
    rpc("rpc-validate-alice", S, "alice")
    rpc("rpc-validate-unknown", S, "bogus")
    http("logout-alice", S, "POST", f"{A}/logout", cookie="alice", family="logout")
    http("userinfo-after-logout", S, "GET", f"{A}/userinfo", cookie="alice", family="logout")
    rpc("rpc-validate-alice-revoked", S, "alice")
    http("logout-jwt", S, "POST", f"{A}/logout", principal="alice", family="logout")
    http("logout-anonymous", S, "POST", f"{A}/logout", family="logout")
    rpc("rpc-validate-alice2", S, "alice2")
    expire("expire-bob", S, "bob")
    rpc("rpc-validate-bob-expired", S, "bob")
    http("userinfo-bob-expired", S, "GET", f"{A}/userinfo", cookie="bob", family="userinfo")
    # ---- Vaultwarden (enabled, started against the fake Docker)
    V = "/api/v1/vault"
    http("vault-status", S, "GET", f"{V}/status", principal="read", family="vault")
    http("vault-backup-paths", S, "GET", f"{V}/backup-paths", principal="read", family="vault")
    http("vault-oidc", S, "POST", f"{V}/oidc", principal="admin", ctype="application/json",
         body=json.dumps({"client_id": "vault", "client_secret": "s3cret", "issuer_url": ISSUER_HTTP + "/auth"}),
         family="vault")
    http("vault-status-after-oidc", S, "GET", f"{V}/status", principal="read", family="vault")
    http("vault-oidc-missing", S, "POST", f"{V}/oidc", principal="admin", ctype="application/json",
         body=json.dumps({"client_id": "vault"}), family="vault")
    http("vault-oidc-types", S, "POST", f"{V}/oidc", principal="admin", ctype="application/json",
         body=json.dumps({"client_id": 1, "client_secret": None, "issuer_url": ["x"], "extra": True}),
         family="vault")
    http("vault-oidc-bad-json", S, "POST", f"{V}/oidc", principal="admin", ctype="application/json",
         body="{bad", family="vault")
    http("vault-oidc-no-body", S, "POST", f"{V}/oidc", principal="admin", family="vault")
    http("vault-oidc-list", S, "POST", f"{V}/oidc", principal="admin", ctype="application/json", body="[1]",
         family="vault")
    # denied at the edge
    http("denied-vault-status-anon", S, "GET", f"{V}/status", family="denied")
    http("denied-vault-paths-anon", S, "GET", f"{V}/backup-paths", family="denied")
    http("denied-vault-oidc-anon", S, "POST", f"{V}/oidc", ctype="application/json", body="{}", family="denied")
    http("denied-vault-oidc-read", S, "POST", f"{V}/oidc", principal="read", ctype="application/json",
         body=json.dumps({"client_id": "a", "client_secret": "b", "issuer_url": "c"}), family="denied")
    http("denied-vault-oidc-write", S, "POST", f"{V}/oidc", principal="write", ctype="application/json",
         body=json.dumps({"client_id": "a", "client_secret": "b", "issuer_url": "c"}), family="denied")

    # ---- IdP enabled, https issuer
    S = "https"
    http("https-discovery", S, "GET", "/.well-known/openid-configuration", family="discovery")
    http("https-login-alice", S, "POST", f"{A}/login", body=alice, ctype=FORM, save_cookie="h_alice",
         family="login")
    http("https-userinfo", S, "GET", f"{A}/userinfo", cookie="h_alice", family="userinfo")
    http("https-logout", S, "POST", f"{A}/logout", cookie="h_alice", family="logout")


# ---------------------------------------------------------------- fakes

class Health(BaseHTTPRequestHandler):
    hits: list[str] = []

    def do_GET(self):  # noqa: N802
        Health.hits.append(self.path)
        self.send_response(200 if self.path == "/alive" else 404)
        self.send_header("content-type", "application/json")
        self.end_headers()
        self.wfile.write(b'"ok"')

    def log_message(self, *a):
        pass


def fake_server(handler):
    srv = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv


DOCKER: list[list[str]] = []


class FakeProc:
    def __init__(self, rc, out=b""):
        self.returncode = rc
        self._out = out

    async def wait(self):
        return self.returncode

    async def communicate(self):
        return self._out, b""


async def fake_exec(*args, **_kw):
    DOCKER.append(list(args))
    sub = args[1] if len(args) > 1 else ""
    if sub == "inspect":
        return FakeProc(1)
    if sub == "run":
        return FakeProc(0, (CONTAINER_ID + "\n").encode())
    return FakeProc(0)


# ---------------------------------------------------------------- app

def external_vectors() -> dict:
    """ID tokens of an external provider, signed by `cryptography` with
    test-only RS256 and ES256 keys, for the Rust JOSE verifier."""
    from cryptography.hazmat.primitives import hashes
    from cryptography.hazmat.primitives.asymmetric import ec, padding, rsa
    from cryptography.hazmat.primitives.asymmetric.utils import decode_dss_signature

    def b64u(b: bytes) -> str:
        return base64.urlsafe_b64encode(b).rstrip(b"=").decode()

    def i2b(n: int, length: int | None = None) -> bytes:
        length = length or (n.bit_length() + 7) // 8
        return n.to_bytes(length, "big")

    claims = {"iss": "https://idp.example.test", "aud": "cid", "sub": "ext-1", "nonce": "n-1",
              "iat": 1700000000, "exp": 4102444800, "email": "a@example.test", "email_verified": True}
    out = {"claims": claims, "tokens": {}, "jwks": {"keys": []}}
    rk = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    pn = rk.public_key().public_numbers()
    out["jwks"]["keys"].append({"kty": "RSA", "kid": "rsa-1", "use": "sig", "alg": "RS256", "n": b64u(i2b(pn.n)), "e": b64u(i2b(pn.e))})
    ek = ec.generate_private_key(ec.SECP256R1())
    en = ek.public_key().public_numbers()
    out["jwks"]["keys"].append({"kty": "EC", "kid": "ec-1", "use": "sig", "crv": "P-256", "x": b64u(i2b(en.x, 32)), "y": b64u(i2b(en.y, 32))})
    for alg, kid in (("RS256", "rsa-1"), ("ES256", "ec-1")):
        h = b64u(json.dumps({"alg": alg, "kid": kid, "typ": "JWT"}, separators=(",", ":")).encode())
        p = b64u(json.dumps(claims, separators=(",", ":")).encode())
        msg = f"{h}.{p}".encode()
        if alg == "RS256":
            sig = rk.sign(msg, padding.PKCS1v15(), hashes.SHA256())
        else:
            r, s_ = decode_dss_signature(ek.sign(msg, ec.ECDSA(hashes.SHA256())))
            sig = i2b(r, 32) + i2b(s_, 32)
        out["tokens"][alg] = f"{h}.{p}.{b64u(sig)}"
    return out


def inventory_sha256(root: Path) -> str:
    lines = []
    for p in sorted((root / "controller").rglob("*.py")):
        rel = p.relative_to(root).as_posix()
        if "/tests/" in rel or "__pycache__" in rel or "node_modules" in rel:
            continue
        lines.append(f"{rel}\t{hashlib.sha256(p.read_bytes()).hexdigest()}\n")
    return hashlib.sha256("".join(sorted(lines)).encode()).hexdigest()


def build(tmp: Path, copy: Path, scenario: str, keypair, users, health_port: int):
    for p in (str(copy), str(copy / "controller")):
        if p not in sys.path:
            sys.path.insert(0, p)
    import vaultwarden as vw_mod
    from api import build_app
    from auth import AuthConfig
    from idp import IdentityProvider, IdPConfig
    from scenarios import ScenarioManager
    from state import AppState
    from vaultwarden import VaultwardenConfig, VaultwardenManager

    vw_mod.asyncio.create_subprocess_exec = fake_exec
    d = tmp / scenario
    d.mkdir()
    state = AppState(node_token_store_path=d / "node-tokens.json")
    scenarios = ScenarioManager(d / "scenarios.json", state)
    idp = None
    if scenario != "off":
        issuer = ISSUER_HTTPS if scenario == "https" else ISSUER_HTTP
        cfg = IdPConfig.from_dict({"issuer_url": issuer, "social_providers": SOCIAL, "session_ttl_seconds": 3600})
        cfg.enabled = True
        idp = IdentityProvider(config=cfg, user_manager=users, signing_key=keypair)
    vcfg = VaultwardenConfig(enabled=scenario == "http", data_dir=str(d / "vw-data"), port=health_port)
    vault = VaultwardenManager(vcfg, controller_dir=d)
    DOCKER.clear()
    asyncio.run(vault.start())
    docker = [list(c) for c in DOCKER]
    token_file = d / "vaultwarden_admin_token.txt"
    app = build_app(state, scenarios, auth_config=AuthConfig(enabled=True, wireguard_bypass_subnets=[]),
                    user_manager=users, idp=idp, vaultwarden=vault, jwt_keypair=keypair)
    return types.SimpleNamespace(app=app, idp=idp, vault=vault, docker=docker, dir=d,
                                 admin_token=token_file.read_text() if token_file.exists() else None)


def response(resp) -> dict:
    out = {"status": resp.status_code, "content_type": resp.headers.get("content-type")}
    loc = resp.headers.get("location")
    if loc is not None:
        out["location"] = loc
    cookies = resp.headers.get_list("set-cookie")
    if cookies:
        out["set_cookie"] = cookies
    try:
        out["body"] = resp.content.decode("utf-8")
    except UnicodeDecodeError:
        out["body_b64"] = base64.b64encode(resp.content).decode()
    return out


def capture(repo: Path) -> dict[str, str]:
    from fastapi.testclient import TestClient

    manifest = json.loads((HERE / "contract-manifest.json").read_text())["manifest"]
    build_steps()
    previous = Path.cwd()
    with tempfile.TemporaryDirectory(prefix="ozma-identity-services-fixtures-") as tmpdir:
        tmp = Path(tmpdir)
        copy = tmp / "src"

        def only_sources(d, names):
            return [n for n in names if n in ("__pycache__", "tests", "node_modules")
                    or (not (Path(d) / n).is_dir() and not n.endswith(".py"))]
        shutil.copytree(repo / "controller", copy / "controller", ignore=only_sources)
        inv = inventory_sha256(copy)
        os.chdir(tmp)
        try:
            for p in (str(copy), str(copy / "controller")):
                if p not in sys.path:
                    sys.path.insert(0, p)
            from auth import create_jwt, verify_jwt
            from transport import IdentityKeyPair
            from users import UserManager

            seed = os.urandom(32)  # this run only; test key
            keypair = IdentityKeyPair.from_seed(seed)
            users = UserManager(tmp / "users.json")
            ids = {}
            for name, display, pw, email, role in USERS:
                u = users.create_user(name, display, password=pw, email=email, role=role)
                ids[name] = u.id
            health = fake_server(Health)
            apps = {s: build(tmp, copy, s, keypair, users, health.server_address[1]) for s in ("off", "http", "https")}
            tokens = {n: create_jwt(keypair, s, subject=f"fixture-{n}") for n, s in PRINCIPALS.items()}
            tokens["alice"] = create_jwt(keypair, ["read", "write", "admin"], subject=ids["alice"])
            clients = {s: TestClient(a.app, raise_server_exceptions=False) for s, a in apps.items()}
            cookies: dict[str, str] = {"bogus": "bogus-session-id"}
            sessions: dict[str, str] = {"bogus": "bogus-session-id"}
            states: dict[str, str] = {}
            steps = []
            for s in STEPS:
                rec = dict(s)
                app = apps[s["scenario"]]
                if s["kind"] == "rpc":
                    sid = sessions[s["session"]]
                    uid = app.idp.validate_session(sid)
                    rec["result"] = {"valid": uid is not None, "user_id": uid}
                    steps.append(rec)
                    continue
                if s["kind"] == "expire":
                    app.idp._sessions[sessions[s["session"]]].expires_at = 0.0
                    steps.append(rec)
                    continue
                query = s["query"]
                rec["query_template"] = query
                if query:
                    for k, v in states.items():
                        query = query.replace("{" + k + "}", v)
                    rec["query"] = query
                url = s["path"] + (f"?{query}" if query else "")
                headers = {}
                if s["content_type"]:
                    headers["content-type"] = s["content_type"]
                if s["principal"]:
                    headers["Authorization"] = f"Bearer {tokens[s['principal']]}"
                if s["cookie"]:
                    headers["Cookie"] = f"ozma_session={sessions[s['cookie']]}"
                data = s["body"].encode() if s["body"] is not None else None
                # No cookie jar: a step sends exactly the cookie it names.
                clients[s["scenario"]].cookies.clear()
                resp = clients[s["scenario"]].request(s["method"], url, headers=headers, content=data,
                                                      follow_redirects=False)
                rec["response"] = response(resp)
                if s["save_cookie"]:
                    sc = resp.headers.get_list("set-cookie")
                    if sc:
                        value = sc[0].split(";", 1)[0].split("=", 1)[1]
                        sessions[s["save_cookie"]] = value
                        cookies[s["save_cookie"]] = sc[0]
                if s["bind_state"]:
                    loc = resp.headers.get("location", "")
                    q = urllib.parse.parse_qs(urllib.parse.urlsplit(loc).query)
                    states[s["bind_state"]] = q.get("state", [""])[0]
                steps.append(rec)
            # interop material
            jwks = apps["http"].idp.jwks()
            external = external_vectors()
            interop = {
                "jwt_seed_hex": seed.hex(),
                "jwt_public_key_b64": base64.b64encode(keypair.public_key).decode(),
                "jwks": jwks,
                "jwks_text": json.dumps(jwks, separators=(",", ":")),
                "controller_jwt": tokens["alice"],
                "controller_jwt_claims": verify_jwt(tokens["alice"], keypair.public_key),
                "sessions": {k: v for k, v in sessions.items() if k != "bogus"},
                "set_cookies": {k: v for k, v in cookies.items() if k != "bogus"},
                "external": external,
            }
            doc = {
                "source": {
                    "controller_inventory_sha256": inv,
                    "app": "controller/api.py build_app(AppState, ScenarioManager, auth_config=AuthConfig(enabled=True), "
                           "user_manager=UserManager, idp=IdentityProvider(IdPConfig(issuer, Google, GitHub, "
                           "session_ttl 3600), UserManager, jwt_keypair), vaultwarden=VaultwardenManager, jwt_keypair)",
                    "manifest_routes": len(manifest["routes"]),
                    "issuers": {"http": ISSUER_HTTP, "https": ISSUER_HTTPS},
                    "social_providers": SOCIAL,
                    "session_ttl_seconds": 3600,
                },
                "users": [{"id": ids[n], "username": n, "display_name": d, "password": pw, "email": e, "role": r}
                          for n, d, pw, e, r in USERS],
                "principals": {n: {"subject": f"fixture-{n}", "scopes": s} for n, s in PRINCIPALS.items()}
                | {"alice": {"subject": ids["alice"], "scopes": ["read", "write", "admin"]}},
                "vault": {
                    "health_port": health.server_address[1],
                    "docker": apps["http"].docker,
                    "admin_token": apps["http"].admin_token,
                    "data_dir": str(apps["http"].dir / "vw-data"),
                    "controller_dir": str(apps["http"].dir),
                    "health_hits": list(Health.hits),
                },
                "steps": steps,
            }
            health.shutdown()
        finally:
            os.chdir(previous)
    return {"http.json": json.dumps(doc, indent=1, ensure_ascii=False) + "\n",
            "interop.json": json.dumps(interop, indent=1) + "\n"}


def shape(text: str) -> list:
    d = json.loads(text)
    return [(s["id"], s["kind"], s.get("response", {}).get("status")) for s in d.get("steps", [])]


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--ozma-repo", type=Path, default=HERE.parents[1])
    ap.add_argument("--check", action="store_true")
    a = ap.parse_args()
    out = capture(a.ozma_repo.resolve())
    if a.check:
        old = (HERE / "http.json").read_text() if (HERE / "http.json").exists() else "{}"
        if shape(old) != shape(out["http.json"]):
            print("fixtures are stale", file=sys.stderr)
            return 1
        print("fixtures are current")
        return 0
    for name, text in out.items():
        (HERE / name).write_text(text)
        print(f"wrote {name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
