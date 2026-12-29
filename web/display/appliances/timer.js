// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import { renderDefinition, applyDataUpdate, clearDisplay, pairedPreviewResolver } from '../client.js';
import {
  decodeFrame, encodeFrame, encodeActionInvoke, encodeInteractionEvent,
  TAG_ACTION_INVOKE, TAG_INTERACTION_EVENT,
} from '../protocol.js';

const secure = location.protocol === 'https:';
let source = new URLSearchParams(location.search).get('mode') || 'touch';
let generation = 0;
const screen = document.querySelector('#screen');
const connection = document.querySelector('#connection');
const renew = document.querySelector('#renew');
const diagnostics = document.querySelector('#diagnostics');
let socket, retry, watchdog, definition, revision, sequence, admitted, previews;
const buttons = () => [...screen.querySelectorAll('[role=button]')];
const enabled = () => buttons().filter(b => b.getAttribute('aria-disabled') === 'false');

function disconnect() {
  generation++;
  clearTimeout(retry);
  clearTimeout(watchdog);
  admitted = false;
  definition = null;
  sequence = 0;
  screen.hidden = renew.hidden = true;
  previews?.abort();
  previews = null;
  clearDisplay();
  connection.textContent = 'Disconnected';
  socket?.close();
  socket = null;
}

function recover() {
  disconnect();
  retry = setTimeout(connect, 350);
}

async function connect() {
  disconnect();
  if (document.hidden || !navigator.onLine) return;
  if (secure) {
    const attempt = generation;
    watchdog = setTimeout(recover, 4000);
    try {
      const response = await fetch('/role');
      if (attempt !== generation) return;
      if (response.status === 401) return location.reload();
      if (!response.ok) return recover();
      const {role} = await response.json();
      if (attempt !== generation) return;
      if (!role) return location.reload();
      source = role;
      clearTimeout(watchdog);
    } catch {
      if (attempt === generation) recover();
      return;
    }
  }
  const ws = socket = new WebSocket(`${secure ? 'wss' : 'ws'}://${location.host}/ws`);
  ws.binaryType = 'arraybuffer';
  watchdog = setTimeout(recover, 4000);
  ws.onopen = () => {
    if (ws === socket) ws.send(JSON.stringify({ type: 'register', device_id: source, protocol: 'protobuf',
      method: 'browser-definition', paired_previews: secure && source === 'remote' }));
  };
  ws.onclose = () => { if (ws === socket) recover(); };
  ws.onmessage = ({ data }) => {
    if (socket !== ws || typeof data === 'string') return; // Receipts never drive local state.
    let frame;
    try { frame = decodeFrame(data); } catch { return recover(); }
    if (frame.definition) {
      admitted = false;
      sequence = 0;
      renew.hidden = true;
      previews?.abort();
      previews = null;
      definition = frame.definition;
      if (definition.id !== 'room-timer') {
        if (!secure || source !== 'remote') return recover();
        previews = new AbortController();
        renderDefinition(definition, {resolvePreview:pairedPreviewResolver(definition, previews.signal)});
        screen.hidden = true;
        return;
      }
      renderDefinition(definition);
      screen.hidden = true;
      for (const button of buttons()) {
        const action = definition.definition.actions.find(a => a.id === Number(button.dataset.actionId));
        button.setAttribute('aria-label', action.label);
        button.dataset.action = action.key;
      }
      screen.querySelector('.node-column > .widget:nth-child(2)').setAttribute('role', 'status');
      return;
    }
    const update = frame.dataUpdate;
    if (!definition || update?.definitionVersion !== definition.version || update.sequence !== sequence + 1) {
      return recover();
    }
    clearTimeout(watchdog);
    watchdog = setTimeout(recover, 3000);
    sequence = update.sequence;
    applyDataUpdate(update);
    if (previews) {
      screen.hidden = false;
      connection.textContent = 'View only';
      for (const button of buttons()) button.setAttribute('aria-disabled', 'true');
      return;
    }
    const values = Object.fromEntries(definition.definition.fields.map(field =>
      [field.key, update.values.find(v => v.fieldId === field.id)?.value]));
    revision = values.revision;
    admitted = values.input === true;
    const running = values.status === 'Running';
    for (const b of buttons()) {
      const active = admitted && (b.dataset.action === 'start' ? !running : running);
      b.setAttribute('aria-disabled', String(!active));
      b.tabIndex = active ? 0 : -1;
    }
    screen.hidden = false;
    renew.hidden = admitted || source === 'display';
    connection.textContent = admitted ? 'Connected' : 'View only';
    if (source === 'remote' && document.activeElement !== diagnostics && !enabled().includes(document.activeElement)) {
      (admitted ? enabled()[0] : renew)?.focus();
    }
  };
}

function activate(button) {
  if (!admitted || socket?.readyState !== WebSocket.OPEN || !enabled().includes(button)) return;
  const actionId = Number(button.dataset.actionId);
  const action = {
    actionId, params: { version: definition.version, revision },
    idempotencyKey: crypto.getRandomValues(new BigUint64Array(1))[0] || 1n,
  };
  socket.send(source === 'remote'
    ? encodeFrame(TAG_INTERACTION_EVENT, encodeInteractionEvent({ nodeId: actionId, targetId: definition.id, action }))
    : encodeFrame(TAG_ACTION_INVOKE, encodeActionInvoke(action)));
}

// Capture before the diagnostic adapter's own click/keyboard action handlers.
screen.addEventListener('click', event => {
  event.stopPropagation();
  activate(event.target.closest('[role=button]'));
}, true);
document.addEventListener('keydown', event => {
  const { key } = event;
  if (['Home', 'Escape', 'Backspace', 'BrowserBack', 'GoBack'].includes(key)) return;
  if (['Enter', ' ', 'Select', 'OK'].includes(key)) {
    if (event.target === renew && !event.repeat && ['Enter', ' '].includes(key)) return;
    event.stopPropagation();
    event.preventDefault();
    if (!event.repeat) {
      if (event.target === diagnostics) diagnostics.click();
      else if (event.target === renew) renew.click();
      else activate(event.target);
    }
  } else if (key.startsWith('Arrow')) {
    const items = enabled();
    if (!renew.hidden) items.push(renew);
    if (!diagnostics.hidden) items.push(diagnostics);
    if (!items.length) return;
    event.preventDefault();
    const step = ['ArrowLeft', 'ArrowUp'].includes(key) ? -1 : 1;
    items[(items.indexOf(document.activeElement) + step + items.length) % items.length].focus();
  }
}, true);
renew.onclick = () => { if (!renew.hidden && socket?.readyState === WebSocket.OPEN) socket.send('renew'); };
document.addEventListener('visibilitychange', connect);
window.addEventListener('pagehide', disconnect);
window.addEventListener('pageshow', connect);
window.addEventListener('offline', disconnect);
window.addEventListener('online', connect);
