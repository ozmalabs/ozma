#!/usr/bin/env python3
"""Fail-closed, no-network execution sandbox for preview CLI processes.

The sandbox combines:

* Linux seccomp-bpf (libseccomp via Python's standard-library ctypes) rejecting
  creation of AF_INET, AF_INET6, AF_PACKET and AF_VSOCK sockets.
* Linux Landlock network rules (ABI >= 4) denying TCP connect/bind while leaving
  AF_UNIX sockets and socketpairs alone. This covers pre-existing TCP sockets.
* If Landlock network rules are unavailable (older kernel), seccomp rejects
  connect and bind outright. That is intentionally fail-closed and may make
  AF_UNIX client connect fail, but it never permits network access.

The filter is installed in the child process before exec and is inherited by
all descendants. If libseccomp is missing, or any filter step fails, execution
must not continue.
"""

from __future__ import annotations

import ctypes
import ctypes.util
import errno
import os
import sys
from typing import Optional

AF_UNIX = 1
AF_INET = 2
AF_INET6 = 10
AF_PACKET = 17
AF_VSOCK = 40
DENIED_SOCKET_DOMAINS = (
    (AF_INET, "AF_INET"),
    (AF_INET6, "AF_INET6"),
    (AF_PACKET, "AF_PACKET"),
    (AF_VSOCK, "AF_VSOCK"),
)

SCMP_ACT_ALLOW = 0x7FFF0000
SCMP_ACT_ERRNO_BASE = 0x00050000
SCMP_CMP_EQ = 4

PR_SET_NO_NEW_PRIVS = 38

# x86-64 Linux syscall numbers (also used by the tests/proof).
SYS_LANDLOCK_CREATE_RULESET = 444
SYS_LANDLOCK_RESTRICT_SELF = 446
LANDLOCK_CREATE_RULESET_VERSION = 1
LANDLOCK_RULE_PATH_BENEATH = 1
LANDLOCK_ACCESS_NET_BIND_TCP = 1 << 0
LANDLOCK_ACCESS_NET_CONNECT_TCP = 1 << 1


class SandboxError(RuntimeError):
    """The no-network sandbox could not be installed."""


class _ScmpArgCmp(ctypes.Structure):
    _fields_ = [
        ("arg", ctypes.c_uint),
        ("op", ctypes.c_int),
        ("datum_a", ctypes.c_uint64),
        ("datum_b", ctypes.c_uint64),
    ]


class _LandlockRulesetAttr(ctypes.Structure):
    # ABI 4/5 ruleset attribute. On newer ABIs the kernel accepts this shorter
    # prefix and treats omitted fields as zero.
    _fields_ = [
        ("handled_access_fs", ctypes.c_uint64),
        ("handled_access_net", ctypes.c_uint64),
    ]


def _scmp_errno(error_number: int) -> int:
    return SCMP_ACT_ERRNO_BASE | (error_number & 0xFFFF)


class LibSeccomp:
    """Small typed wrapper around the libseccomp shared library."""

    def __init__(self, path: Optional[str] = None):
        chosen = path or ctypes.util.find_library("seccomp") or "libseccomp.so.2"
        try:
            self.lib = ctypes.CDLL(chosen, use_errno=True)
        except OSError as exc:
            raise SandboxError(
                f"libseccomp is unavailable ({chosen}): {exc}. Refusing to run unprotected."
            ) from exc
        try:
            self.lib.seccomp_init.argtypes = [ctypes.c_uint32]
            self.lib.seccomp_init.restype = ctypes.c_void_p
            self.lib.seccomp_release.argtypes = [ctypes.c_void_p]
            self.lib.seccomp_release.restype = None
            self.lib.seccomp_syscall_resolve_name.argtypes = [ctypes.c_char_p]
            self.lib.seccomp_syscall_resolve_name.restype = ctypes.c_int
            self.lib.seccomp_rule_add_array.argtypes = [
                ctypes.c_void_p,
                ctypes.c_uint32,
                ctypes.c_int,
                ctypes.c_uint,
                ctypes.POINTER(_ScmpArgCmp),
            ]
            self.lib.seccomp_rule_add_array.restype = ctypes.c_int
            self.lib.seccomp_load.argtypes = [ctypes.c_void_p]
            self.lib.seccomp_load.restype = ctypes.c_int
        except AttributeError as exc:
            raise SandboxError(f"libseccomp lacks required API: {exc}") from exc

    def syscall_nr(self, name: str) -> int:
        number = self.lib.seccomp_syscall_resolve_name(name.encode("ascii"))
        if number < 0:
            raise SandboxError(f"libseccomp cannot resolve syscall {name!r}")
        return int(number)

    def add_rule(
        self,
        context: ctypes.c_void_p,
        action: int,
        syscall: str,
        comparisons: tuple[tuple[int, int, int], ...] = (),
    ) -> None:
        number = self.syscall_nr(syscall)
        array_type = _ScmpArgCmp * len(comparisons)
        array = array_type(
            *(
                _ScmpArgCmp(arg_index, SCMP_CMP_EQ, value, 0)
                for arg_index, _operation, value in comparisons
            )
        )
        pointer = array if comparisons else None
        result = self.lib.seccomp_rule_add_array(
            context, action, number, len(comparisons), pointer
        )
        if result < 0:
            raise SandboxError(
                f"seccomp_rule_add_array({syscall}) failed with {-result}"
            )

    def new_filter(self) -> ctypes.c_void_p:
        context = self.lib.seccomp_init(SCMP_ACT_ALLOW)
        if not context:
            raise SandboxError("seccomp_init failed")
        return context

    def load(self, context: ctypes.c_void_p) -> None:
        result = self.lib.seccomp_load(context)
        if result < 0:
            raise SandboxError(f"seccomp_load failed with {-result}")

    def release(self, context: ctypes.c_void_p) -> None:
        self.lib.seccomp_release(context)


