export function resolveLayout(spec,{profile,audience,start,sections}) {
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
  const rows=source.map(row=>({...row,items:row.items.filter(allowed)})).filter(row=>row.items.length);
  const ids=rows.flatMap(row=>row.items);
  return {mode,rows,room:`${base.label} · Preview`,start:[start,base.start].find(id=>ids.includes(id))||ids[0],
    theme:['mirror','quiet','tv','favourites'].includes(mode)?'plain':['desk','gaming'].includes(mode)?'cool':'dusk'};
}
