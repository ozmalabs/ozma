"""Replay stream requests directly against the built browser module and Ocelot."""

import json
import os
import sys
from pathlib import Path

from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1] / "controller"))
from routing.intent import BUILTIN_INTENTS


def device(key, name, ports):
    return {
        "id": key,
        "name": name,
        "type": "node",
        "ports": [{"media_type": m, "direction": d} for m, d in ports],
    }


def probe(root, groups=None):
    pc = [("video", "source"), ("audio", "source"), ("hid", "sink")]
    devices = [
        device("work", "Work PC", pc),
        device("laptop", "Laptop", pc),
        device("tv", "Living Room TV", [("video", "sink"), ("audio", "sink")]),
        device("left", "Left Monitor", [("video", "sink")]),
        device("right", "Right Monitor", [("video", "sink")]),
        device("phones", "Headphones", [("audio", "sink")]),
        device("speakers", "Speakers", [("audio", "sink")]),
        device("keyboard", "Desk Keyboard", [("hid", "source")]),
    ]
    catalog = {k: v.to_dict() for k, v in BUILTIN_INTENTS.items()}
    cases = json.loads((HERE / "request_cases.json").read_text())
    if groups:
        cases = [(text, None) for texts in groups.values() for text in texts]
    (module,) = root.glob("assets/graphPreview-*.js")
    with sync_playwright() as pw:
        browser = pw.chromium.launch(
            executable_path=os.getenv("CHROMIUM"),
            args=[
                "--disable-gpu",
                "--disable-gpu-compositing",
                "--disable-software-rasterizer",
            ],
        )
        page = browser.new_page()

        def serve(route):
            url = route.request.url
            if url == "http://localhost/ui/":
                return route.fulfill(body='<div id="root"></div>', content_type="text/html")
            if not url.startswith("http://localhost/ui/"):
                return route.abort()
            return route.fulfill(path=root / url.removeprefix("http://localhost/ui/"))

        page.route("**/*", serve)
        page.goto("http://localhost/ui/")
        results = page.evaluate(
            """async ([file, texts, devices, catalog]) => {
          const {graphPreview,prepareGraphPreview,replyToPreview,conditionalPreview}=await import(file)
          await prepareGraphPreview()
          const inventory=devices.map(d=>d.type==='node'?{...d,id:'node:'+d.id}:d)
          const condition={current:inventory[0],candidate:inventory[1],display:inventory[3],session:false,rule:{kind:'overload'}}
          const sample={latest_age_s:2,samples:4,median_pct:85,elevated:true,warning_pct:85}
          for(const [patch,expected] of [[{},true],[{samples:2},false],[{median_pct:84.9},false],[{elevated:false},false],[{warning_pct:40},false],[{latest_age_s:20},false]]) {
            const result=await conditionalPreview(condition,catalog,inventory,[{node_id:'work',last_seen_age_s:1,node_usage:{cpu_usage:{...sample,...patch}}},{node_id:'laptop',last_seen_age_s:2}],performance.now())
            if(!!result.delta!==expected) throw Error('Conditional rule '+JSON.stringify([patch,result]))
          }
          for(const metric of ['ram_usage','cpu_usage','gpu_usage']) {
            const status=(node_id,median_pct,latest_age_s=1)=>({node_id,last_seen_age_s:2,node_usage:{[metric]:{...sample,median_pct,latest_age_s}}})
            for(const [a,b,age,expected] of [[25,60,1,'node:work'],[80,35,1,'node:laptop'],[40,40,1,null],[20,60,22,null],[null,60,1,null]]) {
              const result=await conditionalPreview({...condition,rule:{kind:'lower',metric}},catalog,inventory,[status('work',a),status('laptop',b,age)],performance.now())
              if((result.delta?.streams[0].source.id??null)!==expected) throw Error('Bad comparison: '+JSON.stringify(result))
            }
            for(const [invalid,delay] of [[{node_id:'work'},0],[{last_seen_age_s:60},0],[{},21000]]) {
              const result=await conditionalPreview({...condition,rule:{kind:'lower',metric}},catalog,inventory,[status('work',60),{...status('laptop',20),...invalid}],performance.now()-delay)
              if(result.delta) throw Error('Stale or mismatched evidence')
            }
            for(const [value,expected] of [[69.9,true],[70,false],[70.1,false]]) {
              const result=await conditionalPreview({...condition,candidate:condition.current,rule:{kind:'below',metric,limit:70}},catalog,inventory,[status('work',value)],performance.now())
              if(!!result.delta!==expected) throw Error('Bad threshold: '+JSON.stringify(result))
            }
          }
          const bytes={key:'bytes',op:'Gte',value:16e9}, cpu={key:'cpu',op:'Lt',value:500}, gpu={key:'gpu',op:'Lt',value:400}
          const room={nodes:inventory.slice(0,3),room:'office',filter:{op:'And',items:[bytes,cpu]},rank:'latency'}
          const observation=(node_id,ms,cpu=40,bytes=16e9)=>({node_id,last_seen_age_s:1,
            remaining_memory:{samples:5,latest_age_s:1,median_bytes:bytes},
            node_usage:{cpu_usage:{...sample,median_pct:cpu}},
            tcp_connect:{latest_success_age_s:2,current:{successes:5,median_ms:ms}}})
          const work=observation('work',10), laptop=observation('laptop',4), third=observation('tv',1,50)
          for(const [rows,expected] of [
            [[work,laptop,third],'node:laptop'],
            [[work,observation('laptop',4,40,16e9-1),third],'node:work'],
            [[work,observation('laptop',10),third],null],
            [[work,observation('laptop',null),third],null],
            [[work,{...laptop,remaining_memory:null},third],null],
            [[work,{...laptop,last_seen_age_s:61},third],'node:work'],
            [[work,{...laptop,node_id:'wrong'},third],null],
            [[work,{...laptop,tcp_connect:{...laptop.tcp_connect,latest_age_s:1,latest_success_age_s:21}},third],null],
          ]) {
            const result=await conditionalPreview(room,catalog,inventory,rows,performance.now())
            if((result.source?.id??null)!==expected || result.delta || result.details.length!==3) throw Error('Room selection: '+JSON.stringify(result))
          }
          const displayed=await conditionalPreview({...room,display:inventory[3]},catalog,inventory,[work,laptop,third],performance.now())
          if(displayed.delta?.streams[0]?.source.id!=='node:laptop') throw Error('Room video mismatch')
          for (const [profiles, snapshot] of [
            [{...catalog,observe:undefined},inventory],
            [catalog,inventory.filter(d=>d!==inventory[3])],
            [catalog,[...inventory,inventory[1]]],
            [catalog,inventory.map(d=>d===inventory[1]?{...d,ports:[]}:d)],
            [catalog,inventory.map(d=>d===inventory[3]?{...d,name:'Changed'}:d)],
          ]) {
            const result=await conditionalPreview({...room,display:inventory[3]},profiles,snapshot,[work,laptop,third],performance.now())
            if(result.delta) throw Error('Incomplete stream binding admitted')
          }
          const grouped={op:'And',items:[{op:'Or',items:[cpu,gpu]},{key:'latency',op:'Lt',value:1000}]}
          const fast={...third,node_usage:{...third.node_usage,gpu_usage:{...sample,median_pct:20}}}
          const roomy=observation('laptop',4,35,32e9)
          for (const [rank,filter,rows,expected] of [
            ['bytes',grouped,[work,roomy,fast],'node:laptop'],
            ['bytes',grouped,[work,roomy,third],null],
            ['latency',grouped,[work,roomy,fast],'node:tv'],
            ['cpu',undefined,[work,{...roomy,tcp_connect:null},third],'node:laptop'],
            ['gpu',undefined,[{...work,node_usage:{gpu_usage:{...sample,median_pct:50}}},{...roomy,node_usage:{gpu_usage:{...sample,median_pct:35}}},fast],'node:tv'],
            ['gpu',undefined,[work,roomy,fast],null],
            ['bytes',undefined,[work,laptop,third],null],
            ['latency',{op:'Or',items:[cpu,gpu]},[work,laptop,fast],'node:tv'],
          ]) {
            const r=await conditionalPreview({...room,rank,filter},catalog,inventory,rows,performance.now())
            if((r.source?.id??null)!==expected || r.delta) throw Error('Grouped selection: '+JSON.stringify(r))
          }
          const goal={...room,goal:'video editing',rank:'bytes',filter:bytes,prefer:gpu}
          for(const [patch,rows,expected,reason] of [
            [{},[work,roomy,fast],'node:tv','Ranked confirmed'],
            [{},[work,roomy,third],'node:laptop','No confirmed'],
            [{filter:{key:'bytes',op:'Gte',value:20e9}},[work,roomy,fast],'node:laptop','No confirmed'],
            [{latencyOverride:1000},[work,roomy,fast],'node:tv','Ranked confirmed'],
            [{latencyOverride:999},[work,roomy,third],'node:tv','Latency priority'],
            [{latencyOverride:999},[work,roomy,{...fast,tcp_connect:null}],null,'Recent TCP'],
            [{prefer:cpu},[work,roomy,fast],'node:laptop','Ranked confirmed'],
            [{prefer:cpu},[work,laptop,fast],null,'tied'],
          ]) {
            const r=await conditionalPreview({...goal,...patch},catalog,inventory,rows,performance.now())
            if((r.source?.id??null)!==expected || !r.message.includes(reason)) throw Error('Goal selection: '+JSON.stringify(r))
          }
          const installed={key:'app:blender',op:'Eq',value:1}, discrete={key:'dedicated',op:'Eq',value:1}
          const yes={apps:['blender'],dedicatedGpu:true}, no={apps:['blender'],dedicatedGpu:false}
          for (const [declarations,expected] of [[[no,yes,no],'node:laptop'],[[yes,yes,no],null],[[{},yes,no],null]]) {
            const r=await conditionalPreview({...room,goal:'cartography',rank:undefined,filter:discrete,declarations},catalog,inventory,[work,laptop,third],performance.now())
            if((r.source?.id??null)!==expected) throw Error('Unranked selection: '+JSON.stringify(r))
          }
          for (const [filter,prefer,declarations,expected] of [
            [{op:'And',items:[installed,discrete]},undefined,[no,yes,no],'node:laptop'],
            [installed,undefined,[yes,{apps:['blender pro']},no],null],
            [discrete,undefined,[no,no,no],null],
            [undefined,discrete,[yes,no,{}],'node:work'],
            [undefined,discrete,[{},no,{}],'node:tv'],
            [{op:'Or',items:[installed,cpu]},undefined,[{}, {},yes],'node:tv'],
          ]) {
            const r=await conditionalPreview({...room,filter,prefer,declarations},catalog,inventory,[work,laptop,third],performance.now())
            if((r.source?.id??null)!==expected) throw Error('Capability selection: '+JSON.stringify(r))
          }
          const prior = {sourceId:'laptop',displayId:'left'}
          for (const [text, context, source, destination] of [
            ['Put it on Living Room TV', {pictureId:'work'}, 'work','tv'],
            ['Put it on Living Room TV', {pictureId:'laptop'}, 'laptop','tv'],
            ['Put it on Living Room TV', {pictureId:'work',prior}, 'laptop','tv'],
            ['Put it on Living Room TV', {pictureId:'gone'}, null,null],
            ['Put it on Living Room TV', {pictureId:'work',prior:{sourceId:'gone'}}, null,null],
            ['Show Work PC here', {originId:'left'}, 'work','left'],
            ['Show Work PC here', {originId:'right'}, 'work','right'],
            ['Show Work PC here', {originId:'phones'}, null,null],
            ['Send input from here to it', {originId:'keyboard',prior}, null,null],
            ['Same here', {originId:'right',prior}, 'laptop','right'],
            ['Put Work PC there', {prior}, 'work','left'],
            ['Switch back', {prior,originId:'right'}, null,null],
            ['Switch back', {previousId:'work',prior,originId:'right'}, 'work','right'],
            ['Switch back', {previousId:'work'}, null,null],
            ['Go back', {previousId:'missing',originId:'left'}, null,null],
            ['Put it here', {pictureId:'laptop',chosenVideoId:'work',originId:'left'}, 'work','left'],
            ['Put it here', {pictureId:'work',chosenVideoId:'gone',originId:'right'}, null,null],
            ['Sound through Headphones', {chosenVideoId:'work'}, null,null],
            ['Sound through Headphones', {chosenVideoId:'work',pictureId:'laptop'}, 'laptop','phones'],
            ['Send input from Desk Keyboard to it', {chosenVideoId:'work',pictureId:'laptop'}, null,null],
          ]) {
            const r=await graphPreview(text,catalog,devices,null,context)
            const edge=r?.delta?.streams[0]
            if (!r || (edge?.source.id??null)!==source || (edge?.destination.id??null)!==destination || r.proposals) throw Error('Context mismatch: '+text)
          }
          const mixed=await graphPreview('Show Work PC here with sound through Headphones',catalog,devices,null,{originId:'left',prior})
          const [video,audio]=mixed.delta.streams
          if (video.evidence.source!=='named' || video.evidence.destination!=='origin' || audio.evidence.source!=='sameRequest' || audio.source.id!=='work') throw Error('Provenance mismatch')
          const hint=(id,alias,room)=>({deviceId:id,name:devices.find(d=>d.id===id).name,alias,room})
          const hints=[hint('work','workstation','Office'),hint('phones','usual headphones','Office'),hint('tv','big screen','Lounge'),hint('left','','Study'),hint('right','','Study')]
          for (const [text,context,source,target,role] of [
            ['Put my workstation in the Lounge',{hints},'work','tv','room'],
            ['Show Laptop on my big screen',{hints},'laptop','tv','alias'],
            ['Sound through my usual headphones',{hints,prior},'laptop','phones','alias'],
            ['Show Laptop in Study',{hints},null,null],
            ['Show Laptop in Living Room TV',{hints},null,null],
            ['Show Laptop in big screen',{hints},null,null],
            ['Show Laptop on the other screen',{hints:[...hints,hint('speakers','','Lounge')],originId:'speakers'},null,null],
            ['No, the other screen',{hints,prior},'laptop','right','other'],
            ['Show Laptop on the other screen',{hints,originId:'tv'},null,null],
            ['Show Laptop on big screen',{hints:[...hints,hint('speakers','big screen','')]},null,null],
            ['Show Laptop on big screen',{},null,null],
            ['Show Laptop on big screen',{hints:[{...hints[2],name:'Old TV'}]},null,null],
            ['Send input from Desk Keyboard to my workstation',{hints},null,null],
            ['Show Work PC on Left Monitor',{hints:[hint('right','Left Monitor','')]},null,null],
          ]) {
            const r=await graphPreview(text,catalog,devices,null,context)
            const edge=r?.delta?.streams[0]
            if (!r || (edge?.source.id??null)!==source || (edge?.destination.id??null)!==target || edge?.evidence.destination!==role) throw Error('Endpoint mismatch: '+text)
          }
          for (const [quality,mobile,accepted] of [['assumed',false,false],['user',true,false],['user',false,true]]) {
            const local=devices.map(d=>d.id==='left'?{...d,location:{physical:{space:'Den',quality,mobile}}}:d)
            const r=await graphPreview('Put Laptop in Den',catalog,local,null)
            if ((r?.delta?.streams[0]?.destination.id==='left')!==accepted) throw Error('Bad location evidence')
          }
          const question=await graphPreview('Show my workstation in Study',catalog,devices,null,{hints,prior})
          if(question.delta || question.question.choices.length!==2) throw Error('Expected display question')
          const answer=(turn,value,inventory=devices)=>replyToPreview(turn,value,catalog,inventory,{hints,prior})
          for(const reply of ['neither','the middle one','Living Room TV',{id:'tv'},'control Laptop']) {
            if((await answer(question,reply)).delta) throw Error('Invalid answer accepted')
          }
          if((await answer(question,'the right one',devices.filter(d=>d.id!=='left'))).delta) throw Error('Stale choices')
          const chosen=await answer(question,'the right one')
          if(!(await answer(question,'neither')).discarded || (await answer(question,'yes')).delta) throw Error('Unclear confirmation')
          if((await answer(question,{id:'left'})).delta.streams[0].destination.id!=='left') throw Error('Wrong button choice')
          if(chosen.delta.streams[0].destination.id!=='right' || chosen.delta.streams[0].evidence.destination!=='answer') throw Error('Wrong display')
          const added=await answer(chosen,'And sound through my usual headphones')
          const alternate=await graphPreview('Show Laptop in Study',catalog,devices,null,{hints,prior})
          const second=await answer(await answer(alternate,'the right one'),'And sound through my usual headphones')
          if(second.delta.streams[1].source.id!=='laptop') throw Error('Previous turn leaked')
          if((await answer(chosen,'And sound through Headphones',devices.filter(d=>d.id!=='right'))).delta) throw Error('Missing retained display')
          const control=await graphPreview('Show Laptop on Left Monitor and send input from Desk Keyboard to Laptop',catalog,devices,null)
          if(control.delta.streams.length!==2 || (await answer(control,'And sound through Headphones')).delta) throw Error('Retained input')
          if(added.delta.streams[1].source.id!=='work' || added.delta.streams[1].destination.id!=='phones') throw Error('Wrong added audio')
          const changed=await answer(added,'Actually, sound through Speakers')
          if(changed.delta.streams[1].destination.id!=='speakers' || added.delta.streams[1].destination.id!=='phones') throw Error('Audio correction')
          const kept=await answer(changed,'Actually, leave the sound alone')
          if(kept.delta.streams.length!==1 || kept.delta.streams[0].destination.id!=='right' || kept.delta.preserve[0]!=='audio') throw Error('Preservation')
          for(const reply of ['Send input from Desk Keyboard to Laptop','Sound through Ghost','Sound through Headphones and control Laptop']) {
            if((await answer(added,reply)).delta) throw Error('Invalid edit accepted')
          }
          const start=text=>graphPreview(text,catalog,devices,null,{hints,prior})
          const routes=(turn,expected)=>{
            const actual=turn?.delta?.streams.map(s=>s.source.id+'>'+s.destination.id).sort().join(',')
            if(actual!==expected) throw Error(JSON.stringify([expected,actual,turn?.summary]))
          }
          const pair=await start('Show Work PC on Left Monitor and Laptop on Right Monitor')
          routes(pair,'laptop>right,work>left')
          routes(await start('Put my workstation on the left, Laptop on the right'),'laptop>right,work>left')
          if((await answer(pair,'keep the other one')).delta) throw Error('Unanchored reference')
          const swap=await answer(pair,'swap those')
          routes(swap,'laptop>left,work>right')
          routes(pair,'laptop>right,work>left')
          const removed=await answer(swap,'remove Laptop')
          routes(removed,'work>right')
          routes(await answer(removed,'move that to Left Monitor'),'work>left')
          const expanded=await answer(removed,'and show Laptop on Left Monitor')
          routes(expanded,'laptop>left,work>right')
          routes(await answer(expanded,'keep the other one'),'work>right')
          const multi=await start('Show Work PC in Study and Laptop on Living Room TV and sound through Speakers')
          if(!multi.question || multi.delta) throw Error('Partial proposal')
          const nested=await answer(multi,'the left one')
          if(!nested.question || nested.delta) throw Error('Expected audio question')
          const combined=await answer(nested,'Laptop')
          routes(combined,'laptop>speakers,laptop>tv,work>left')
          routes(await answer(combined,'keep sound on Work PC'),'laptop>tv,work>left,work>speakers')
          routes(await answer(combined,'remove audio'),'laptop>tv,work>left')
          for(const bad of ['Move Work PC to Right Monitor','Move that to Living Room TV','Remove Ghost','Swap the screens and control Laptop','And send input from Desk Keyboard to Work PC']) {
            if((await answer(pair,bad)).delta) throw Error('Unsafe edit: '+bad)
          }
          const results=[]
          for (const text of texts) {
            const r=await graphPreview(text,catalog,devices,null)
            if (r?.delta) results.push([...r.delta.streams.map(s=>`${s.medium}:${s.source.id}>${s.destination.id}`),...r.delta.preserve.map(m=>`keep:${m}`)])
            else results.push(r?.proposals ? 'other proposal' : r ? 'clarify' : null)
          }
          return results
        }""",
            ["/ui/assets/" + module.name, [c[0] for c in cases], devices, catalog],
        )
        browser.close()
    if groups:
        counts = {}
        for name, texts in groups.items():
            sample = results[: len(texts)]
            results = results[len(texts) :]
            counts[name] = {
                "n": len(sample),
                "clarify": sample.count("clarify"),
                "pass_through": sample.count(None),
                "proposals": sum(x not in ("clarify", None) for x in sample),
            }
        print(counts)
        return counts
    rows = [
        {"text": text, "expected": expected, "actual": actual}
        for (text, expected), actual in zip(cases, results, strict=True)
    ]
    for kind in (list, str, type(None)):
        group = [r for r in rows if isinstance(r["expected"], kind)]
        print(
            kind.__name__,
            sum(r["expected"] == r["actual"] for r in group),
            "/",
            len(group),
        )
    print(
        "wrong proposals:",
        [
            r
            for r in rows
            if r["actual"] not in ("clarify", None) and r["actual"] != r["expected"]
        ],
    )
    return rows


if __name__ == "__main__":
    groups = None
    if "--corpus" in sys.argv:
        from corpus import collect

        groups, _ = collect()
        del groups["slurp_device"]
    rows = probe(Path(sys.argv[1]).resolve(), groups)
    Path(sys.argv[2]).write_text(json.dumps(rows, indent=2) + "\n")
    if groups is None and any(row["actual"] != row["expected"] for row in rows):
        raise SystemExit("Request regression: inspect the recorded outcomes")
