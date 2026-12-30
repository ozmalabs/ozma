import { start, advance, presentation } from './workspace.mjs';

const messages = {
  Offered: 'Offered · Window and camera',
  Replaced: 'Replaced · Camera removed, original expiry kept',
  Withdrawn: 'Withdrawn by Alice · Nothing shared',
  Expired: 'Expired · Nothing shared',
};
const get = id => document.getElementById(id);
let offer = start(Date.now());
let rendered;

function update(event) {
  const now = Date.now();
  offer = event === 'restart' ? start(now) : advance(offer, event === 'expire' ? offer.deadline : now, event);
  const remaining = Math.ceil((offer.deadline - now) / 1000);
  const closed = offer.state === 'Expired' || offer.state === 'Withdrawn';
  get('clock').textContent = closed ? '' :
    `${Math.floor(remaining / 60)}:${String(remaining % 60).padStart(2, '0')} left`;
  if (rendered === offer.state) return;
  rendered = offer.state;
  get('state').textContent = messages[rendered];
  get('cards').replaceChildren(...presentation(offer).map(({ id, label, detail, mode }) => {
    const card = document.createElement('article');
    card.className = id;
    const title = document.createElement('b');
    title.textContent = `${label} · ${detail}`;
    card.append(title, mode);
    return card;
  }));
  get('replace').disabled = rendered !== 'Offered';
  get('withdraw').disabled = get('expire').disabled = closed;
}

update();
document.querySelector('fieldset').disabled = false;
for (const button of document.querySelectorAll('button')) {
  button.onclick = () => update(button.id);
}
setInterval(update, 1000);
document.addEventListener('visibilitychange', () => update());
window.addEventListener('pageshow', () => update());
