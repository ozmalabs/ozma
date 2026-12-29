// SPDX-License-Identifier: AGPL-3.0-only
import {regionalRecording} from './recording.js';

// One authenticated mirror per id. The host supplies a live synchronous grant
// check and calls withdraw on revocation, including while idle. close preserves
// the archive; reopen is for playback only. expiresAt is Unix milliseconds.
const key=(id,n)=>[id,n.toString().padStart(20,'0')];
const range=(id,first=0n,last=(1n<<64n)-1n)=>IDBKeyRange.bound(key(id,first),key(id,last));

function connect(){
  return new Promise((resolve,reject)=>{
    const request=indexedDB.open('ozma-regional-recordings',1);
    request.onupgradeneeded=()=>{
      request.result.createObjectStore('archives').createIndex('expiry','expiresAt');
      request.result.createObjectStore('records');
    };
    request.onerror=()=>reject(request.error);
    request.onsuccess=()=>resolve(request.result);
  });
}

// Keep the manifest and all changes to its wire records in one transaction.
function transaction(db,mode,run){
  return new Promise((resolve,reject)=>{
    const tx=db.transaction(['archives','records'],mode);
    let result,error;
    tx.oncomplete=()=>resolve(result);
    tx.onabort=()=>reject(error||tx.error||Error('archive aborted'));
    const guard=fn=>event=>{
      try {result=fn(event?.target.result);}
      catch(e){error=e;tx.abort();}
    };
    guard(()=>run(tx.objectStore('archives'),tx.objectStore('records'),guard))();
  });
}

