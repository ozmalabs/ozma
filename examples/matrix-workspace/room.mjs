// Offline room exercise. The local observer and the room have separate views.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { start, advance, presentation } from './workspace.mjs';

const cwd = fileURLToPath(new URL('../../', import.meta.url));
const python = process.env.PYTHON || 'python3';
const inbox = execFileSync(python, ['-B', '-c', `
from controller.direct_owner_incident import DirectOwnerIncidents, Scope
from pathlib import Path
from tempfile import TemporaryDirectory
import json
with TemporaryDirectory() as tmp:
    db = DirectOwnerIncidents(Path(tmp) / 'incident.db',
        Scope('alice', 'observer', 'lab-camera', 'vantage', 'private-path'))
    db.observe('observer', sequence=1, observed_at=10, result='unreachable')
    db.dispatch_one()
    entry, = db.inbox('alice')
    print(json.dumps(entry))
`], { cwd });

function preview() {
  return JSON.parse(execFileSync(python, ['-B', 'examples/matrix-notify/matrix_notify.py',
    '--source', 'fixture'], { cwd, input: inbox }));
}

const offer = start(0);
const views = state => presentation(state).map(item => item.id);
assert.deepEqual(views(offer), ['window', 'camera']);
console.log('Widget preview:', views(offer));
const event = preview();
assert.deepEqual(preview(), event);
assert.equal(event.content.msgtype, 'm.notice');
assert.doesNotMatch(JSON.stringify(event.content), /alice|lab-camera|private-path/i);
console.log('Owner room (dry run):', event.content.body);
// Only local actions affect the projection. The Matrix notice has no callback.
const changed = advance(offer, 12_000, 'replace');
assert.deepEqual(views(changed), ['window']);
console.log('Camera replaced:', views(changed));
const required = advance(start(0, { requireCamera: true }), 12_000, 'replace');
assert.deepEqual(views(required), []);
assert.deepEqual(views(advance(required, 13_000, 'replace')), []);
console.log('Camera replaced when both tiles required:', views(required));
const ended = advance(changed, 13_000, 'withdraw');
assert.deepEqual(views(advance(ended, 14_000, 'replace')), []);
assert.deepEqual(views(advance(changed, 1_800_000)), []);
console.log('Withdrawal or expiry: no previews. Retry preserved the transaction ID.');
