"""One private offer and reply per mutually authenticated TLS connection."""

import hashlib
import hmac
import json
import math
import re
import socket
import socketserver
import ssl
import struct
import time
from collections.abc import Callable


MAX_FRAME = 1 << 20
TIMEOUT = 5.0
_LENGTH = struct.Struct('!I')


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('duplicate JSON key')
        result[key] = value
    return result


def _finite(number):
    value = float(number)
    if not math.isfinite(value):
        raise ValueError('non-finite JSON number')
    return value


def _encode(message: dict) -> bytes:
    if not isinstance(message, dict):
        raise ValueError('expected a JSON object')
    body = json.dumps(message, allow_nan=False, separators=(',', ':')).encode('utf-8')
    if len(body) > MAX_FRAME:
        raise ValueError('pair message too large')
    return _LENGTH.pack(len(body)) + body


def _receive(stream: ssl.SSLSocket) -> dict:
    deadline = time.monotonic() + TIMEOUT

    def read_exact(size):
        data = bytearray()
        while len(data) < size:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError('pair message timed out')
            stream.settimeout(remaining)
            chunk = stream.recv(size - len(data))
            if not chunk:
                raise ConnectionError('incomplete pair message')
            data.extend(chunk)
        return data

    size, = _LENGTH.unpack(read_exact(_LENGTH.size))
    if not 0 < size <= MAX_FRAME:
        raise ValueError('invalid pair message length')
    body = read_exact(size)
    try:
        message = json.loads(body.decode('utf-8'), object_pairs_hook=_unique_object,
                             parse_constant=_finite, parse_float=_finite)
    except (ValueError, RecursionError):
        raise ValueError('invalid pair JSON') from None
    if not isinstance(message, dict):
        raise ValueError('expected a JSON object')
    return message


class Link:
    """Trust the configured CA and require one exact SHA-256 leaf pin (hex)."""

    def __init__(self, ca: str, cert: str, key: str, peer_sha256: str):
        if not re.fullmatch(r'[a-fA-F0-9]{64}', peer_sha256):
            raise ValueError('expected a SHA-256 certificate fingerprint')
        self._pin = bytes.fromhex(peer_sha256)
        with open(cert, encoding='ascii') as pem:
            leaf = pem.read().split('-----END CERTIFICATE-----', 1)[0] + '-----END CERTIFICATE-----'
        self.local_sha256 = hashlib.sha256(ssl.PEM_cert_to_DER_cert(leaf)).hexdigest()
        self._client = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        # The configured leaf pin identifies the peer independently of its IP.
        self._client.check_hostname = False
        self._server = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        for context in (self._client, self._server):
            context.minimum_version = ssl.TLSVersion.TLSv1_3
            context.maximum_version = ssl.TLSVersion.TLSv1_3
            context.verify_mode = ssl.CERT_REQUIRED
            context.load_verify_locations(cafile=ca)
            context.load_cert_chain(cert, key)

    def _verify(self, stream: ssl.SSLSocket) -> None:
        der = stream.getpeercert(binary_form=True)
        if not der or not hmac.compare_digest(hashlib.sha256(der).digest(), self._pin):
            raise ssl.SSLCertVerificationError('unexpected pair certificate')

    def send(self, address: tuple[str, int], message: dict) -> dict:
        frame = _encode(message)
        with socket.create_connection(address, timeout=TIMEOUT) as raw:
            with self._client.wrap_socket(raw) as stream:
                self._verify(stream)
                stream.sendall(frame)
                return _receive(stream)

    def server(self, address: tuple[str, int], handler: Callable[[dict], dict]) -> socketserver.TCPServer:
        link = self

        class Request(socketserver.BaseRequestHandler):
            def handle(self):
                self.request.settimeout(TIMEOUT)
                with link._server.wrap_socket(self.request, server_side=True) as stream:
                    link._verify(stream)
                    reply = handler(_receive(stream))
                    stream.settimeout(TIMEOUT)
                    stream.sendall(_encode(reply))

        class Server(socketserver.TCPServer):
            # A single pinned sender has only one outstanding offer. Bound
            # resource use even when an unauthenticated client stalls TLS.
            allow_reuse_address = True
            def handle_error(self, request, client_address):
                # Close without a reply. Handler exceptions may contain offers.
                pass

        return Server(address, Request)
