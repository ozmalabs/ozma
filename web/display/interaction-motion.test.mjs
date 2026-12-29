import test from 'node:test';
import assert from 'node:assert/strict';
import { createDisplayMotion, createMotion, interactionFromVibe } from './interaction-motion.js';

test('vibe keywords are exact, normalized, and order independent', () => {
  assert.equal(interactionFromVibe(), null);
  assert.equal(interactionFromVibe([null, 'fluidity', 'unknown']), null);
  const words = [' Fluid ', 'unknown'];
  for (const [keyword, focus, press, reveal, settle] of [
    ['', 160, 120, 200, 220], ['EXPRESSIVE', 180, 130, 260, 280],
    [' Precise ', 110, 90, 140, 150],
  ]) {
    words.push(keyword);
    const expected = { mode: 'fluid', durations: { focus, press, reveal, settle } };
    assert.deepEqual(interactionFromVibe(words), expected);
    assert.deepEqual(interactionFromVibe([...words].reverse()), expected);
  }
  const still = { mode: 'still', durations: { focus: 0, press: 0, reveal: 0, settle: 0 } };
  assert.deepEqual(interactionFromVibe(words, true), still);
  assert.deepEqual(interactionFromVibe(undefined, true), still);
  for (const word of [' Still ', 'REDUCED']) assert.deepEqual(interactionFromVibe([word, ...words]), still);
});

const definition = interaction => ({ meta: { ozma_ir: { interaction } } });

test('display requires a complete valid fluid hint and respects host veto', t => {
  const { listeners } = browser(t);
  const element = target();
  const fluid = interactionFromVibe(['fluid']);
  for (const hint of [undefined, null, {}, { mode: 'fluid' }, { ...fluid, mode: 'still' },
    { ...fluid, mode: 'fast' }, ...[undefined, null, '1', true, -1, 0.5, 301, NaN].map(settle =>
      ({ ...fluid, durations: { ...fluid.durations, settle } }))]) {
    const motion = createDisplayMotion(definition(hint));
    motion.respond(element, 'focus');
    assert.equal(listeners.size, 0);
    motion.dispose();
  }
  const vetoed = createDisplayMotion(definition(fluid), { reducedMotion: true });
  vetoed.respond(element, 'press');
  vetoed.dispose();
  assert.equal(element.animations.length, 0);
});

test('display snapshots bounded timings and follows system changes', t => {
  const { listeners, preference } = browser(t);
  const element = target();
  const durations = { focus: 300, press: 0, reveal: 1, settle: 230 };
  const motion = createDisplayMotion(definition({ mode: 'fluid', durations }));
  durations.press = 999;
  for (const kind of Object.keys(durations)) motion.respond(element, kind);
  assert.deepEqual(element.animations.map(a => a.timing.duration), [300, 1, 230]);
  preference.matches = true;
  listeners.get('change')();
  assert.equal(element.animations.at(-1).cancels, 1);
  motion.respond(element, 'focus');
  assert.equal(element.animations.length, 3);
  motion.dispose();
  assert.equal(listeners.size, 0);
});

function browser(t, legacy = false) {
  const listeners = new Map();
  const add = (type, fn) => listeners.set(type, fn);
  const remove = (type, fn) => {
    if (listeners.get(type) === fn) listeners.delete(type);
  };
  const events = { addEventListener: add, removeEventListener: remove };
  const preference = legacy ? {
    addListener: fn => add('change', fn),
    removeListener: fn => remove('change', fn),
  } : { ...events };
  const page = {
    ...events,
    defaultView: {
      matchMedia(query) {
        assert.equal(query, '(prefers-reduced-motion: reduce)');
        return preference;
      },
      getComputedStyle: element => element.pose ?? element.style,
    },
  };
  const saved = Object.getOwnPropertyDescriptor(globalThis, 'document');
  globalThis.document = page;
  t.after(() => {
    if (saved) Object.defineProperty(globalThis, 'document', saved);
    else delete globalThis.document;
  });
  return { listeners, preference, page };
}

function target() {
  const animations = [];
  return {
    animations,
    style: Object.freeze({
      transform: 'translateX(-50%) rotate(5deg)', translate: '10% 4px',
      scale: '1.2', opacity: '0.9',
    }),
    animate(frames, timing) {
      const animation = { frames, timing, cancels: 0, cancel() { this.cancels++; } };
      animations.push(animation);
      return animation;
    },
  };
}

