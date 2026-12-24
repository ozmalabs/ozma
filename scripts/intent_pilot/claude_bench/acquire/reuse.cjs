// Compare equivalent file-backed and checksum-addressed loader inputs.
// Relative import resolution stays with esbuild, using each original module path.
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const {execFileSync} = require('node:child_process');
const {createHash} = require('node:crypto');
const {performance} = require('node:perf_hooks');
const [source, library] = process.argv.slice(2);
const esbuild = require(path.resolve(library));
const hash = bytes => createHash('sha256').update(bytes).digest('hex');
const root = path.resolve(source);
const temp = fs.mkdtempSync(path.join(os.tmpdir(),'subpack-'));
const revision=execFileSync('git',['-C',root,'rev-parse','HEAD'],{encoding:'utf8'}).trim();
const graph = require('./graph/report.json');
const pins = require('./pins.json');
const entries = graph.entries.filter(e=>e.eligible && pins.outputs[e.mod]);
const index = new Map(), uses = new Map(), resident = new Map();
let loads=0, hits=0;
const plugin = {name:'verified-source',setup(build){
    build.onLoad({filter:/\.tsx?$/}, args=>{
        loads++;
        const pin = index.get(args.path);
        if(!pin) throw Error('outside reviewed input set');
        let bytes = resident.get(pin);
        if(!bytes){
            bytes=fs.readFileSync(path.join(temp,pin));
            if(hash(bytes)!==pin) throw Error('source pack drift');
            resident.set(pin,bytes);
        } else hits++;
        return {contents:bytes,loader:args.path.endsWith('.tsx')?'tsx':'ts',resolveDir:path.dirname(args.path)};
    });
}};
async function build(e, packed){
    const begin=performance.now();
    const result=await esbuild.build({entryPoints:[e.entry],absWorkingDir:root,bundle:true,write:false,
        format:'esm',platform:'neutral',external:['claude-code'],logLevel:'silent',plugins:packed?[plugin]:[]});
    const src=result.outputFiles[0].text;
    const code=src.replace(/export \{\n  register\n\};\n$/,'').replace('\nfunction register(', '\nexport function register(');
    if(hash(code)!==pins.outputs[e.mod]) throw Error('output drift: '+e.mod);
    return performance.now()-begin;
}
async function main(){
    if(revision!=='c0b4966359f4063b7c3fbf190e8fa3aa31c10c60'||esbuild.version!=='0.25.12') throw Error('version');
    let total=0,stored=0;
    const begin=performance.now();
    for(const e of entries) for(const f of e.files){
        if(!f.startsWith('mods/'+e.mod+'/hooks/')||f.includes('..'))throw Error('unexpected path');
        const abs=path.join(root,f), bytes=fs.readFileSync(abs), pin=hash(bytes);
        total+=bytes.length;
        if(!uses.has(pin)){
            fs.writeFileSync(path.join(temp,pin),bytes,{flag:'wx'});stored+=bytes.length;uses.set(pin,new Set());
        }
        uses.get(pin).add(e.mod);
        index.set(abs,pin);
    }
    const report={revision,pack_ms:performance.now()-begin,paths:index.size,unique:uses.size,
        across_mods:[...uses.values()].filter(v=>v.size>1).length,total,stored,runs:[]};
    for(let trial=0;trial<4;trial++){
        const row={};
        for(const mode of trial%2?['pack','direct']:['direct','pack']){
            loads=hits=0;
            const start=performance.now();
            for(const e of entries) await build(e,mode==='pack');
            row[mode]={ms:performance.now()-start,loads,hits};
        }
        report.runs.push(row);
    }
    resident.clear();
    const e=entries[0];
    fs.writeFileSync(path.join(temp,index.get(path.join(root,e.entry))),'changed');
    try {await build(e,true);}catch(error){if(!String(error).includes('source pack drift'))throw error;report.drift_rejected=true;}
    if(!report.drift_rejected)throw Error('drift accepted');
    fs.writeFileSync(path.join(__dirname,'reuse.json'),JSON.stringify(report,null,2)+'\n');
    console.log(report);
}
main().finally(()=>fs.rmSync(temp,{recursive:true,force:true}));
