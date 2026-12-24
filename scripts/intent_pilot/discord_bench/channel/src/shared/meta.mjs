// Loads channels.json + users.json (small auth/metadata tables) for both hosts.
import fs from 'node:fs';
import path from 'node:path';
import { fail } from './errors.mjs';
import { CHANNEL_ID_RE, MESSAGE_ID_RE } from './validate.mjs';

const HANDLE_RE = /^[a-z0-9_.-]{1,20}$/;

export function loadMeta(corpusDir) {
  const chPath = path.join(corpusDir, 'channels.json');
  const usPath = path.join(corpusDir, 'users.json');
  let channels;
  let users;
  try {
    channels = JSON.parse(fs.readFileSync(chPath, 'utf8'));
    users = JSON.parse(fs.readFileSync(usPath, 'utf8'));
  } catch (err) {
    fail('IO', `cannot load corpus metadata from ${corpusDir}: ${err.message}`);
  }
  if (!Array.isArray(channels) || channels.length === 0) fail('INVALID_MESSAGE', 'channels.json must be a non-empty array');
  if (!Array.isArray(users) || users.length === 0) fail('INVALID_MESSAGE', 'users.json must be a non-empty array');
  const channelIds = [];
  const channelMap = new Map();
  const channelTopics = new Map();
  for (const c of channels) {
    if (!c || typeof c !== 'object' || typeof c.id !== 'string' || !CHANNEL_ID_RE.test(c.id)) fail('INVALID_CHANNEL', 'invalid channels.json entry');
    if (channelMap.has(c.id)) fail('INVALID_CHANNEL', `duplicate channel ${c.id}`);
    channelIds.push(c.id);
    channelMap.set(c.id, c);
    channelTopics.set(c.id, typeof c.topic === 'string' ? c.topic : '');
  }
  const userMap = new Map();
  for (const u of users) {
    if (!u || typeof u !== 'object' || typeof u.id !== 'string' || !MESSAGE_ID_RE.test(u.id)) fail('INVALID_MESSAGE', 'invalid users.json entry');
    if (typeof u.handle !== 'string' || !HANDLE_RE.test(u.handle)) fail('INVALID_MESSAGE', `invalid handle for ${u.id}`);
    if (userMap.has(u.id)) fail('INVALID_MESSAGE', `duplicate user ${u.id}`);
    userMap.set(u.id, { id: u.id, handle: u.handle, bot: u.bot === true });
  }
  return { channels, channelIds, channelMap, channelTopics, users, userMap };
}
