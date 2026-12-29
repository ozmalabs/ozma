# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Offline A8 checks for one controller scope. No commands, grants or queues."""

from appliance_inventory import ApplianceInventory
from appliance_playback import Route, evaluate


class ApplianceLifecycle:
    def __init__(self, inventory: ApplianceInventory):
        self.inventory = inventory
        self._online = True

    def controller_lost(self, *, now):
        self._online = False
        self._withdraw_all(now)

    def restart(self, *, now):
        # Also discard discoveries during an outage or before an unclean restart.
        self._withdraw_all(now)
        self._online = True

    def _withdraw_all(self, now):
        for device in self.inventory.project(now=now, mode='foreground'):
            self.inventory.withdraw(device.id, device.properties['generation'])

    def revalidate(self, key, generation, provider, operation, *, now, mode):
        """Check the exact binding against current adapter mode and policy at use."""
        if not self._online:
            return False
        for device in self.inventory.project(now=now, mode=mode):
            props = device.properties
            if device.id == key and props['generation'] == generation:
                return any(row['eligible'] and row['provider'] == provider
                           and row['operation'] == operation
                           for row in props['appliance_operations'])
        return False

    def native_playback(self, key, generation, route: Route, *, now, mode, **evidence):
        """Check current A7 evidence for the fixture's native provider only."""
        if route.receiver != 'native-media' or not self.revalidate(
                key, generation, 'native', 'playback', now=now, mode=mode):
            return False
        return evaluate(route, **evidence) == 'matched-tv-local'
