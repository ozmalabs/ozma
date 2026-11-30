# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Compatibility re-export shim for ozmalib.connect."""

from ozmalib.connect import CONNECT_API_BASE, ConnectionState, NodeConnectClient

__all__ = ["CONNECT_API_BASE", "ConnectionState", "NodeConnectClient"]
