import {mountWorkspace} from './workspace.js';
import {interactionFromVibe} from '../interaction-motion.js';
import {encodeActionInvoke, decodeActionInvoke} from '../protocol.js';

const $ = selector => document.querySelector(selector);
const names = ['notes', 'atlas', 'guide', 'copy'];
const activities = Object.fromEntries(names.map((name, index) => [name + '.label', {
  id:String(index + 1).repeat(32), mode:name === 'guide' ? 'control' : 'view',
}]));
const display = {
  meta:{ozma_ir:{composition:{activities}, interaction:interactionFromVibe(['precise'])}},
  actions:[{name:'guide.next', id:17}],
};
const user = {authenticated:true, private:true, audience:'solo', scope:'a'.repeat(32)};
const trail = [['Lake Camp',0], ['Saddle',2.4], ['North Lookout',4.8]];
let waypoint = 0;
const text = $('#text');
const owners = {};
function update() {
  const miles = owners.guide.read() === 'mi';
  const [place, km] = trail[waypoint];
  $('#point').textContent = `${place} · ${(miles ? km * .621371 : km).toFixed(1)} ${miles ? 'mi' : 'km'}`;
  $('#count').textContent = owners.copy.read() === 'words'
    ? `${text.value.match(/\S+/g)?.length ?? 0} words` : `${text.value.length} characters`;
}
for (const name of names) {
  const panel = $(`[data-panel=${name}]`);
  const select = panel.querySelector('select');
  const choices = [...select.options].map(option => option.value);
  owners[name] = {
    read:() => select.value,
    approve:value => choices.includes(value) && (name !== 'atlas' || $('#permission').checked),
    show(value) {
      select.value = value;
      panel.dataset.view = value;
      update();
    },
  };
  select.onchange = () => owners[name].show(select.value);
}
owners.guide.commands = ['guide.next'];
text.oninput = update;
$('#write').onclick = () => text.focus();
update();
for (let y = -205; y < 360; y += 13) {
  const contour = document.createElementNS('http://www.w3.org/2000/svg', 'use');
  contour.setAttribute('href', '#line');
  contour.setAttribute('transform', `translate(${Math.sin(y / 43) * 18} ${y})`);
  $('#contours').append(contour);
}
const root = $('#studio');
const desktop = $('#desktop');
$('#back').onclick = () => {
  workspace.refresh();
  if (!root.childElementCount) return;
  desktop.hidden = true;
  root.hidden = false;
  $('#exit').focus();
};
const workspace = mountWorkspace(root, {
  session:() => user, definition:() => display, owners, storage:() => localStorage,
  invoke(actionId) {
    const message = decodeActionInvoke(encodeActionInvoke({actionId}));
    if (message.actionId !== 17) throw Error('Unknown fixture action');
    waypoint = (waypoint + 1) % trail.length;
    update();
    return $('#point').textContent;
  },
  leave() {
    root.hidden = true;
    desktop.hidden = false;
    $('#back').focus();
  },
});
export {user, activities, workspace};