function stage(t) {
  const {page, listeners, preference} = browser(t);
  let time=0, tick;
  Object.assign(page.defaultView, {
    performance:{now:()=>time}, requestAnimationFrame:fn=>{tick=fn;return 1;},
    cancelAnimationFrame:()=>{tick=undefined;},
  });
  const shells=[];
  page.createElement=()=>({...target(),style:{},setAttribute(){},remove(){this.removed=true;}});
  const dialog=page.body={...target(),ownerDocument:page,prepend:s=>shells.push(s),
    setAttribute(){},removeAttribute(){}};
  const motion=createMotion();
  t.after(()=>motion.dispose());
  const card={left:10,top:15,width:100,height:60};
  const panel={left:310,top:120,width:500,height:400};
  return {motion,shells,dialog,card,panel,listeners,preference,advance(ms){time+=ms;tick?.();}};
}

test('surface reverses after caller cancellation, carries velocity and retargets in viewport space', t=>{
  const {motion,shells,dialog,card,panel,listeners}=stage(t);
  const interrupt=motion.surface(dialog,card,panel);
  const first=shells[0].animations[0];
  first.currentTime=100;
  listeners.get('keydown')({type:'keydown',key:'Escape'});
  interrupt();
  motion.surface(dialog,card,panel,true);
  const reverse=shells[1].animations[0];
  assert.deepEqual(reverse.frames[0],first.frames[16]);
  const x=f=>parseFloat(f.transform.slice(10));
  const speed=a=>i=>(x(a.frames[i+1])-x(a.frames[i]))*32/a.timing.duration;
  assert.ok(Math.abs(speed(first)(16)-speed(reverse)(0))<1e-6);
  assert.ok(speed(reverse)(0)>0 && speed(reverse)(16)<0);
  first.oncancel();
  assert.ok(!shells[1].removed);
  reverse.currentTime=110;
  motion.surface(dialog,card,{...panel,left:410});
  const next=shells[2].animations[0];
  assert.ok(Math.abs(x(next.frames[0])+100-x(reverse.frames[16]))<1e-6);
  assert.equal(next.frames[0].boxShadow,reverse.frames[16].boxShadow);
  assert.equal(x(next.frames.at(-1)),0);
  next.onfinish();
  assert.ok(shells.every(s=>s.removed));
});

test('frame stall settles all effects, recovers and honours live reduced motion',t=>{
  const {motion,shells,dialog,card,panel,listeners,preference,advance}=stage(t);
  const tile=target();
  motion.surface(dialog,card,panel);
  motion.respond(tile,'press');
  advance(100);
  assert.ok(shells[0].removed);
  assert.equal(tile.animations[0].cancels,1);
  motion.surface(dialog,card,panel);
  motion.respond(tile,'press');
  assert.equal(shells.length,1);
  assert.equal(tile.animations.length,1);
  advance(501);
  motion.surface(dialog,card,panel);
  preference.matches=true;
  listeners.get('change')();
  assert.ok(shells[1].removed);
  motion.surface(dialog,card,panel);
  assert.equal(shells.length,2);
});

test('fluid responds synchronously with bounded local effects and returns to CSS', t => {
  browser(t);
  const motion = createMotion();
  const element = target();
  for (const kind of ['focus', 'press', 'reveal', 'settle']) {
    motion.respond(element, kind);
    const animation = element.animations.at(-1);
    assert.ok(animation.frames.some(frame => frame.scale || frame.translate));
    assert.ok(animation.frames.every(frame => !('transform' in frame)));
    assert.deepEqual(animation.frames.at(-1), {});
    assert.ok(animation.timing.duration > 0 && animation.timing.duration <= 300);
    assert.equal(animation.timing.iterations ?? 1, 1);
    assert.equal(animation.timing.fill ?? 'none', 'none');
    animation.onfinish();
  }
  motion.dispose();
  assert.equal(element.animations.length, 4);
  assert.ok(element.animations.every(a => !a.cancels));
});

