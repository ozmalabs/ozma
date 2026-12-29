# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Local operator controls for the isolated browser timer. No HTTP admin API."""

import argparse
import hashlib
import secrets
import sqlite3
import time

from aiohttp import web
from yarl import URL

COOKIE = "__Host-ozma-timer"
ROLES = ("touch", "remote", "display")


class TimerAccess:
    def __init__(self, path, clock=time.time):
        self.clock = clock
        self.db = sqlite3.connect(path, timeout=1)
        self.db.execute("""CREATE TABLE IF NOT EXISTS timer_access (
            digest BLOB PRIMARY KEY, code TEXT UNIQUE, role TEXT UNIQUE, until REAL NOT NULL
        )""")

    @staticmethod
    def digest(token):
        return hashlib.sha256(token.encode()).digest()

    def pair(self):
        token = secrets.token_urlsafe(32)
        code = secrets.token_hex(5).upper()
        now = self.clock()
        with self.db:
            self.db.execute("DELETE FROM timer_access WHERE until <= ?", (now,))
            if (
                self.db.execute(
                    "SELECT count(*) FROM timer_access WHERE role IS NULL"
                ).fetchone()[0]
                >= 32
            ):
                raise web.HTTPTooManyRequests()
            self.db.execute(
                "INSERT INTO timer_access VALUES (?, ?, NULL, ?)",
                (self.digest(token), code, now + 120),
            )
        return token, code

    def grant(self, code, role, seconds):
        if role not in ROLES or not 1 <= seconds <= 3600:
            raise ValueError("Invalid role or lifetime (1–3600 seconds)")
        now = self.clock()
        with self.db:
            self.db.execute("DELETE FROM timer_access WHERE until <= ?", (now,))
            try:
                changed = self.db.execute(
                    "UPDATE timer_access SET role=?, code=NULL, until=? "
                    "WHERE code=? AND role IS NULL AND until>?",
                    (role, now + seconds, code.strip().upper(), now),
                )
            except sqlite3.IntegrityError as exc:
                raise ValueError("Role already assigned; revoke it first") from exc
            if not changed.rowcount:
                raise ValueError("Unknown or expired pairing request")

    def revoke(self, role):
        with self.db:
            return self.db.execute(
                "DELETE FROM timer_access WHERE role=?", (role,)
            ).rowcount

    def lookup(self, token):
        if not token:
            return None
        row = self.db.execute(
            "SELECT role,code FROM timer_access WHERE digest=? AND until>?",
            (self.digest(token), self.clock()),
        ).fetchone()
        return row


def https_origin(value):
    url = URL(value)
    if (
        url.scheme != "https"
        or not url.host
        or url.user is not None
        or value != str(url.origin())
    ):
        raise ValueError(
            "Expected canonical https://host[:port] without path or credentials"
        )
    return value


def guard(access, origin):
    if access is not None:
        https_origin(origin)
    elif origin is not None:
        raise ValueError("LAN mode requires a grant database")

    @web.middleware
    async def check(request, handler):
        if len(request.headers.getall("Host", [])) != 1:
            raise web.HTTPForbidden()
        actual = f"{request.scheme}://{request.host}"
        if access is None:
            if request.remote != "127.0.0.1" or request.url.host != "127.0.0.1":
                raise web.HTTPForbidden()
        elif not request.secure or actual != origin or request.query_string:
            raise web.HTTPForbidden()
        origins = request.headers.getall("Origin", [])
        if (
            origins or request.path == "/ws" or request.method == "POST"
        ) and origins != [actual]:
            raise web.HTTPForbidden()
        if access is not None:
            row = access.lookup(request.cookies.get(COOKIE))
            if request.path == "/role":
                if not row:
                    raise web.HTTPUnauthorized()
                return web.json_response({"role": row[0], "code": row[1]})
            if request.path == "/pair" and request.method == "POST":
                if row:
                    raise web.HTTPConflict()
                token, code = access.pair()
                response = web.json_response({"code": code})
                response.set_cookie(
                    COOKIE,
                    token,
                    secure=True,
                    httponly=True,
                    samesite="Strict",
                    path="/",
                )
                return response
            if not (row and row[0]) and request.path not in ("/", "/pair.js", "/logo.svg"):
                raise web.HTTPUnauthorized()
        return await handler(request)

    return check


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--grants", required=True)
    parser.add_argument("operation", choices=("grant", "revoke"))
    parser.add_argument("role", choices=ROLES)
    parser.add_argument("--seconds", type=int, default=300)
    args = parser.parse_args()
    access = TimerAccess(args.grants)
    try:
        if args.operation == "grant":
            access.grant(
                input("Code on the intended device: "), args.role, args.seconds
            )
        elif not access.revoke(args.role):
            parser.error("No such assignment")
    except ValueError as exc:
        parser.error(str(exc))
    finally:
        access.db.close()
