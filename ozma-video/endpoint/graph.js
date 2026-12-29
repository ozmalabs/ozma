// SPDX-License-Identifier: AGPL-3.0-only
import { selectPlacement } from './placement.js';

// Bind an already available representation to a scoped, measured route.
// The caller owns evidence for decode profiles and error bounds.
export function representationJob({stream,epoch,sequence,limits,offers,profiles,commit,optional=false}){
  if(!Array.isArray(offers)||offers.length>32||typeof commit!=='function'||
     !Number.isInteger(limits.maxError)||limits.maxError<0||limits.maxError>255)throw TypeError('representation contract');
  const routes=[];
  for(const offer of offers){
    const {kind,profile,width,height,maxError,base}=offer;
    if(!['avc','hevc','av1','spatial','temporal','progressive','raw','regional'].includes(kind)||offer.compatible===false||
       offer.ready!==true||!Number.isInteger(maxError)||maxError<0||maxError>limits.maxError||
       (kind==='temporal'&&base===null)||typeof offer.prepare!=='function')continue;
    const codec=['avc','hevc','av1'].indexOf(kind)+1;
    if(codec&&(profile?.codec!==codec||(!profile.corrected&&(profile.error??0)>maxError)||
       (base!==null&&!offer.reference)))continue;
    const lease=()=>offer.lease()===true&&(!codec||profiles?.lookup({...profile,width,height})===true);
    routes.push({...offer,lease,commit,compatible:true,exact:maxError===0});
  }
  return {stream,epoch,sequence,limits,optional,routes};
}

// Trusted local adapter. Preparation has no visible side effects. A lease must
// fence the source, grant revision and placement through synchronous commit.
export function batchDispatcher({capacity,reserved={},clock=Date.now}) {
  const keys=['computeUs','bytes','bps','encodes','decodes'];
  const limits={...capacity},held=Object.fromEntries(keys.map(k=>[k,reserved[k]??0]));
  const history=new WeakMap(),busy=new Set(),withdrawn=new WeakSet();
  let closed=false,planning=false;
  const valid=t=>typeof t==='bigint'&&t>=0n&&t<=0xffffffffffffffffn;
  const current=(job,route)=>{
    try {
      const now=clock(),prior=history.get(job.stream);
      return !closed&&!withdrawn.has(job.stream)&&route.resources.observedMs<=now&&now<route.resources.expiresMs&&
        (!prior||job.epoch>prior.epoch||(job.epoch===prior.epoch&&job.sequence>prior.sequence))&&
        (route.base===null||(prior?.epoch===job.epoch&&prior.sequence===route.base&&
          prior.reference===route.reference&&(prior.error===0||route.reference!==undefined)))&&
        route.lease()===true&&route.work.every(op=>typeof op.execute!=='function'||op.lease()===true)&&
        !closed&&!withdrawn.has(job.stream);
    }catch{return false;}
  };
  async function submit(jobs){
    if(closed||planning||!Array.isArray(jobs)||!jobs.length||jobs.length>128)return null;
    const streams=new Set(),charge={};
    let selected;
    planning=true;
    try {
      const input=[];
      for(const job of jobs){
        if(!job.stream||typeof job.stream!=='object'||busy.has(job.stream)||streams.has(job.stream)||
           !valid(job.epoch)||!valid(job.sequence)||!Array.isArray(job.routes)||job.routes.length>32)return null;
        streams.add(job.stream);
        const snapshot={...job,id:input.length};
        snapshot.routes=job.routes.map((r,id)=>({...r,id,resources:{...r.resources},authorized:current(snapshot,r)}));
        input.push(snapshot);
      }
      const plan=planBatch({jobs:input,capacity:limits,reserved:held,nowMs:clock()});
      if(!plan||closed)return null;
      selected=plan.chosen.map(({job,route})=>[input[job],input[job].routes[route]]);
      for(const k of keys){charge[k]=limits[k]-plan.free[k]-held[k];held[k]+=charge[k];}
      for(const [job] of selected)busy.add(job.stream);
    } finally {planning=false;}
    try {
      const shared=new Map();
      const results=await Promise.allSettled(selected.map(async ([job,r])=>{
        if(!current(job,r))return null;
        // Only explicitly interned work may execute once. Consumers get the
        // same immutable value and still commit under their own lease.
        const once=op=>{
          if(!r.work.includes(op)||!current(job,r))throw Error('unreserved work');
          if(!shared.has(op))shared.set(op,Promise.resolve().then(()=>{
            if(closed||op.lease()!==true)throw Error('shared lease expired');
            return op.execute();
          }));
          return shared.get(op);
        };
        const staged=await r.prepare(once);
        if(!current(job,r)||staged==null||r.commit(staged)!==true)return null;
        if(!closed&&!withdrawn.has(job.stream))history.set(job.stream,{epoch:job.epoch,sequence:job.sequence,
          reference:r.reference,error:r.maxError??(r.exact?0:255)});
        return r.kind;
      }));
      return results.map(r=>r.status==='fulfilled'?r.value:null);
    } finally {
      for(const [job] of selected)busy.delete(job.stream);
      for(const k of keys)held[k]-=charge[k];
    }
  }
  return {submit,usage:()=>({...held}),revoke(stream){withdrawn.add(stream);history.delete(stream);},close(){closed=true;}};
}

