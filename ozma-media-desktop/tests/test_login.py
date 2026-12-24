# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
from __future__ import annotations

import contextlib
import io
import json
import os
from pathlib import Path
import shutil
import ssl
import stat
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from unittest import mock

from tests.support import DESKTOP_ROOT

sys.path.insert(0, str(DESKTOP_ROOT))

from ozma_media_desktop import cli  # noqa: E402
from ozma_media_desktop.login import (  # noqa: E402
    LoginError,
    create_private_token_file,
    ensure_token_destination_available,
    login_and_store,
    login_prompt,
    request_login_token,
    validate_login_origin,
)

TEST_USER = "media-owner"
TEST_PASSWORD = "login-test-password-9f3c"
TEST_TOKEN = "eyJhbGciOiJFZERTQSJ9.login-test-payload.signature"


class _LoginServer:
    def __init__(self, mode: str = "ok", expected_user: str = TEST_USER, expected_password: str = TEST_PASSWORD):
        self.mode = mode
        self.expected_user = expected_user
        self.expected_password = expected_password
        self.received: list[tuple[str, dict | None]] = []
        self.followed_hits = 0
        outer = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, _fmt, *_args):
                pass

            def _respond(self, status: int, body: dict | None = None, headers: dict | None = None):
                raw = b"" if body is None else json.dumps(body).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                for key, value in (headers or {}).items():
                    self.send_header(key, value)
                self.end_headers()
                if raw:
                    self.wfile.write(raw)

            def do_POST(self):
                length = int(self.headers.get("Content-Length", "0") or 0)
                raw = self.rfile.read(length) if length else b""
                try:
                    body = json.loads(raw.decode("utf-8")) if raw else None
                except ValueError:
                    body = None
                outer.received.append((self.path, body if isinstance(body, dict) else None))
                if self.path != "/api/v1/auth/token":
                    self._respond(404, {"detail": "not found"})
                    return
                if outer.mode == "redirect":
                    self._respond(302, None, {"Location": "/followed"})
                    return
                if outer.mode == "unauthorized":
                    self._respond(401, {"detail": "Invalid credentials"})
                    return
                if outer.mode == "slow":
                    import time
                    time.sleep(3.0)
                if (
                    isinstance(body, dict)
                    and body.get("username") == outer.expected_user
                    and body.get("password") == outer.expected_password
                ):
                    self._respond(200, {"token": TEST_TOKEN, "user": {"id": "user-1"}})
                else:
                    self._respond(401, {"detail": "Invalid credentials"})

            def do_GET(self):
                if self.path == "/followed":
                    outer.followed_hits += 1
                    self._respond(200, {"token": "redirected-token"})
                    return
                self._respond(404)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    @property
    def base_url(self) -> str:
        host, port = self.server.server_address[:2]
        return f"http://{host}:{port}"

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_exc):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=3.0)


