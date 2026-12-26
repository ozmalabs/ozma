import test from 'node:test';
import assert from 'node:assert/strict';
import {bindPushToTalk} from './appliance-voice.js';

const fire = (target, type, fields = {}) => target.dispatchEvent(Object.assign(new Event(type), fields));
const speech = {speech: true}; // synthetic VAD events only
function fixture() {
  const button = Object.assign(new EventTarget(), {
    setPointerCapture(id) { this.pointer = id; },
    setAttribute(name, value) { this[name] = value; },
  });
  const status = {}, sent = [], sessions = [], clock = {now: () => now};
  let now = 0;
  const timers = {
    setTimeout(fn, delay) { this.fn = fn; this.delay = delay; return 1; },
    clearTimeout() { this.fn = null; },
  };
  const route = {sourceId: 'remote', speakerId: 'tv', echoReference: 'tv-mix'};
  const policy = {...route, playing: true, muted: false, granted: true, consent: true,
    expiresAt: 500, focused: true};
  const source = Object.assign(new EventTarget(), {
    id: 'remote', connected: true, muted: false,
    start(selected, frame) {
      const session = {selected, frame, closed: 0};
      sessions.push(session);
      return () => { session.closed++; frame(speech); };
    },
  });
  const windowTarget = new EventTarget(), documentTarget = new EventTarget();
  const adapter = bindPushToTalk({button, status, source, route, policy: () => policy,
    send: (event, selected) => sent.push({event, selected}), timeoutMs: 100,
    clock, timers, windowTarget, documentTarget});
  return {adapter, button, status, source, policy, route, sent, sessions, timers, windowTarget,
    documentTarget, advance: ms => { now += ms; },
    press: () => fire(button, 'pointerdown', {button: 0, pointerId: 7}),
    release: () => fire(button, 'pointerup', {pointerId: 7})};
}

for (const [reason, interrupt] of Object.entries({
  release: f => f.release(),
  disconnect: f => { f.source.connected = false; fire(f.source, 'change'); },
  hardwareMute: f => { f.source.muted = true; fire(f.source, 'change'); },
  mute: f => { f.policy.muted = true; f.adapter.policyChanged(); },
  revoke: f => { f.policy.granted = false; f.adapter.policyChanged(); },
  consent: f => { f.policy.consent = false; f.adapter.policyChanged(); },
  focus: f => fire(f.windowTarget, 'blur'),
  hidden: f => { f.documentTarget.hidden = true; fire(f.documentTarget, 'visibilitychange'); },
  timeout: f => { f.advance(100); f.timers.fn(); },
  delayedTimer: f => { f.advance(101); f.sessions[0].frame(speech); },
  overlap: f => f.sessions[0].frame({...speech, overlap: true}),
  lostEcho: f => { f.policy.echoReference = null; f.sessions[0].frame(speech); },
  lostPointer: f => fire(f.button, 'lostpointercapture', {pointerId: 7}),
  dispose: f => f.adapter.dispose(),
})) test(`capture gate: ${reason}`, () => {
  const f = fixture();
  f.press();
  assert.equal(f.button['aria-pressed'], 'true');
  assert.match(f.status.textContent, /Listening: remote/);
  const session = f.sessions[0];
  assert.deepEqual(session.selected, f.route);
  session.frame({speech: false});
  session.frame(speech);
  interrupt(f);
  session.frame(speech);
  assert.equal(session.closed, 1);
  assert.equal(f.button['aria-pressed'], 'false');
  assert.match(f.status.textContent, /Capture off/);
  assert.deepEqual(f.sent, [{event: speech, selected: f.route}]);
  assert.equal(f.timers.fn, null);
});

test('button navigation survives denied capture, no fallback or automatic reopening', () => {
  const f = fixture();
  let navigated = false;
  f.button.addEventListener('keydown', e => { if (e.key === 'ArrowDown') navigated = true; });
  f.source.muted = true;
  f.press();
  fire(f.button, 'keydown', {key: 'ArrowDown'});
  assert.ok(navigated);
  f.source.muted = false;
  f.policy.sourceId = 'satellite';
  f.press();
  f.policy.sourceId = 'remote';
  f.policy.consent = false;
  f.press();
  f.policy.consent = true;
  f.adapter.policyChanged();
  assert.equal(f.sessions.length, 0);
});

test('shortened lease moves stop deadline forward; renewal cannot extend a press', () => {
  const f = fixture();
  f.press();
  f.advance(10);
  f.policy.expiresAt = 30;
  f.adapter.policyChanged();
  assert.equal(f.timers.delay, 20);
  f.policy.expiresAt = 500;
  f.adapter.policyChanged();
  assert.equal(f.timers.delay, 20);
  f.advance(20);
  f.timers.fn();
  assert.equal(f.sessions[0].closed, 1);
});

test('held remote key, grant deadline and stale callbacks across presses', () => {
  const f = fixture();
  f.policy.expiresAt = 50;
  fire(f.button, 'keydown', {key: 'Enter'});
  fire(f.button, 'keydown', {key: 'Enter', repeat: true});
  assert.equal(f.timers.delay, 50);
  const stale = f.timers.fn;
  fire(f.button, 'keyup', {key: 'Enter'});
  f.press();
  stale();
  f.sessions[0].frame(speech);
  f.sessions[1].frame(speech);
  f.advance(50);
  f.sessions[1].frame(speech);
  assert.equal(f.sent.length, 1);
  assert.deepEqual(f.sessions.map(s => s.closed), [1, 1]);
});
