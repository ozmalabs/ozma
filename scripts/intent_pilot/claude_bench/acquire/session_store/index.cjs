'use strict';

// Convenience loader for the plain Node-API addon. The addon itself exports
// only: open, append, count, read, meta, stats, close.
const fs = require('node:fs');
const path = require('node:path');

function loadAddon() {
  if (process.env.SESSION_STORE_ADDON) {
    return require(path.resolve(process.env.SESSION_STORE_ADDON));
  }
  const root = __dirname;
  const targetDir = process.env.SESSION_STORE_TARGET || path.join(root, 'target');
  const candidates = [
    path.join(root, 'session_store.node'),
    path.join(targetDir, 'release', 'libsession_store_napi.so'),
    path.join(targetDir, 'debug', 'libsession_store_napi.so'),
  ];
  let newest = null;
  for (const candidate of candidates) {
    if (!fs.existsSync(candidate)) continue;
    const stat = fs.statSync(candidate);
    if (!newest || stat.mtimeMs > newest.mtimeMs) {
      newest = { path: candidate, mtimeMs: stat.mtimeMs, size: stat.size };
    }
  }
  if (!newest) {
    throw new Error(
      'session_store addon not built; run ./build.sh (or cargo build --release --offline)'
    );
  }
  if (newest.path.endsWith('.node')) {
    return require(newest.path);
  }
  const staged = path.join(path.dirname(newest.path), 'session_store.node');
  let copy = true;
  if (fs.existsSync(staged)) {
    const stat = fs.statSync(staged);
    copy = stat.size !== newest.size || stat.mtimeMs < newest.mtimeMs;
  }
  if (copy) {
    fs.copyFileSync(newest.path, staged);
  }
  return require(staged);
}

module.exports = loadAddon();
