// SPDX-License-Identifier: AGPL-3.0-only
import test from 'node:test';
import assert from 'node:assert/strict';
import { encodeOperation, operationReceiver } from './operations.js';

const epoch = (1n << 63n) + 7n;
const seed = {kind:'seed', epoch, base:0n, next:1n, x:0, y:0, width:2, height:1, data:new Uint8Array(8)};
const patch = {...seed, kind:'replace', base:1n, next:2n, x:1, width:1, data:Uint8Array.of(1,2,3,4)};
const wire = changes => encodeOperation({...seed, ...changes});

function setup(canView = () => true) {
  const log = {pictures:[], refresh:0, created:0, freed:0, edits:[]};
  class Reconstruction {
    constructor(w,h) { log.created++; this.width = w; this.height = h; }
    seed(next,data) {
      if (data[0] === 255) throw Error('seed failure');
      this.data = Uint8Array.from(data);
    }
    replace(base,next,x,y,w,h,data) {
      log.edits.push([base,next,x,y,w,h]);
      this.data.set(data, (this.width*y+x)*4);
    }
    residual(...args) {
      const packet = args.pop();
      if (packet[4] === 255) throw Error('bad checksum');
      log.edits.push([...args, ...packet]);
    }
    pixels() { return this.data.slice(); }
    free() { log.freed++; }
  }
  return {...operationReceiver({Reconstruction, width:2, height:1, canView,
    onRefresh:()=>log.refresh++, onPicture:picture=>log.pictures.push(picture)}), log};
}

test('packed seed, offset view, replace and OVD1 are delivered synchronously', () => {
  const {receive,close,log} = setup();
  const packet = wire();
  assert.equal(packet.length, 49);
  assert.equal(Buffer.from(packet).toString('hex'),
    '4f564f31008000000000000007000000000000000000000000000000010000000000020001000000080000000000000000');
  assert.equal(receive(Buffer.concat([Buffer.alloc(3),packet]).subarray(3)), true);
  assert.equal(receive(wire(patch)), true);
  assert.deepEqual(log.pictures[0], {epoch,sequence:1n,pixels:seed.data});
  assert.deepEqual(log.pictures[1], {epoch,sequence:2n,pixels:Uint8Array.of(0,0,0,0,1,2,3,4)});
  const data = new Uint8Array(22);
  data.set([79,86,68,49]);
  const residual = {...patch,kind:'residual',base:2n,next:3n,data};
  assert.equal(receive(wire(residual)), true);
  assert.equal(receive(wire({...residual,base:3n,next:4n,data:new Uint8Array()})), true);
  assert.deepEqual(log.edits, [[1n,2n,1,0,1,1],[2n,3n,1,0,1,1,...data],[3n,4n,1,0,1,1]]);
  close(); close();
  assert.equal(receive(wire({next:5n})), false);
  assert.equal(log.freed, 1);
});

test('gaps request refresh, replay is ignored and only independent seeds migrate epochs', () => {
  const {receive,log,close} = setup();
  assert.equal(receive(wire(patch)), false);
  assert.equal(receive(wire()), true);
  assert.equal(receive(wire()), false);
  assert.equal(receive(wire({...patch,base:3n,next:4n})), false);
  assert.equal(receive(wire({next:8n})), true);
  const newer = epoch + 1n;
  assert.equal(receive(wire({...patch,epoch:newer,base:8n,next:9n})), false);
  assert.equal(receive(wire({epoch:newer,data:new Uint8Array(8).fill(255)})), false);
  assert.equal(log.freed, 1);
  assert.equal(receive(wire({...patch,base:8n,next:9n})), true);
  assert.equal(receive(wire({epoch:newer})), true);
  assert.equal(receive(wire({next:99n})), false);
  assert.equal(receive(wire(patch)), false);
  assert.equal(receive(wire({...patch,epoch:newer})), true);
  assert.deepEqual(log.pictures.map(p=>p.sequence), [1n,8n,9n,1n,2n]);
  assert.equal(log.refresh,4);
  close();
  assert.equal(log.created,3);
  assert.equal(log.freed,3);
});

test('encoder rejects invalid fields before narrowing or allocating a packet', () => {
  for (const invalid of [{epoch:1}, {epoch:-1n}, {next:1n<<64n}, {base:1n}, {x:1},
    {kind:'unknown'}, {width:0}, {height:1.5}, {width:8193}, {width:8192,height:8192},
    {data:[]}, {data:new Uint8Array(7)}, {...patch,next:3n}, {...patch,x:-1},
    {...patch,kind:'residual',data:new Uint8Array(22)},
    {...patch,kind:'residual',data:Uint8Array.of(79,86,68,49,...new Uint8Array(25))}])
    assert.throws(()=>wire(invalid));
});

test('malformed frames, invalid regions and WASM failures never publish', () => {
  const {receive,log} = setup();
  const bad = [null, wire().slice(0,-1), Uint8Array.of(...wire(),0),
    wire({width:1,data:patch.data}),wire({...patch,x:2})];
  for (const offset of [0,4,20,30,34,40]) {
    const bytes = wire();
    bytes[offset] = 255;
    bad.push(bytes);
  }
  for (const bytes of bad) assert.equal(receive(bytes),false);
  assert.equal(log.created,0);
  assert.equal(receive(wire()),true);
  const data = new Uint8Array(22);
  data.set([79,86,68,49,255]);
  assert.equal(receive(wire({...patch,kind:'residual',data})),false);
  assert.equal(log.refresh,bad.length+1);
  assert.equal(log.pictures.length,1);
  assert.equal(receive(wire(patch)),true);
});

test('authorization fails closed before work and before delivery', () => {
  for (const guard of [()=>false, ()=>Promise.resolve(true), ()=>{throw Error();}]) {
    const {receive,log} = setup(guard);
    assert.equal(receive(wire()),false);
    assert.equal(log.created,0);
    assert.equal(log.refresh,0);
  }
  let checks = 0;
  const {receive,log} = setup(()=>++checks !== 2);
  assert.equal(receive(wire()),false);
  assert.equal(receive(wire()),false);
  assert.equal(log.freed,1);
  assert.equal(log.pictures.length,0);
});
