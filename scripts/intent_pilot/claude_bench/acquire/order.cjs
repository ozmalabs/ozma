// Compare observable initialization order before and after bundling. This
// fixture exercises an import cycle, a barrel and a diamond dependency.
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {execFileSync} = require('node:child_process');
const assert = require('node:assert/strict');
const dir = fs.mkdtempSync(path.join(os.tmpdir(),'hook-order-'));
try {
  const files = {
    'state':`export const log = ['state'];`,
    'left':`import {log} from './state.mjs';import {right} from './right.mjs';
      log.push('left'); export function left(){return right()}`,
    'right':`import {log} from './state.mjs';import {left} from './left.mjs';
      log.push('right'); export function right(){return typeof left}`,
    'index':`export {left} from './left.mjs';export {log} from './state.mjs'`,
    'entry':`import {log,left} from './index.mjs'; log.push('entry');
      export function register(on, options, host = {}) {log.push(left());on([...log],options,host)}`,
    'probe':`const m=await import(process.argv[2]);const emit=(...a)=>console.log(JSON.stringify(a));
      m.register(emit,1); m.register(emit,2,{id:3})`,
  };
  for (const [key,src] of Object.entries(files)) fs.writeFileSync(path.join(dir,key+'.mjs'),src);
  const exec = (bin,args) => execFileSync(bin,args,{cwd:dir,encoding:'utf8'});
  const src=exec(path.resolve(process.argv[2]),['entry.mjs','--bundle','--format=esm','--platform=neutral']);
  const body=src.replace(/export \{\n  register\n\};\n$/,'').replace('\nfunction register(', '\nexport function register(');
  fs.writeFileSync(path.join(dir,'built.mjs'),body);
  const a=exec(process.execPath,['probe.mjs','./entry.mjs']);
  assert.equal(a,exec(process.execPath,['probe.mjs','./built.mjs']));
  assert.deepEqual(a.trim().split('\n').map(x=>JSON.parse(x)),[
    [['state','right','left','entry','function'],1,{}],
    [['state','right','left','entry','function','function'],2,{id:3}]
  ]);
  console.log(a);
} finally { fs.rmSync(dir,{recursive:true,force:true}); }
