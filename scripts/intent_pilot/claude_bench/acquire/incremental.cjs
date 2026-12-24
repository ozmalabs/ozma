// Drive the esbuild API in a disposable clone. Compare emitted bytes before
// restoring a changed dependency; never run a modified implementation.
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const {execFileSync} = require('node:child_process');
const {createHash} = require('node:crypto');
const {performance} = require('node:perf_hooks');
const [source, library] = process.argv.slice(2);
const esbuild = require(path.resolve(library));
const hash = bytes => createHash('sha256').update(bytes).digest('hex');
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'module-trial-'));
const contexts = new Map();
const git = (...args) => execFileSync('git', ['-C',root,...args],{encoding:'utf8'}).trim();
const opts = e => ({absWorkingDir:root, entryPoints:[e.entry], bundle:true, write:false,
    platform:'neutral', format:'esm', external:['claude-code'], metafile:true});
async function measure(entries, useCache) {
    const begin = performance.now(), outputs = {};
    for (const e of entries) {
        if(useCache && !contexts.has(e.mod)) contexts.set(e.mod,await esbuild.context(opts(e)));
        const result = useCache ? await contexts.get(e.mod).rebuild() : await esbuild.build(opts(e));
        const input = Object.keys(result.metafile.inputs);
        const graph = new Set(e.files);
        if(input.some(k=>!graph.has(k))) throw Error('graph coverage');
        outputs[e.mod] = hash(result.outputFiles[0].contents);
    }
    return {ms:performance.now()-begin,outputs};
}
async function main() {
    execFileSync('git',['clone','--quiet',path.resolve(source),root]);
    const revision=git('rev-parse','HEAD');
    if(revision!=='c0b4966359f4063b7c3fbf190e8fa3aa31c10c60'||esbuild.version!=='0.25.12') throw Error('version');
    const pins=require('./pins.json');
    const entries=require('./graph/report.json').entries.filter(e=>e.eligible && pins.outputs[e.mod]);
    const leaf='mods/diff/hooks/views/layout/cell-width/first-wide-point/first-wide-point.ts';
    const affected=entries.filter(e=>e.files.includes(leaf));
    if(affected.length!==1||affected[0].mod!=='diff') throw Error('unexpected invalidation');
    const original=fs.readFileSync(path.join(root,leaf),'utf8');
    const cold=await measure(entries,true), trials=[];
    for(let i=0;i<6;i++) {
        fs.writeFileSync(path.join(root,leaf),i%2?original:original.replace('0x0300','0x02ff'));
        const runs={};
        for(const arm of i%2 ? ['incremental','one','all'] : ['all','one','incremental']) {
            runs[arm]=await measure(arm==='all'?entries:affected,arm==='incremental');
        }
        const merged={...cold.outputs,...runs.incremental.outputs};
        if(JSON.stringify(merged)!==JSON.stringify(runs.all.outputs)||merged.diff!==runs.one.outputs.diff||
           (merged.diff===cold.outputs.diff)!==Boolean(i%2)) throw Error('output drift');
        trials.push({all_ms:runs.all.ms,one_ms:runs.one.ms,incremental_ms:runs.incremental.ms,diff:merged.diff});
    }
    if(git('status','--porcelain')) throw Error('restoration failed');
    const evidence={revision,version:esbuild.version,leaf,cold,trials};
    fs.writeFileSync(path.join(__dirname,'incremental.json'),JSON.stringify(evidence,null,2)+'\n');
    console.log(trials);
}
main().finally(async()=>{
    for(const c of contexts.values()) await c.dispose();
    fs.rmSync(root,{recursive:true,force:true});
});