def load_libseccomp(path: Optional[str] = None) -> LibSeccomp:
    return LibSeccomp(path)


def _libc_call(name: str):
    libc = ctypes.CDLL(None, use_errno=True)
    function = getattr(libc, name)
    function.restype = ctypes.c_int
    return libc, function


def _set_no_new_privs() -> None:
    libc, prctl = _libc_call("prctl")
    prctl.argtypes = [
        ctypes.c_int,
        ctypes.c_ulong,
        ctypes.c_ulong,
        ctypes.c_ulong,
        ctypes.c_ulong,
    ]
    if prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0:
        err = ctypes.get_errno()
        raise SandboxError(f"prctl(PR_SET_NO_NEW_PRIVS) failed: {os.strerror(err)}")


def _landlock_abi() -> int:
    libc = ctypes.CDLL(None, use_errno=True)
    libc.syscall.restype = ctypes.c_long
    ctypes.set_errno(0)
    result = libc.syscall(
        ctypes.c_long(SYS_LANDLOCK_CREATE_RULESET),
        ctypes.c_void_p(0),
        ctypes.c_size_t(0),
        ctypes.c_uint32(LANDLOCK_CREATE_RULESET_VERSION),
    )
    if result >= 0:
        return int(result)
    err = ctypes.get_errno()
    if err in (errno.ENOSYS, errno.EOPNOTSUPP, errno.EINVAL):
        return 0
    raise SandboxError(f"Landlock ABI query failed: {os.strerror(err)}")


def _apply_landlock_network() -> bool:
    """Deny TCP connect/bind using Landlock, preserving AF_UNIX sockets.

    Returns False when the kernel lacks Landlock network support so the caller
    can install a stricter seccomp fallback.
    """
    abi = _landlock_abi()
    if abi < 4:
        return False
    libc = ctypes.CDLL(None, use_errno=True)
    libc.syscall.restype = ctypes.c_long
    attributes = _LandlockRulesetAttr(
        handled_access_fs=0,
        handled_access_net=(
            LANDLOCK_ACCESS_NET_BIND_TCP | LANDLOCK_ACCESS_NET_CONNECT_TCP
        ),
    )
    ctypes.set_errno(0)
    ruleset_fd = libc.syscall(
        ctypes.c_long(SYS_LANDLOCK_CREATE_RULESET),
        ctypes.byref(attributes),
        ctypes.c_size_t(ctypes.sizeof(attributes)),
        ctypes.c_uint32(0),
    )
    if ruleset_fd < 0:
        err = ctypes.get_errno()
        raise SandboxError(
            "Landlock network ruleset creation failed "
            f"(ABI {abi}): {os.strerror(err)}"
        )
    try:
        ctypes.set_errno(0)
        result = libc.syscall(
            ctypes.c_long(SYS_LANDLOCK_RESTRICT_SELF),
            ctypes.c_int(ruleset_fd),
            ctypes.c_uint32(0),
        )
        if result != 0:
            err = ctypes.get_errno()
            raise SandboxError(
                f"landlock_restrict_self failed: {os.strerror(err)}"
            )
    finally:
        os.close(ruleset_fd)
    return True


def install_no_network(seccomp_path: Optional[str] = None) -> dict:
    """Install the no-network sandbox on the current process.

    Must be called after fork/before exec. Raises SandboxError on any failure;
    callers must abort without executing the target.
    """
    seccomp = load_libseccomp(seccomp_path)
    _set_no_new_privs()
    landlock_applied = _apply_landlock_network()

    context = seccomp.new_filter()
    try:
        deny_socket = _scmp_errno(errno.EPERM)
        for syscall in ("socket", "socketpair"):
            for domain, _name in DENIED_SOCKET_DOMAINS:
                seccomp.add_rule(
                    context,
                    deny_socket,
                    syscall,
                    ((0, SCMP_CMP_EQ, domain),),
                )

        if not landlock_applied:
            # Older kernels: no Landlock network rules, so reject connect and
            # bind globally. This is fail-closed; AF_UNIX socketpair/IPC still
            # works, although AF_UNIX client connect is also denied.
            seccomp.add_rule(context, _scmp_errno(errno.EPERM), "connect")
            seccomp.add_rule(context, _scmp_errno(errno.EPERM), "bind")

        # io_uring can be used to issue socket operations outside the regular
        # syscall path on newer kernels. Node/libuv do not require it.
        try:
            seccomp.add_rule(context, _scmp_errno(errno.EPERM), "io_uring_setup")
        except SandboxError:
            pass

        seccomp.load(context)
    finally:
        seccomp.release(context)

    return {
        "seccomp": "libseccomp",
        "denied_socket_domains": [name for _domain, name in DENIED_SOCKET_DOMAINS],
        "connect_denied_by": "landlock" if landlock_applied else "seccomp",
        "unix_sockets": "allowed",
    }


def main() -> int:
    print(
        "preview_sandbox is a library; use preview.py sandbox-exec or run.",
        file=sys.stderr,
    )
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
