// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
// Keep the link usable even when the browser cannot load the timer module.
if (location.protocol === 'https:') document.getElementById('diagnostics').hidden = false;