export async function durableRecording(options){
  const {id,scope,canView,reopen=false,expiresAt,width,height,tile,epoch,revision,
    maxBytes=64*1024*1024,maxFrames=600}=options;
  if(typeof id!=='string'||!id.trim()||typeof canView!=='function'||
     ((!reopen||expiresAt!==undefined)&&!Number.isSafeInteger(expiresAt))||
     (!reopen&&expiresAt<=Date.now()))throw TypeError('archive grant');
  const config={...options,canView:allowed};
  const capture=regionalRecording(config);
  const binding={scope,width,height,tile,epoch,revision};
  const db=await connect();
  let manifest,closed=false,timer,writing,removal,failure,player,dirty=false;
  const pending=new Map();
  function granted(){
    try {return canView(scope)===true;} catch {return false;}
  }
  function erase(headers,records,name){
    headers.delete(name);records.delete(range(name));
  }
  try {
    // Closed pages cannot run timers. Sweep expired grants on the next open.
    await transaction(db,'readwrite',(headers,records,guard)=>{
      headers.index('expiry').openKeyCursor(IDBKeyRange.upperBound(Date.now())).onsuccess=guard(cursor=>{
        if(cursor){erase(headers,records,cursor.primaryKey);cursor.continue();}
      });
    });
    manifest=await transaction(db,'readwrite',(headers,records,guard)=>{
      headers.get(id).onsuccess=guard(stored=>{
        if(!reopen){
          if(stored||!granted())throw Error('archive exists or denied');
          const fresh={...binding,expiresAt,token:crypto.randomUUID(),info:{closed:false,bytes:0,frames:0,anchors:[]}};
          headers.add(fresh,id);return fresh;
        }
        if(!stored||Object.keys(binding).some(k=>binding[k]!==stored[k]))throw Error('archive unavailable');
        if(expiresAt<stored.expiresAt){stored.expiresAt=expiresAt;headers.put(stored,id);}
        if(!granted()||Date.now()>=stored.expiresAt){erase(headers,records,id);return;}
        if(stored.info.bytes>maxBytes||stored.info.frames>maxFrames)throw RangeError('archive bounds');
        return stored;
      });
    });
    if(!manifest)throw Error('archive withdrawn');
  } catch(e){db.close();throw e;}

  function stop(){
    closed=true;clearTimeout(timer);pending.clear();capture.withdraw();player?.withdraw();
  }
  function withdraw(){
    if(removal)return removal;
    if(closed)return Promise.reject(Error('archive closed'));
    stop();
    removal=transaction(db,'readwrite',(headers,records,guard)=>{
      headers.get(id).onsuccess=guard(current=>{
        if(current?.token===manifest.token)erase(headers,records,id);
      });
    }).finally(()=>db.close());
    removal.catch(e=>{failure=e;});
    return removal;
  }
  function allowed(){
    if(closed)return false;
    if(granted()&&!closed&&Date.now()<manifest.expiresAt)return true;
    if(!closed)withdraw();
    return false;
  }
  function expire(){
    if(allowed())timer=setTimeout(expire,Math.min(2147483647,Math.max(1,manifest.expiresAt-Date.now())));
  }
  expire();
  function stats(){
    return allowed()?structuredClone(manifest.info):{closed:true,bytes:0,frames:0,anchors:[]};
  }
  function check(current){
    if(current?.token!==manifest.token||!allowed())throw Error('archive withdrawn');
    manifest.expiresAt=Math.min(manifest.expiresAt,current.expiresAt);
    if(Date.now()>=manifest.expiresAt)throw Error('archive expired');
  }
  // At most one in-flight batch plus the still-retained suffix. A slow disk
  // must not turn the socket listener into an unbounded queue of buffers.
  function drain(){
    const batch=[...pending],snapshot={...manifest};
    pending.clear();
    writing=transaction(db,'readwrite',(headers,records,guard)=>{
      headers.get(id).onsuccess=guard(current=>{
        check(current);
        const {first}=snapshot.info;
        if(!first||first>1n)records.delete(first?range(id,0n,first-1n):range(id));
        for(const [position,data] of batch)records.put(data,key(id,position));
        headers.put({...snapshot,expiresAt:manifest.expiresAt},id);
      });
    }).catch(e=>{failure=e;if(!closed)withdraw();}).finally(()=>{
      writing=undefined;
      if(!closed&&dirty)drain();
    });
    dirty=false;
  }
  function record({data}){
    if(reopen||!allowed())return false;
    const kept=capture.record({data}),info=capture.stats();
    if(info.closed){if(!closed)withdraw();return false;}
    manifest.info=info;
    for(const position of pending.keys()){
      if(info.first&&position>=info.first)break;
      pending.delete(position);
    }
    if(kept)pending.set(info.last,data.slice(0));
    dirty=true;
    if(!writing)drain();
    return kept;
  }
  async function flush(){
    while(writing)await writing;
    if(!allowed()){
      await removal;
      throw failure||Error('archive withdrawn');
    }
  }
  async function close(){
    if(closed)return removal;
    await flush();
    if(closed)return removal;
    stop();db.close();
  }
  async function replay({from=manifest.info.first,to=manifest.info.last,onFrame,updatesOnly=false}={}){
    await flush();
    const {first,last,anchors}=manifest.info;
    if(player||!first||typeof onFrame!=='function'||typeof from!=='bigint'||typeof to!=='bigint'||
       from<first||to>last||from>to)throw RangeError('archive replay range');
    const start=anchors.findLast(n=>n<=from);
    if(updatesOnly&&start!==from)throw RangeError('updates require an anchor');
    const base=start-1n;
    player=regionalRecording(config);
    try {
      // Read only the requested span and its preroll. Rebase private copies
      // for recording.js, which expects each new transport to begin at one.
      const rows=await transaction(db,'readonly',(headers,records,guard)=>{
        headers.get(id).onsuccess=guard(current=>{
          check(current);
          records.getAll(range(id,start,to)).onsuccess=guard(data=>data);
        });
      });
      if(!allowed())throw Error('archive withdrawn');
      if(rows.length!==Number(to-base))throw Error('archive missing records');
      for(let i=0;i<rows.length;i++){
        const view=new DataView(rows[i]),seq=BigInt(i+1);
        if(view.getBigUint64(0)!==base+seq)throw Error('archive sequence');
        view.setBigUint64(0,seq);
        if(!player.record({data:rows[i]}))throw Error('archive framing');
        rows[i]=null;
      }
      return await player.replay({from:from-base,to:to-base,updatesOnly,onFrame(frame){
        frame.sequence+=base;return onFrame(frame);
      }});
    } catch(e){if(!closed)await withdraw();throw e;}
    finally {player.withdraw();player=undefined;}
  }
  // Transfer an independently decodable span only under an additional local
  // export grant. Never expose the mutable IndexedDB handle to the caller.
  async function exportSpan({from,to,canExport,write}){
    await flush();
    const permit=()=>allowed()&&canExport(scope)===true&&allowed();
    if(!reopen||!permit()||typeof write!=='function'||typeof to!=='bigint'||
       !manifest.info.anchors.includes(from)||to<from||to>manifest.info.last)throw Error('archive export');
    let count=0;
    for(let n=from;n<=to;n++){
      if(!permit())throw Error('archive export withdrawn');
      const data=await transaction(db,'readonly',(headers,records,guard)=>{
        headers.get(id).onsuccess=guard(current=>{
          check(current);records.get(key(id,n)).onsuccess=guard(value=>value);
        });
      });
      if(!permit()||!(data instanceof ArrayBuffer)||new DataView(data).getBigUint64(0)!==n)
        throw Error('archive export refused');
      await write(n,data);count++;
    }
    return count;
  }
  return {record,stats,flush,close,replay,withdraw,exportSpan};
}