// One stream per instance. Retry only independent representations if no commit
// occurred. Failed preparations must leave prior decoder state untouched.
export function representationStream({dispatcher,profiles,canView,present,clock=Date.now}){
  const stream={};let closed=false,busy=false;
  const allowed=()=>!closed&&canView()===true&&!closed;
  return {
    async deliver({epoch,sequence,offers,limits}){
      if(closed||busy||!Array.isArray(offers)||offers.length>32)return null;
      busy=true;
      try{
        const expires=clock()+limits.latencyMs;
        let attempted=false;
        for(let pass=0;pass<2;pass++){
          const latencyMs=expires-clock();
          if(!allowed()||latencyMs<0||attempted)return null;
          const routes=offers.filter(o=>!pass||o.base===null&&o.kind==='raw').map(o=>({...o,
            lease:()=>allowed()&&clock()<=expires&&o.lease()===true}));
          const job=representationJob({stream,epoch,sequence,offers:routes,limits:{...limits,latencyMs},profiles,
            commit:value=>{attempted=true;return allowed()&&present(value,epoch,sequence)===true;}});
          const result=await dispatcher.submit([job]);
          if(result?.[0])return result[0];
        }
        return null;
      }finally{busy=false;}
    },
    close(){closed=true;dispatcher.revoke(stream);}
  };
}

// One local scheduling epoch. Shared work is identified by object identity:
// only the trusted session owner can intern an identical, scoped operation.
// Per-link costs stay distinct. Nothing here extends an underlying grant.
export function planBatch({jobs,capacity,reserved={},nowMs}) {
  const keys=['computeUs','bytes','bps','encodes','decodes'];
  const valid=n=>Number.isSafeInteger(n)&&n>=0;
  if(!Array.isArray(jobs)||jobs.length>128||!valid(nowMs))throw RangeError('batch');
  const free={};
  for(const k of keys){
    const n=reserved[k]===undefined?0:reserved[k];
    if(!valid(capacity[k])||!valid(n)||n>capacity[k])return null;
    free[k]=capacity[k]-n;
  }
  const ordered=[...jobs.filter(j=>!j.optional),...jobs.filter(j=>j.optional)];
  let remaining=512;
  // Try preferred routes first, revisiting earlier choices on joint refusal.
  function visit(index,free,paid,chosen){
    if(index===ordered.length)return {chosen,free};
    if(--remaining<0)return null;
    const job=ordered[index];
    if(!Array.isArray(job.routes)||job.routes.length>32)throw RangeError('routes');
    const candidates=[];
    for(const route of job.routes){
      if(route.compatible!==true||route.authorized!==true||!Array.isArray(route.work)||route.work.length>32)continue;
      const cost=Object.fromEntries(keys.map(k=>[k,0]));
      let ok=true;
      for(const op of new Set(route.work)){
        if(paid.has(op))continue;
        if(!op||typeof op!=='object'){ok=false;break;}
        for(const k of keys){
          if(!valid(op[k])||(cost[k]+=op[k])>free[k])ok=false;
        }
      }
      if(ok)candidates.push({...route,bytes:cost.bytes,bps:cost.bps,cost});
    }
    while(candidates.length&&remaining>=0){
      const pick=selectPlacement({candidates,limits:job.limits,nowMs});
      if(!pick)break;
      candidates.splice(candidates.indexOf(pick),1);
      const next={...free},seen=new Set(paid);
      for(const op of pick.work)seen.add(op);
      for(const k of keys)next[k]-=pick.cost[k];
      const result=visit(index+1,next,seen,[...chosen,{job:job.id,route:pick.id}]);
      if(result)return result;
    }
    return job.optional?visit(index+1,free,paid,chosen):null;
  }
  return visit(0,free,new Set(),[]);
}

// Bind placement to existing synchronous dispatchers. Authorization comes from
// the local session owner, never from a remote resource report.
export function executionGraph({ routes, limits, clock = Date.now }) {
  const active = new Map();
  function allowed(route) {
    try { return route.authorized() === true && active.get(route.candidate.id) === route; }
    catch { return false; }
  }
  for (const { candidate, authorized, dispatch } of routes) {
    if (typeof dispatch !== 'function' || typeof authorized !== 'function' ||
        typeof candidate.id !== 'string' || active.has(candidate.id)) throw Error('invalid route');
    active.set(candidate.id, { candidate: structuredClone(candidate), authorized, dispatch });
  }
  return {
    observe(id, resources) {
      const route = active.get(id);
      if (!route || !Number.isFinite(resources?.observedMs) || resources.observedMs > clock() ||
          resources.observedMs <= route.candidate.resources?.observedMs) return false;
      route.candidate.resources = structuredClone(resources);
      return true;
    },
    submit(input) {
      const candidates = [];
      for (const route of active.values()) {
        if (allowed(route)) candidates.push({ ...route.candidate, authorized: true });
      }
      const chosen = selectPlacement({ candidates, limits, nowMs: clock() });
      const route = active.get(chosen?.id);
      if (!route || !allowed(route) || clock() >= chosen.resources.expiresMs) return null;
      return route.dispatch(input) === true ? chosen.id : null;
    },
    revoke(id) { return active.delete(id); },
    close() { active.clear(); }
  };
}
