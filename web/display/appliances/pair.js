// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
const button = document.querySelector('button');
const code = document.querySelector('output');
const status = document.querySelector('p');

async function check(pair = false) {
  button.disabled = true;
  try {
    const response = await fetch(pair ? '/pair' : '/role', { method: pair ? 'POST' : 'GET' });
    if (response.status === 401) {
      code.textContent = '';
      status.textContent = 'Ask the operator to approve this device.';
      button.disabled = false;
      button.focus();
      return;
    }
    if (!response.ok) throw new Error();
    const state = await response.json();
    if (state.role) return location.reload();
    code.textContent = state.code;
    status.textContent = 'Have the operator verify this code within two minutes.';
  } catch {
    status.textContent = 'Pairing unavailable. Retrying…';
  }
  setTimeout(check, 1500);
}
button.onclick = () => check(true);
check();