class LoginSecurityTest(unittest.TestCase):
    def test_loopback_http_allowed_and_remote_http_rejected(self):
        self.assertEqual(validate_login_origin("http://127.0.0.1:17480/"), "http://127.0.0.1:17480")
        self.assertEqual(validate_login_origin("http://localhost:17480"), "http://localhost:17480")
        self.assertEqual(validate_login_origin("http://[::1]:17480"), "http://[::1]:17480")
        self.assertEqual(
            validate_login_origin("https://media.example.test"),
            "https://media.example.test",
        )
        for bad in (
            "http://media.example.test",
            "http://192.168.1.10:17480",
            "https://user:pass@media.example.test",
            "https://media.example.test/prefix",
            "https://media.example.test/?x=1",
            "ftp://127.0.0.1",
            "",
        ):
            with self.subTest(bad=bad):
                with self.assertRaises(LoginError):
                    validate_login_origin(bad)

    def test_login_posts_credentials_and_returns_token(self):
        with _LoginServer() as server:
            token = request_login_token(server.base_url, TEST_USER, TEST_PASSWORD)
            self.assertEqual(token, TEST_TOKEN)
            self.assertEqual(len(server.received), 1)
            path, body = server.received[0]
            self.assertEqual(path, "/api/v1/auth/token")
            self.assertEqual(body, {"username": TEST_USER, "password": TEST_PASSWORD})
            self.assertEqual(server.followed_hits, 0)

    def test_redirect_is_rejected_and_not_followed(self):
        with _LoginServer(mode="redirect") as server:
            with self.assertRaises(LoginError) as ctx:
                request_login_token(server.base_url, TEST_USER, TEST_PASSWORD)
            self.assertIn("redirect", str(ctx.exception))
            self.assertIn("302", str(ctx.exception))
            self.assertEqual(server.followed_hits, 0)
            self.assertEqual(len(server.received), 1)
            self.assertNotIn(TEST_PASSWORD, str(ctx.exception))

    def test_bad_credentials_error_has_no_secret(self):
        with _LoginServer(mode="unauthorized") as server:
            with self.assertRaises(LoginError) as ctx:
                request_login_token(server.base_url, TEST_USER, "wrong-password-value")
            message = str(ctx.exception)
            self.assertIn("401", message)
            self.assertNotIn("wrong-password-value", message)
            self.assertNotIn(TEST_PASSWORD, message)

    def test_https_verification_rejects_self_signed_server(self):
        if not shutil.which("openssl"):
            self.skipTest("openssl is required to create a temporary self-signed certificate")
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-tls-") as tmp:
            tmp_path = Path(tmp)
            cert = tmp_path / "cert.pem"
            key = tmp_path / "key.pem"
            result = subprocess.run(
                [
                    "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
                    "-keyout", str(key), "-out", str(cert), "-days", "1",
                    "-subj", "/CN=127.0.0.1",
                    "-addext", "subjectAltName=IP:127.0.0.1",
                ],
                capture_output=True,
                text=True,
                timeout=30,
            )
            if result.returncode != 0:
                self.skipTest(f"openssl could not create temporary certificate: {result.stderr[-200:]}")
            hits = []

            class Handler(BaseHTTPRequestHandler):
                def log_message(self, _fmt, *_args):
                    pass

                def do_POST(self):
                    hits.append(self.path)
                    body = json.dumps({"token": TEST_TOKEN}).encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)

            server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
            server.daemon_threads = True
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain(str(cert), str(key))
            server.socket = context.wrap_socket(server.socket, server_side=True)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                port = server.server_address[1]
                with self.assertRaises(LoginError) as ctx:
                    request_login_token(f"https://127.0.0.1:{port}", TEST_USER, TEST_PASSWORD, timeout=5.0)
                self.assertIn("login request failed", str(ctx.exception))
                self.assertNotIn(TEST_PASSWORD, str(ctx.exception))
                self.assertEqual(hits, [], "TLS verification must fail before sending credentials")
            finally:
                server.shutdown()
                server.server_close()
                thread.join(timeout=3.0)

    def test_token_file_is_new_mode_0600_and_never_overwritten(self):
        with tempfile.TemporaryDirectory(prefix="ozma-desktop-token-out-") as tmp:
            target = Path(tmp) / "nested" / "media.token"
            old_umask = os.umask(0)
            try:
                path = create_private_token_file(target, TEST_TOKEN)
            finally:
                os.umask(old_umask)
            self.assertEqual(path, target)
            self.assertEqual(path.read_text(encoding="utf-8"), TEST_TOKEN + "\n")
            info = os.lstat(path)
            self.assertTrue(stat.S_ISREG(info.st_mode))
            self.assertEqual(stat.S_IMODE(info.st_mode), 0o600)
            self.assertEqual(stat.S_IMODE(os.lstat(path.parent).st_mode) & 0o077, 0)
            with self.assertRaises(LoginError) as ctx:
                create_private_token_file(target, "second-token")
            self.assertIn("refusing to overwrite", str(ctx.exception))
            self.assertEqual(path.read_text(encoding="utf-8"), TEST_TOKEN + "\n")

            # Existing regular file, directory, and dangling symlink are all refused.
            existing = Path(tmp) / "existing.token"
            existing.write_text("keep-me\n", encoding="utf-8")
            existing.chmod(0o600)
            with self.assertRaises(LoginError):
                create_private_token_file(existing, "new-token")
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep-me\n")
            directory = Path(tmp) / "as-directory"
            directory.mkdir()
            with self.assertRaises(LoginError):
                create_private_token_file(directory, "new-token")
            symlink = Path(tmp) / "link.token"
            missing_target = Path(tmp) / "target.token"
            symlink.symlink_to(missing_target)
            with self.assertRaises(LoginError):
                create_private_token_file(symlink, "new-token")
            self.assertFalse(missing_target.exists(), "symlink target must not be created")
            with self.assertRaises(LoginError):
                create_private_token_file(Path(tmp) / "bad.token", "token\nwith-newline")
            self.assertFalse((Path(tmp) / "bad.token").exists())

    def test_login_and_store_refuses_existing_file_before_contacting_server(self):
        with _LoginServer() as server, tempfile.TemporaryDirectory(prefix="ozma-desktop-login-") as tmp:
            target = Path(tmp) / "media.token"
            target.write_text("original\n", encoding="utf-8")
            target.chmod(0o600)
            with self.assertRaises(LoginError) as ctx:
                login_and_store(server.base_url, TEST_USER, TEST_PASSWORD, target)
            self.assertIn("refusing to overwrite", str(ctx.exception))
            self.assertEqual(server.received, [], "login must not run when token destination exists")
            self.assertEqual(target.read_text(encoding="utf-8"), "original\n")

    def test_login_prompt_uses_getpass_and_cli_prints_no_secrets(self):
        with _LoginServer() as server, tempfile.TemporaryDirectory(prefix="ozma-desktop-login-") as tmp:
            target = Path(tmp) / "media.token"
            reader = mock.Mock(return_value=TEST_PASSWORD)
            summary = login_prompt(server.base_url, TEST_USER, target, password_reader=reader)
            reader.assert_called_once_with("Ozma media password: ")
            self.assertEqual(summary["token_file"], str(target))
            self.assertEqual(summary["mode"], "0600")
            self.assertNotIn(TEST_TOKEN, json.dumps(summary))
            self.assertNotIn(TEST_PASSWORD, json.dumps(summary))

            cli_target = Path(tmp) / "cli.token"
            stdout = io.StringIO()
            stderr = io.StringIO()
            with mock.patch("getpass.getpass", return_value=TEST_PASSWORD) as fake_getpass, \
                 contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                code = cli.main([
                    "--login",
                    "--base-url", server.base_url,
                    "--username", TEST_USER,
                    "--token-out", str(cli_target),
                ])
            self.assertEqual(code, 0, stderr.getvalue())
            fake_getpass.assert_called_once_with("Ozma media password: ")
            written = cli_target.read_text(encoding="utf-8")
            self.assertEqual(written, TEST_TOKEN + "\n")
            self.assertEqual(stat.S_IMODE(os.lstat(cli_target).st_mode), 0o600)
            combined = stdout.getvalue() + stderr.getvalue()
            self.assertIn(str(cli_target), stdout.getvalue())
            self.assertIn("mode 0600", stdout.getvalue())
            self.assertNotIn(TEST_TOKEN, combined)
            self.assertNotIn(TEST_PASSWORD, combined)

            # Existing destination fails before prompting for a password.
            stdout = io.StringIO()
            stderr = io.StringIO()
            with mock.patch("getpass.getpass", return_value=TEST_PASSWORD) as fake_getpass, \
                 contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                code = cli.main([
                    "--login",
                    "--base-url", server.base_url,
                    "--username", TEST_USER,
                    "--token-out", str(cli_target),
                ])
            self.assertEqual(code, 1)
            fake_getpass.assert_not_called()
            self.assertIn("refusing to overwrite", stderr.getvalue())
            self.assertEqual(cli_target.read_text(encoding="utf-8"), TEST_TOKEN + "\n")
            self.assertNotIn(TEST_TOKEN, stdout.getvalue() + stderr.getvalue())
            self.assertNotIn(TEST_PASSWORD, stdout.getvalue() + stderr.getvalue())

    def test_cli_login_requires_token_out_and_base_url(self):
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            code = cli.main(["--login", "--base-url", "http://127.0.0.1:17480"])
        self.assertEqual(code, 2)
        self.assertIn("--token-out", stderr.getvalue())
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            code = cli.main(["--login", "--token-out", "/tmp/does-not-matter"])
        self.assertEqual(code, 2)
        self.assertIn("--base-url", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()
