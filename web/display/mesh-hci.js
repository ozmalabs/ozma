import {interactionFromVibe} from './interaction-motion.js';
import {appearanceFromVibe} from './interaction-appearance.js';

const artwork = ['cinema','audio','workspace','lighting','play','time'];
export function readingFromVibe(keywords,motif) {
  if (!Array.isArray(keywords)) return null;
  const kinds={time:'remaining',lighting:'brightness',workspace:'progress'};
  const words=new Set(keywords.filter(s=>typeof s==='string').map(s=>s.trim().toLowerCase()));
  const matches=Object.values(kinds).filter(name=>words.has(`reading:${name}`));
  return matches.length===1 && kinds[motif]===matches[0] ? matches[0] : null;
}
export function motifFromVibe(keywords) {
  if (!Array.isArray(keywords)) return null;
  const words=new Set(keywords.filter(s=>typeof s==='string').map(s=>s.trim().toLowerCase()));
  const matches=artwork.filter(name=>words.has(`motif:${name}`));
  return matches.length===1 ? matches[0] : null;
}

export function compositionFromVibe(keywords) {
  if (!Array.isArray(keywords)) return null;
  const words = new Set(keywords.filter(k=>typeof k==='string').map(k=>k.trim().toLowerCase()));
  if (words.has('grid')) return {mode:'grid',anchor:'none'};
  return words.has('feature') ? {mode:'feature',anchor:'focus'} : null;
}

// A projection is a presentation decision, never permission to execute anything.
export function project(spec, {profile, audience='shared', visibility, adaptation='adaptive',
  start, activity, invoked=false, occupied=false, admitted, live={}, reducedMotion=false,
  composition, allowFeature=true, artwork=true}) {
  const {policy, profiles, activities} = spec;
  if (!Object.hasOwn(profiles,profile)) throw Error('Unknown role');
  const base = profiles[profile];
  visibility ??= policy.defaults[profile] ?? 'home';
  if (!['shared','solo','guest'].includes(audience) || !Object.hasOwn(policy.visibility,visibility) ||
      !Object.hasOwn(policy.adaptation,adaptation)) throw Error('Invalid surface policy');
  if (invoked !== true && (occupied !== false || visibility==='quiet')) return null;
  const visible = id => Object.hasOwn(activities,id) && (!admitted || admitted.has(id)) &&
    (audience==='solo' || ((activities[id].private ?? false)===false &&
      (!Object.hasOwn(live[id] ?? {},'private') || live[id].private===false)));
  const rows=base.rows.map(r=>({title:r.title,items:r.items.filter(visible)})).filter(r=>r.items.length);
  const ids=rows.flatMap(r=>r.items);
  if (!ids.length) return null;
  const target=['context','adaptive'].includes(adaptation) && policy.targets[activity];
  const ambient=visibility==='ambient' && invoked!==true;
  const vibe=base.vibe??spec.vibe??{};
  const appearance=appearanceFromVibe(vibe);
  let arrangement=compositionFromVibe([composition]) ?? compositionFromVibe(vibe.keywords);
  if (ambient) arrangement=null;
  else if (arrangement && allowFeature!==true) arrangement=compositionFromVibe(['grid']);
  const interaction=interactionFromVibe(vibe.motion??[],
    ambient || reducedMotion!==false || base.accessibility?.reduced_motion===true);
  const hints={};
  if (appearance) hints.appearance=appearance;
  if (interaction) hints.interaction=interaction;
  if (arrangement) hints.composition=arrangement;
  if (arrangement?.mode==='feature' && artwork!==true) arrangement.artwork=false;
  const motifs=arrangement?.mode==='feature' && artwork===true ? Object.fromEntries(ids
    .filter(id=>!Object.hasOwn(live[id]??{},'available') || live[id].available===true)
    .map(id=>[id,motifFromVibe(activities[id].vibe?.keywords)]).filter(([,name])=>name)) : {};
  const readings=Object.fromEntries(Object.entries(motifs)
    .map(([id,motif])=>[id,readingFromVibe(activities[id].vibe?.keywords,motif)]).filter(([,kind])=>kind));
  return {rows,start:[start,target,base.start].find(k=>ids.includes(k))||ids[0],
    ...(Object.keys(readings).length ? {readings} : {}),
    ...(Object.keys(motifs).length ? {motifs} : {}),
    ...(Object.keys(hints).length ? {meta:{ozma_ir:hints}} : {}),
    visibility:ambient?'ambient':'home',adaptation,glance:ambient?(policy.ambient||[]).filter(visible):[]};
}
