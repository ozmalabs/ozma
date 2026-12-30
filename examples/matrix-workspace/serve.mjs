import { createServer } from 'node:http';
import { readFile } from 'node:fs/promises';

// Keep the rest of the checkout outside the static server's URL space.
const assets = new Map();
for (const file of ['index.html', 'style.css', 'app.mjs', 'workspace.mjs',
  '../../web/display/mesh-hci.js', '../../web/display/interaction-motion.js',
  '../../web/display/interaction-appearance.js']) {
  const url = new URL(file, import.meta.url);
  const type = file.endsWith('.html') ? 'text/html' : file.endsWith('.css') ? 'text/css' : 'text/javascript';
  assets.set(new URL(file, 'http://localhost/examples/matrix-workspace/').pathname,
    { type, body: await readFile(url) });
}
assets.set('/examples/matrix-workspace/', assets.get('/examples/matrix-workspace/index.html'));

createServer((req, res) => {
  const asset = assets.get(req.url.split('?')[0]);
  if (!asset || req.method !== 'GET') return res.writeHead(404).end();
  res.writeHead(200, {
    'Content-Type': `${asset.type}; charset=utf-8`,
    'Permissions-Policy': 'camera=(), microphone=(), display-capture=()',
    'Cache-Control': 'no-store',
  }).end(asset.body);
}).listen(8765, '127.0.0.1', () => {
  console.log('http://127.0.0.1:8765/examples/matrix-workspace/');
});
