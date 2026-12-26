import test from 'node:test';
import assert from 'node:assert/strict';
import {createVidaaCatalog, sensorView} from './appliance-catalog.js';

function fixture() {
  const f = {
    rows: [{appId: '11', appName: 'Demo', image: 'https://img.vidaahub.com/test.png'},
      {appId: '22', appName: 'Private'}],
    detail: {appId: '11', url: 'vendor-demo'}, calls: [], current: {sourceName: 'Private'},
    allowed: true,
  };
  const sdk = {
    me: {req(name) {
      assert.equal(name, 'app-service');
      return {getData(method, params) {
        if (f.offline) throw Error('offline');
        if (method === 'getAppList') {
          assert.deepEqual(params, {sceneCode: 'launcher'});
          return {result: f.rows};
        }
        assert.equal(method, 'getAppInfo');
        assert.deepEqual(params, {appId: '11', url: '', checkRange: 1});
        return {result: f.detail};
      }};
    }},
    apc: {start(payload) { f.calls.push(payload); return f.ack; }},
  };
  f.catalog = createVidaaCatalog({sdk, allowlist: [{key: 'demo', label: 'Demo', appId: '11'}],
    source: {getCurrentAppSource: () => JSON.stringify(f.current)}, admitted: () => f.allowed,
    stockHome: () => { f.home = true; return true; }});
  return f;
}

test('only admitted keys reach APC; readback is independent of launch', async () => {
  const f = fixture();
  const {read, launch} = f.catalog;
  assert.deepEqual(read(), {entries: [{key: 'demo', label: 'Demo', present: true,
    installed: null, available: true}], foreground: null});
  assert.equal(await launch('22'), 'denied');
  f.allowed = false;
  assert.equal(await launch('demo'), 'denied');
  f.allowed = true;
  f.ack = true;
  assert.equal(await launch('demo'), 'acknowledged');
  assert.deepEqual(f.calls, [{name: 'Demo', appId: '11', url: 'vendor-demo', storeType: 0,
    startMethod: '52', typeCode: '600002', rateInfo: ''}]);
  assert.equal(read().foreground, null);
  f.ack = undefined;
  assert.equal(await launch('demo'), 'unknown');
  f.current = {sourceName: 'Demo'};
  assert.equal(read().foreground, 'demo');
  f.current = {appId: '22', sourceName: 'Demo'};
  assert.equal(read().foreground, null);
});

test('recheck removal, installation, restriction and outage; Home remains independent', async () => {
  const f = fixture();
  const {read, launch, returnHome} = f.catalog;
  f.rows[0].installed = true;
  assert.equal(read().entries[0].installed, true);
  for (const detail of [null, {appId: '22'}, {appId: '11', installed: false}]) {
    f.detail = detail;
    assert.equal(await launch('demo'), 'unavailable');
  }
  f.detail = true;
  f.rows = [];
  assert.equal(await launch('demo'), 'unavailable');
  assert.equal(read().entries[0].present, false);
  f.offline = true;
  assert.equal(read().entries[0].present, null);
  assert.equal(await launch('demo'), 'unavailable');
  assert.equal(await returnHome(), 'acknowledged');
  assert.ok(f.home);
  assert.deepEqual(f.calls, []);
});

test('prefer local art, degrade broken or untrusted art to monogram', () => {
  const f = fixture();
  const tile = {ownerDocument: {createElement: () => ({})},
    appendChild(el) { this.firstChild = el; }, set textContent(v) { this.firstChild = v; }};
  function icon() {
    f.catalog.read();
    f.catalog.renderIcon('demo', tile);
    return tile.firstChild;
  }
  assert.equal(icon().src, f.rows[0].image);
  f.rows[0].img = 'var/local/storeAppIcon/demo';
  assert.equal(icon().src, 'file:///hisenseUI/var/local/storeAppIcon/demo');
  tile.firstChild.onerror();
  assert.equal(tile.firstChild, 'D');
  f.rows[0].image = 'https://example.invalid/private';
  f.rows[0].img = 'var/local/storeAppIcon/../secret';
  assert.equal(icon(), 'D');
});

test('both displays clear on expiry and audience withdrawal; old binding stays dead', async () => {
  const screens = [{}, {}];
  const views = screens.map(sensorView);
  views.forEach(view => view.update('42', Date.now() + 10));
  assert.ok(screens.every(screen => screen.textContent === '42'));
  await new Promise(resolve => setTimeout(resolve, 25));
  assert.ok(screens.every(screen => screen.textContent === ''));
  for (const view of views) {
    view.update('42', Date.now() + 1000);
    view.dispose();
    view.update('43', Date.now() + 1000);
  }
  assert.ok(screens.every(screen => screen.textContent === ''));
});
