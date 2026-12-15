#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Check Rust-issued identity-services artefacts with the controller's
Python code (used by tests/interop.rs).

Reads a JSON object on stdin:
  controller_dir  path of controller/ (imports auth, transport)
  jwks            the Rust /auth/jwks document
  id_token        an ID token the Rust IdP issued (signed by the mock core)
  set_cookies     Rust Set-Cookie header values
  session_ids     Rust session IDs

Writes a JSON object: per artefact what Python concluded.
"""
from __future__ import annotations

import base64
import json
import re
import sys
from http.cookies import SimpleCookie

sys.dont_write_bytecode = True


def b64u(s: str) -> bytes:
    return base64.urlsafe_b64decode(s + "=" * (-len(s) % 4))


def main() -> int:
    req = json.load(sys.stdin)
    sys.path.insert(0, req["controller_dir"])
    from auth import verify_jwt
    from transport import IdentityKeyPair

    out: dict = {}
    keys = req["jwks"]["keys"]
    pub = b64u(keys[0]["x"])
    tok = req["id_token"]
    h, p, s = tok.split(".")
    out["signature_valid"] = bool(IdentityKeyPair.verify(f"{h}.{p}".encode(), b64u(s), pub))
    out["header"] = json.loads(b64u(h))
    out["claims"] = json.loads(b64u(p))
    # auth.verify_jwt is the controller's API-credential check.
    out["verify_jwt"] = verify_jwt(tok, pub)
    cookies = []
    for v in req["set_cookies"]:
        c = SimpleCookie()
        c.load(v)
        (name, m), = c.items()
        cookies.append({"name": name, "value": m.value, "httponly": bool(m["httponly"]), "secure": bool(m["secure"]),
                        "samesite": m["samesite"], "path": m["path"], "max-age": m["max-age"], "domain": m["domain"]})
    out["cookies"] = cookies
    pattern = re.compile(r"^[A-Za-z0-9_-]{43}$")
    out["session_ids_like_token_urlsafe_32"] = all(pattern.match(x) for x in req["session_ids"])
    json.dump(out, sys.stdout)
    return 0


if __name__ == "__main__":
    sys.exit(main())
