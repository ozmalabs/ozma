import {interactionFromVibe} from './interaction-motion.js';

// A projection is a presentation decision, never permission to execute anything.
export function project(spec, {profile, audience='shared', visibility, adaptation='adaptive',
  start, activity, invoked=false, occupied=false, admitted, live={}, reducedMotion=false}) {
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
  const interaction=interactionFromVibe((base.vibe??spec.vibe)?.motion??[],
    ambient || reducedMotion!==false || base.accessibility?.reduced_motion===true);
  return {rows,start:[start,target,base.start].find(k=>ids.includes(k))||ids[0],
    ...(interaction ? {meta:{ozma_ir:{interaction}}} : {}),
    visibility:ambient?'ambient':'home',adaptation,glance:ambient?(policy.ambient||[]).filter(visible):[]};
}
