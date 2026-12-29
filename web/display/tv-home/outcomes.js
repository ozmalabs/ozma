// Offline review of consented, coarse task observations. No event collection.
const intents = ['resume', 'launch', 'explore', 'background', 'room', 'stop'];
const answers = ['yes', 'no', 'unknown'];
const measures = ['presses', 'elapsedSeconds', 'overshootSeconds'];

export function assess(records) {
  const groups = new Map();
  for (const record of records) {
    const {intent, variant, audience, worthwhile = 'unknown', reached = 'unknown',
      interrupted, choice, ...metrics} = record;
    if (!intents.includes(intent) || !['stable','adaptive'].includes(variant) ||
        !['solo','shared','guest'].includes(audience) || !answers.includes(worthwhile) ||
        !answers.includes(reached) || typeof interrupted !== 'boolean' ||
        !['explicit','automatic','none'].includes(choice) ||
        Object.entries(metrics).some(([key,value]) => !measures.includes(key) ||
          !Number.isSafeInteger(value) || value < 0)) throw new TypeError('Invalid task observation');
    const key = `${intent}/${audience}/${variant}`;
    if (!groups.has(key)) groups.set(key, {
      visits:0, worthwhile:{yes:0,no:0,unknown:0}, reached:{yes:0,no:0,unknown:0},
      choices:{explicit:0,automatic:0,none:0}, interruptions:0,
      ...Object.fromEntries(measures.map(m=>[m,{samples:0,total:0}])),
    });
    const group = groups.get(key);
    group.visits++;
    group.worthwhile[worthwhile]++;
    group.reached[reached]++;
    group.choices[choice]++;
    group.interruptions += Number(interrupted);
    for (const [name,value] of Object.entries(metrics)) {
      group[name].samples++;
      group[name].total += value;
    }
  }
  return Object.fromEntries(groups);
}
