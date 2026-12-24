"""Isolate parser effects under Bun. This does not time the Claude CLI."""

import argparse
import json
import shutil
import subprocess
import tempfile
from pathlib import Path

import parse

TRIAL = r'''
import {parseFileDiffs as base} from './base/TARGET';
import {parseFileDiffs as ranges} from './ranges/TARGET';
const asked = Array.from({length:32}, (_,i)=>`dir/📁-file${i}.ts`);
const raw = asked.map(path=>`:100644 100644 abcd ef12 M\0${path}\0`).join('')+'\0';
const patches = asked.map(path=>`diff --git a/${path} b/${path}\n@@ -1,1 +1,1 @@\n-old\n+new\n`+' text\n'.repeat(128));
const text = raw + patches.join('');
const cases = ['',':bad','\0','x\0\0',raw, text,raw+patches[0]+patches.join(''),text.replace(' M',' U'),
               text.replace('a/dir','"a/dir'),text.replace('text','te\0xt'),text.replace('b/dir','b/bad')];
for (let i=0;i<text.length;i+=53) cases.push(text.slice(0,i));
for(const [index, sample] of cases.entries()) {
    const a=JSON.stringify([...base(sample,asked)]), b=JSON.stringify([...ranges(sample,asked)]);
    if(a!==b) throw new Error('mismatch at '+index);
}
if(base(text,asked).size!==32) throw new Error('inert input');
let check=0;
const run = fn=>{
    const start=performance.now();
    for(let j=0;j<100;j++) check+=fn(text,asked).size;
    return performance.now()-start;
};
const samples={base:[],ranges:[]};
run(base); run(ranges);
for(let i=0;i<12;i++) {
    for(const key of i%2?['base','ranges']:['ranges','base']) samples[key].push(run(key==='base'?base:ranges));
}
// Separate from the timed loop. API-level materialization counts are proxies;
// JSC decides whether a string slice shares storage with its parent.
function instrument(fn) {
    const methods=[[String.prototype,'split'],[Array.prototype,'join'],[Array.prototype,'slice'],
        [Array.prototype,'flatMap'],[Array.prototype,'filter'],[Array.prototype,'map']];
    const counts={};const originals=[];
    try {
        for (const [obj,name] of methods) {
            const target=obj[name]; originals.push([obj,name,target]);
            counts[name]={calls:0,resultLength:0};
            obj[name]=function(...args){
                const value=Reflect.apply(target,this,args);
                counts[name].calls++; counts[name].resultLength+=value.length; return value;
            };
        }
        fn(text,asked);
    } finally {for(const [obj,name,target] of originals) obj[name]=target;}
    return counts;
}
console.log(JSON.stringify({runtime:Bun.version,cases:cases.length,samples_ms:samples,iterations:100,
    materialization:{base:instrument(base),ranges:instrument(ranges)},
    utf16_units:text.length,lines:text.split('\n').length,paths:asked.length,check}));
'''


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--repo', required=True, type=Path)
    cli.add_argument('--bun', default='bun')
    args = cli.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        hooks = Path('mods/diff/hooks')
        for case in ('base', 'ranges'):
            shutil.copytree(args.repo / hooks, root / case / hooks)
        parse.apply(root / 'ranges')
        script = root / 'trial.ts'
        script.write_text(TRIAL.replace('TARGET', parse.TARGET))
        result = json.loads(subprocess.check_output([args.bun, script], cwd=root, timeout=120))
        Path(__file__).with_name('parse-check.json').write_text(json.dumps(result, indent=2) + '\n')


if __name__ == '__main__':
    main()
