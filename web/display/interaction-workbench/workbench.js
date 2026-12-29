import { project } from '../mesh-hci.js';
import { createDisplayMotion } from '../interaction-motion.js';

const $ = selector => document.querySelector(selector);
const params = new URLSearchParams(location.search);
const mode = ['baseline', 'still'].includes(params.get('design')) ? params.get('design') : 'fluid';
const reducedMotion = params.get('motion') === 'off';
document.body.dataset.design = mode;

const audience = params.get('audience') === 'shared' ? 'shared' : 'solo';
const profile = audience === 'shared' ? 'panel' : 'desktop';
const spec = await (await fetch('../mesh-workbench.json')).json();
const view = project(spec, {profile, audience, activity:'mix', invoked:true, reducedMotion});
if (view?.start !== 'monitor') throw Error('Monitor unavailable');
const motion = createDisplayMotion(view,{reducedMotion:mode !== 'fluid'});
const interaction = view.meta?.ozma_ir?.interaction;
if (mode !== 'baseline') {
  for (const [key,value] of Object.entries(view.meta?.ozma_ir?.appearance??{})) {
    document.body.setAttribute(`data-ozma-${key}`,value);
  }
}
document.body.classList.toggle('animate',mode === 'fluid' && interaction?.mode === 'fluid');
if (interaction) document.body.style.setProperty('--reveal-time',`${interaction.durations.reveal}ms`);
$('#profile').textContent = `${spec.profiles[profile].label} · ${audience}`;
for (const row of view.rows) {
  const heading = document.createElement('small');
  heading.textContent = row.title;
  $('#activities').append(heading);
  for (const id of row.items) {
    const {label, detail} = spec.activities[id];
    const item = document.createElement('p');
    const name = document.createElement('strong');
    name.textContent = label;
    item.append(name, detail);
    if (id === view.start) {
      item.setAttribute('aria-current', 'true');
      $('h1').textContent = label;
      $('#source').textContent = detail;
    }
    $('#activities').append(item);
  }
}

// Draw the ribbons once. Direct input changes only their common amplitude.
const svg = $('svg');
const traces = document.createElementNS(svg.namespaceURI, 'g');
svg.append(traces);
for (const side of [-1, 1]) {
  const count = mode === 'baseline' ? 1 : 24;
  for (let n = 0; n < count; n++) {
    const line = document.createElementNS(svg.namespaceURI, 'path');
    const points = [];
    for (let x = 0; x <= 840; x += 3) {
      const u = x / 840;
      const envelope = Math.sin(Math.PI * u) ** 2;
      const y = envelope * (83 * Math.sin(u * 15 + side * (1 + n * .065)) +
        23 * Math.sin(u * 31 - n * .08));
      points.push(`${x},${y.toFixed(2)}`);
    }
    line.setAttribute('d', 'M' + points.join(' '));
    line.setAttribute('stroke', side < 0 ? '#ff9861' : '#72ffda');
    line.setAttribute('opacity', n ? .45 : 1);
    traces.append(line);
  }
}

const level = $('#level');
let confirmed = 45;
let pending = null;
let origin = null;
function preview() {
  const v = level.valueAsNumber;
  $('#value').textContent = `${v}%`;
  level.setAttribute('aria-valuetext', `${v} percent`);
  level.style.setProperty('--level', `${v}%`);
  traces.setAttribute('transform', `translate(0 110) scale(1 ${v / 100})`);
  const delta = v - confirmed;
  $('#difference').textContent = `Preview ${v}% · ${delta > 0 ? '+' : ''}${delta} points from confirmed`;
}
level.oninput = preview;
level.onchange = () => motion.respond($('#value'), 'settle');
level.onpointerdown = event => {
  if (event.isPrimary && event.button === 0) origin = level.value;
};
function restore() {
  level.value = origin ?? confirmed;
  origin = null;
  preview();
}
level.onpointercancel = restore;
window.addEventListener('pointerup', () => { origin = null; });
$('#reset').onclick = () => { origin = null; restore(); level.focus(); };

const toggle = $('#toggle');
const details = $('#details');
function reveal(open) {
  toggle.setAttribute('aria-expanded', String(open));
  details.inert = !open;
  (open ? $('#back') : toggle).focus({preventScroll:true});
  motion.respond(details, open ? 'reveal' : 'settle');
}
toggle.onclick = () => reveal(details.inert);
$('#back').onclick = () => reveal(false);
document.addEventListener('keydown', event => {
  if (event.key !== 'Escape') return;
  if (!details.inert) reveal(false);
  else if (event.target === level) restore();
});
document.addEventListener('focusin', ({target}) => {
  if (target.matches('button')) motion.respond(target, 'focus');
});
document.addEventListener('click', ({target}) => {
  if (target.matches('button')) motion.respond(target, 'press');
}, true);

function report(state, text) {
  $('#state').textContent = state;
  $('#result').textContent = `${text}Confirmed: ${confirmed}%`;
}
$('#apply').onclick = () => {
  pending = level.valueAsNumber;
  report('Pending', `Requested ${pending}% · `);
  $('#apply').hidden = true;
  $('#choices').hidden = false;
  $('#fail').focus();
};
function finish(success) {
  if (pending === null) return;
  if (success) confirmed = pending;
  report(success ? 'Simulated success' : 'Simulated failure', success ? '' : `Rejected ${pending}% · `);
  pending = null;
  $('#choices').hidden = true;
  $('#apply').hidden = false;
  $('#apply').focus();
  preview();
  motion.respond($('#result'), 'settle');
}
$('#success').onclick = () => finish(true);
$('#fail').onclick = () => finish(false);
report('Simulation', '');
preview();
$('main').hidden = false;
window.addEventListener('pagehide', event => { if (!event.persisted) motion.dispose(); });