test('retargets from the visible pose; stale events cannot release a replacement', t => {
  browser(t);
  const motion = createMotion();
  const a = target(), b = target();
  motion.respond(a, 'focus');
  motion.respond(b, 'press');
  a.pose = { ...a.style, scale: '1.213' };
  motion.respond(a, 'press', { duration: 80 });
  const [first, next] = a.animations;
  assert.equal(first.cancels, 1);
  assert.equal(b.animations[0].cancels, 0);
  assert.equal(next.timing.duration, 80);
  assert.equal(next.frames[0].scale, '1.213');
  first.oncancel();
  a.pose.scale = '1.19';
  motion.respond(a, 'settle');
  assert.equal(next.cancels, 1);
  assert.equal(a.animations[2].frames[0].scale, '1.19');
  motion.dispose();
  assert.equal(b.animations[0].cancels, 1);
});

test('reveal adds a short offset and keeps normal content legible', t => {
  browser(t);
  const motion = createMotion();
  for (const [opacity, expected] of [['1', 0.93], ['0.9', 0.85], ['0.5', 0.5], ['0', 0]]) {
    const element = target();
    element.pose = { ...element.style, opacity };
    motion.respond(element, 'reveal');
    const [offset, fade, end] = element.animations[0].frames;
    assert.deepEqual(offset, { offset: 0, translate: '0 6px', composite: 'add' });
    assert.deepEqual(fade, { offset: 0, opacity: expected });
    assert.deepEqual(end, {});
  }
  motion.dispose();
});

test('settle reverses direction with progressively smaller excursions', t => {
  browser(t);
  const motion = createMotion();
  const element = target();
  motion.respond(element, 'settle');
  const frames = element.animations[0].frames.slice(0, -1);
  assert.ok(frames.every(frame => frame.composite === 'add'));
  assert.deepEqual(frames.map(frame => frame.translate), ['0 2px', '0 -0.7px', '0 0.2px']);
  assert.deepEqual(frames.map(frame => frame.scale), ['0.99', '1.004', '0.999']);
  motion.dispose();
});

test('rapid cross-kind changes snapshot all live channels before cancellation', t => {
  browser(t);
  const motion = createMotion();
  const element = target();
  motion.respond(element, 'reveal');
  for (const kind of ['press', 'focus', 'settle', 'reveal', 'reveal']) {
    const previous = element.animations.at(-1);
    const visible = { scale: '1.18', translate: '10% 7px', opacity: '0.875' };
    element.pose = { ...visible };
    previous.cancel = () => Object.assign(element.pose, element.style);
    motion.respond(element, kind);
    assert.equal(element.pose.opacity, element.style.opacity);
    const { frames } = element.animations.at(-1);
    for (const [key, value] of Object.entries(visible)) assert.equal(frames[0][key], value);
    assert.equal(frames[0].composite ?? 'replace', 'replace');
    assert.deepEqual(frames.at(-1), {});
  }
  motion.dispose();
});

test('still modes, reduced motion and unsupported targets need no browser', () => {
  const element = target();
  for (const options of [{ mode: 'baseline' }, { mode: 'still' }, { reducedMotion: true }]) {
    const motion = createMotion(options);
    motion.respond(element, 'press');
    motion.dispose();
  }
  const motion = createMotion();
  motion.respond(null, 'focus');
  motion.respond({}, 'focus');
  motion.respond(element, 'unknown');
  motion.respond(element, 'press', { duration: 0 });
  assert.equal(element.animations.length, 0);
  motion.dispose();
});

for (const legacy of [false, true]) {
  test(`runtime preferences, visibility and disposal (legacy media API: ${legacy})`, t => {
    const { preference, page, listeners } = browser(t, legacy);
    preference.matches = true;
    const motion = createMotion();
    const element = target();
    const press = () => motion.respond(element, 'press');
    press();
    assert.equal(element.animations.length, 0);
    for (const [source, flag, event] of [
      [preference, 'matches', 'change'], [page, 'hidden', 'visibilitychange'],
    ]) {
      source[flag] = false;
      listeners.get(event)();
      press();
      const current = element.animations.at(-1);
      source[flag] = true;
      listeners.get(event)();
      assert.equal(current.cancels, 1);
      press();
      source[flag] = false;
      listeners.get(event)();
      assert.equal(element.animations.at(-1), current);
    }
    press();
    motion.dispose();
    motion.dispose();
    press();
    assert.equal(element.animations.length, 3);
    assert.equal(element.animations[2].cancels, 1);
    assert.equal(listeners.size, 0);
  });
}
