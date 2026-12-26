import {createVidaaCatalog} from '../appliance-catalog.js';
import {enableDpad, mountCatalog} from './mount.js';

const byId = id => document.getElementById(id);
const allowlist = [
  {key: 'gallery', label: 'Gallery', appId: 'sample-gallery'},
  {key: 'radio', label: 'Radio', appId: 'sample-radio'},
];
const rows = [
  {appId: 'sample-gallery', appName: 'Gallery', installed: true},
  {appId: 'sample-radio', appName: 'Radio'},
  {appId: 'sample-hidden', appName: 'Excluded', installed: true},
];
let offline = false;
let removed = false;
let guest = false;
let foreground = null;
let transition;
const listed = () => rows.filter(row => !removed || row.appId !== 'sample-gallery');
const sdk = {
  me: {req(service) {
    return {getData(method, params) {
      if (offline || service !== 'app-service') throw Error('Simulated outage');
      if (method === 'getAppList' && params.sceneCode === 'launcher') return {result: listed()};
      if (method === 'getAppInfo' && params.checkRange === 1) {
        return {result: listed().find(row => row.appId === params.appId) ?? null};
      }
      throw Error('Unsupported request');
    }};
  }},
  apc: {start({appId}) {
    if (offline || !allowlist.some(app => app.appId === appId) || !listed().some(row => row.appId === appId)) return false;
    clearTimeout(transition);
    transition = setTimeout(() => {
      if (listed().some(row => row.appId === appId)) foreground = appId;
      panel.refresh();
    }, 500);
    return true;
  }},
};
function stockHome() {
  clearTimeout(transition);
  foreground = null;
  return true;
}
const panel = mountCatalog(byId('panel'), createVidaaCatalog({
  sdk, allowlist, stockHome, admitted: () => !offline,
  source: {getCurrentAppSource: () => JSON.stringify({appId: foreground})},
}));

function status() {
  byId('share').disabled = offline || guest;
  byId('state').textContent = `${offline ? 'Offline' : 'Online'} · ${guest ? 'Guest: readings blocked' : 'Room audience'} · Read-only temperature`;
  panel.refresh();
}
function toggle(id, change) {
  const button = byId(id);
  button.onclick = () => {
    const pressed = button.getAttribute('aria-pressed') !== 'true';
    button.setAttribute('aria-pressed', String(pressed));
    change(pressed);
    status();
  };
}
toggle('network', value => {
  offline = value;
  if (offline) { clearTimeout(transition); panel.revoke(); }
});
toggle('remove', value => {
  removed = value;
  if (removed && foreground === 'sample-gallery') foreground = null;
});
toggle('audience', value => { guest = value; panel.revoke(); });
byId('share').onclick = () => {
  if (guest || offline) return;
  const expires = Date.now() + 10000;
  for (const scope of ['tv', 'touch']) panel.bind(scope)('21 °C', expires);
};
byId('revoke').onclick = () => panel.revoke();
window.addEventListener('pagehide', () => { panel.revoke(); stockHome(); });
window.addEventListener('pageshow', panel.refresh);
status();
enableDpad(document.querySelector('main'));
