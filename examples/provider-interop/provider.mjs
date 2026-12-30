import { readFileSync } from 'node:fs';

const golden = name => JSON.parse(readFileSync(
  new URL(`../../sdk/conformance/golden/${name}.json`, import.meta.url), 'utf8'));
const contract = golden('cleaning-status-contract');
const { intent, cases } = golden('vacuum-grain-draft');

function coverage(pass, scenario) {
  if (typeof pass !== 'string' || !pass.length || !scenario) {
    throw new Error('expected a nonempty pass ID and a known fixture case');
  }
  if (pass !== intent.pass) return { fail: 'unknown-pass', payload: null };

  const reports = scenario.reports.filter(report => report.pass === pass);
  const cleaned = new Set(reports.flatMap(report => report.cleaned));
  const blocked = new Set(reports.flatMap(report => report.blocked));
  const requested = scenario.requested ?? intent.requested;
  if (requested.some(area => cleaned.has(area) && blocked.has(area))) {
    return { return: 'unknown' };
  }
  if (requested.every(area => cleaned.has(area))) return { return: 'complete' };
  const mixed = requested.some(area => cleaned.has(area)) &&
                requested.some(area => blocked.has(area));
  return { return: mixed ? 'partial' : 'unknown' };
}

const [, , command, index = '2'] = process.argv;
if (command === 'offer') {
  console.log(JSON.stringify({
    scope: 'home', id: 'coverage', revision: '1', provider: 'vacuum-1/status',
    subject: 'vacuum-1', outcome: 'pass-coverage', destination: 'home/panel',
    evidence: 'coverage-assessment',
    operation: { contract: contract.id, revision: contract.revision, name: 'coverage' },
  }));
} else if (command === 'coverage') {
  console.log(JSON.stringify(coverage(JSON.parse(readFileSync(0, 'utf8')), cases[Number(index)])));
} else {
  throw new Error('usage: node provider.mjs offer | coverage [case-index]');
}
