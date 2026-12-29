import {project} from '../mesh-hci.js';
import {appearanceFromVibe} from '../interaction-appearance.js';
export function resolveLayout(spec,{profile,audience,start,sections,visibility,adaptation,activity,look,composition,allowFeature,artwork}) {
  if (!['solo','shared','guest'].includes(audience)) throw Error('Unknown audience');
  const mode = profile==='combine' || Object.hasOwn(spec.profiles,profile) ? profile : 'mixed';
  const base = spec.profiles[mode] || {label:'My mix'};
  const seen = new Set();
  const allowed = id => Object.hasOwn(spec.activities,id) && (audience==='solo'||!spec.activities[id].private);
  let source = base.rows;
  if (mode==='combine') {
    source=[];
    for (const key of Array.isArray(sections)?sections:[]) {
      if (!Object.hasOwn(spec.profiles,key)||source.length===2) continue;
      const row=spec.profiles[key].rows[0];
      const items=row.items.filter(id=>!['stock','custom'].includes(id)&&allowed(id)&&!seen.has(id));
      if (items.length) source.push({title:row.title,items});
      items.forEach(id=>seen.add(id));
    }
    source.push({title:'Controls',items:['stock','custom']});
  }
  const policy=spec.policy;
  visibility=Object.hasOwn(policy.visibility,visibility)?visibility:policy.defaults[mode]||'home';
  adaptation=Object.hasOwn(policy.adaptation,adaptation)?adaptation:'adaptive';
  const surface={...spec,profiles:{[mode]:{...base,rows:source}}};
  const opts={profile:mode,audience,visibility,adaptation,start,activity,composition,allowFeature,artwork};
  const controls=project(surface,{...opts,invoked:true});
  if (Object.hasOwn(spec.looks??{},look)) {
    const appearance = appearanceFromVibe(spec.profiles[spec.looks[look].from]?.vibe);
    if (appearance) controls.meta = {ozma_ir:{...controls.meta?.ozma_ir,appearance}};
  }
  return {...controls,mode,visibility,glance:project(surface,opts)?.glance||[],room:`${base.label} · Preview`,
    theme:['mirror','quiet','tv','favourites'].includes(mode)?'plain':['desk','gaming'].includes(mode)?'cool':'dusk'};
}
