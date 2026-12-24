#!/usr/bin/env node
// Deterministic synthetic Discord-like chat corpus generator.
// Output: channels.json, users.json, messages.jsonl, manifest.json (fixed seed + SHA-256 digests).
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createHash } from 'node:crypto';
import { Rng } from '../shared/prng.mjs';
import { codePointWidth } from '../shared/width.mjs';

export const CORPUS_SEED = 0x5eed2026;
const BASE_TS = Date.UTC(2026, 0, 5, 8, 0, 0);
const HERE = path.dirname(fileURLToPath(import.meta.url));

export const CHANNELS = [
  { id: 'general', name: 'general', topic: 'Everyday chatter about the workspace', weight: 40 },
  { id: 'dev', name: 'dev', topic: 'Implementation notes, reviews and builds', weight: 30 },
  { id: 'unicode-zoo', name: 'unicode-zoo', topic: 'Wide, combining, RTL and emoji torture tests', weight: 20 },
  { id: 'media', name: 'media', topic: 'Screenshots, clips and attachments', weight: 14 },
  { id: 'random', name: 'random', topic: 'Off-topic', weight: 10 },
  { id: 'announcements', name: 'announcements', topic: 'Release and incident announcements', weight: 6 },
];

const HANDLES = [
  'aria', 'blake', 'chen', 'dara', 'elias', 'farah', 'gus', 'hana', 'ivan', 'juno',
  'kofi', 'lena', 'milo', 'nora', 'omar', 'priya', 'quinn', 'rosa', 'sami', 'tariq',
  'uma', 'vik', 'wen', 'yuki',
];
export const USERS = [
  ...HANDLES.map((h, i) => ({ id: `u_${h}`, handle: h, bot: false, tag: String(1000 + i * 37 % 9000).padStart(4, '0') })),
  { id: 'u_ozma', handle: 'ozma-bot', bot: true, tag: '0001' },
];
const HUMAN_IDS = USERS.filter((u) => !u.bot).map((u) => u.id);
const BOT_ID = 'u_ozma';
const EMOJI_POOL = ['👍', '❤️', '😂', '🎉', '🚀', '👀', '✅', '🤔', '🐛', '🔥', '😮', '🙏'];
const ZOO_EMOJI = ['👍', '👍🏽', '❤️', '👩‍💻', '🎉', '👀', '✅', '🚀', '🔥', '🐛', '👨‍👩‍👧‍👦', '1️⃣'];

const PLAIN_SHORT = [
  'lgtm', 'same here', 'shipping it', 'on it', 'thanks!', 'nice', 'ack', 'good catch',
  "I'll take a look after standup.", 'is this on main yet?', 'works on my machine :)',
  'can you share the link?', 'that fixed it, thanks', 'let us sync after lunch',
  'moved it to the backlog', 'confirmed on staging', 'no blockers from my side',
  'I think the pager change is ready for review', 'can we keep the old flag for one more release?',
  'just pushed the regression test — should catch it next time',
];
const PLAIN_MEDIUM = [
  'Spent the morning reading through the channel store refactor. The main win is that we no longer keep every rendered row in memory, but I want to see numbers from a long session before we commit to it.',
  'Quick summary from the incident review:\n- the renderer was fine\n- the cache key was missing the server id\n- we now evict by bytes, not by entry count\nFollow-ups are tracked in #dev.',
  'Does anyone know why the nightly build took 41 minutes yesterday? The test step alone was 28 minutes, which is roughly double what we saw on Monday.',
  'I reproduced the scroll jump on a narrow terminal (cols=40). It only happens when a line with wide characters is clipped right at the boundary, so the ellipsis accounting is the first thing I would check.',
  'Reminder: the release cut is Thursday at 15:00 UTC. Please have your PRs merged and the changelog entries written before then. https://example.org/releases/2026-01',
  'Benchmark idea: compare a client-style store that keeps all derived rows against a host that keeps transcripts on disk with a byte-offset index. Same viewport output, very different retention profile.',
  'The new attachment previews look good. One nit: the size label uses binary units now, so 1536 bytes shows as 1.5 KiB instead of 2 KB. I think that is clearer.',
  'We had a short outage on the media proxy this morning (about 6 minutes). Uploads were queued and retried automatically; no messages were lost.',
  'I like the direction, but let us be explicit about what we are measuring: PSS is the number I trust for a long-running host on Linux. Heap used alone hides a lot of external memory.',
  'Three things I want to verify before Friday:\n1. byte-identical viewports against an independent renderer\n2. cache eviction stats after a few hundred scrolls\n3. corrupt transcript records fail loudly instead of rendering garbage',
  'The corpus generator is deterministic now. Fixed seed, SHA-256 of the canonical JSONL, and per-channel digests recorded in the manifest, so anyone can reproduce the same benchmark input byte for byte.',
  'Interesting edge case from the zoo channel: a flag emoji is two regional indicators, each one cell wide in our width model, while a CJK ideograph is two cells. As long as the renderer and the reference agree, the exact width choice matters less than consistency.',
  'ok, so the plan is: land the lazy host behind a flag, run both hosts on the same corpus under Node and Bun, and pick based on the memory budget rather than vibes.',
  'Just got back from lunch — what did I miss? Looks like a lot of green checks in CI. Can someone summarize the one red job in #dev?',
  'Can we add a repaint indicator to the pager? When a channel is switched and the index is still loading, a blank screen for 40 ms feels broken even if it is within budget.',
];
const ZOO_SHORT = [
  '你好，世界！', 'こんにちは世界', '안녕하세요 세계', 'Привет, мир', 'Γειά σου Κόσμε',
  'مرحبا بالعالم', 'שלום לכולם', 'नमस्ते दुनिया', 'สวัสดีชาวโลก', 'ＦＵＬＬＷＩＤＴＨ ＡＢＣ １２３',
  'café naïve résumé e\u0301 vs é', '👩‍💻 🚀 ✅ ❤️ 👍🏽', '👨‍👩‍👧‍👦 family emoji', '1️⃣ 2️⃣ 3️⃣',
  'ＡＢＣ　ＤＥＦ　ＧＨＩ', 'Latin + 日本語 + emoji 🎉 mixed',
];

const MARKDOWN_TEMPLATES = [
  '**Heads up:** <@u_B> pushed a fix to `develop` — please re-run the **integration suite** before 17:00.',
  '*Question:* does <#dev> still use the `--legacy-store` flag? I thought we removed it in ~~v2.3~~ v2.4.',
  'Checklist for <@u_B>:\n- [x] repro on staging\n- [ ] capture heap snapshot\n- [ ] link the issue in <#general>\n\nSee [the runbook](https://example.org/runbooks/incident-42) for details.',
  'Looks **good** to me — *ship it* 🚀 (cc <@u_B>)',
  '> quoted line from the review\n\nInline `npm run bench -- --host=optimized` finished in **418 ms**.',
  'Deploy plan:\n1. merge [PR #482](https://example.org/pulls/482)\n2. watch <#announcements>\n3. rollback with `git revert` if error rate > **0.5%**\n\nPing <@u_B> or <@u_C> if anything looks off.',
  'I updated the docs in [the handbook](https://example.org/docs/handbook#caching) and mentioned the new `ByteLRU` caps. Thanks <@u_B> for the careful review!',
  '~~Old approach~~ New approach: keep only **visible rows** in memory and stream everything else from the *transcript file*.',
  'Anyone seen this? `TypeError: cannot read properties of undefined (reading "rowStarts")` in <#dev> — only on **cold start**.',
  'Status: **green** ✅ — nightly on <#dev> passed, artifacts uploaded, [dashboard](https://example.org/ci/nightly) refreshed.',
];
const MARKDOWN_MALFORMED = [
  '**bold never closed and *also italic? plus `tick and [link](https://example.org/unclosed',
  'Math corner: 2 * 3 = 6 and 5 * 7 = 35, **not** formatting glitches ~~maybe~~.',
  'Trailing marker ** and a lone * star and a ` tick and [brackets] without a target.',
  '***triple stars*** and __underscores__ and `code with ** stars inside` should stay literal-ish.',
];
const CODE_CAPTIONS = ['', '', '', 'Here is the patch I had in mind:', 'try this:', 'minimal repro:', 'current implementation:', 'profiling helper:'];

const CODE_SNIPPETS = [
  { lang: 'js', source: "export function debounce(fn, ms) {\n  let timer = null;\n  return (...args) => {\n    if (timer) clearTimeout(timer);\n    timer = setTimeout(() => fn(...args), ms);\n  };\n}" },
  { lang: 'js', source: "class ByteLRU {\n  constructor(maxBytes) {\n    this.maxBytes = maxBytes;\n    this.map = new Map();\n    this.bytes = 0;\n  }\n  get(key) {\n    const hit = this.map.get(key);\n    if (!hit) return undefined;\n    this.map.delete(key);\n    this.map.set(key, hit);\n    return hit.value;\n  }\n}" },
  { lang: 'js', source: "async function fetchRetry(url, tries = 3) {\n  for (let i = 0; i < tries; i++) {\n    try {\n      const res = await fetch(url);\n      if (!res.ok) throw new Error(`HTTP ${res.status}`);\n      return await res.json();\n    } catch (err) {\n      if (i === tries - 1) throw err;\n      await new Promise((r) => setTimeout(r, 150 * (i + 1)));\n    }\n  }\n}" },
  { lang: 'js', source: "const grouped = messages.reduce((acc, msg) => {\n  (acc[msg.channel] ||= []).push(msg);\n  return acc;\n}, {});\n// keep insertion order stable for snapshots\nconsole.log(Object.keys(grouped));" },
  { lang: 'py', source: "def parse_log_line(line):\n    ts, level, *rest = line.strip().split(' ', 2)\n    if level not in {'INFO', 'WARN', 'ERROR'}:\n        raise ValueError(f'bad level: {level}')\n    return {'ts': ts, 'level': level, 'msg': rest[0] if rest else ''}" },
  { lang: 'py', source: "from dataclasses import dataclass, field\n\n@dataclass\nclass CacheStats:\n    hits: int = 0\n    misses: int = 0\n    evictions: int = 0\n\n    @property\n    def ratio(self):\n        total = self.hits + self.misses\n        return 0.0 if total == 0 else self.hits / total  # avoid div by zero" },
  { lang: 'py', source: "async def gather_all(urls, session):\n    tasks = [session.get(u) for u in urls]\n    results = await asyncio.gather(*tasks, return_exceptions=True)\n    ok = [r for r in results if not isinstance(r, Exception)]\n    print(f'{len(ok)}/{len(urls)} ok')\n    return ok" },
  { lang: 'rust', source: "pub struct RowIndex {\n    offsets: Vec<u32>,\n    row_starts: Vec<u32>,\n}\n\nimpl RowIndex {\n    pub fn total_rows(&self) -> u32 {\n        *self.row_starts.last().unwrap_or(&0)\n    }\n}\n" },
  { lang: 'rust', source: "fn find_record(buf: &[u8], offset: usize) -> Option<&[u8]> {\n    let end = buf[offset..].iter().position(|b| *b == b'\\n')?;\n    Some(&buf[offset..offset + end])\n}\n\nfn main() {\n    let data = b\"alpha\\nbeta\\ngamma\\n\";\n    println!(\"{:?}\", find_record(data, 6));\n}" },
  { lang: 'sh', source: "#!/usr/bin/env bash\nset -euo pipefail\nfor f in \"$@\"; do\n  if [ -f \"$f\" ]; then\n    echo \"hashing $f\"\n    sha256sum \"$f\"\n  else\n    echo \"missing: $f\" >&2\n  fi\ndone" },
  { lang: 'sh', source: "tar -czf backup-$(date -u +%Y%m%d).tar.gz \\\n  --exclude='*.log' \\\n  data/ config/\necho \"backup done: $?\" # status" },
  { lang: 'json', source: "{\n  \"variant\": \"optimized\",\n  \"cacheCaps\": {\n    \"messages\": 65536,\n    \"rows\": 131072,\n    \"embeds\": 32768\n  },\n  \"lazy\": true,\n  \"readAhead\": 4\n}" },
  { lang: 'txt', source: "checkpoint=5000 messages=5000 rows=39128 rss_kb=91240 pss_kb=78412\ncheckpoint=6000 messages=6000 rows=47110 rss_kb=93204 pss_kb=79988\nstatus=ok notes=\"no evictions above cap\"" },
];

const EMBED_TEMPLATES = [
  {
    title: 'Release v2.14.0 — viewport pager',
    description: 'This release adds a paged channel viewport, disk-backed transcripts with a byte-offset index, and byte-capped LRU caches. Baseline and optimized hosts render byte-identical viewports at every sampled scroll position.',
    fields: [
      { name: 'Highlights', value: 'Lazy channel switching · bounded read-ahead · CRC-32 record integrity · explicit eviction stats' },
      { name: 'Rollback', value: 'Set FEATURE_LAZY_HOST=0 and restart the gateway.' },
    ],
    footer: 'ozma-ci · build 4821',
  },
  {
    title: '#482: channel switches re-read transcripts',
    description: 'Switching back to a channel reloads its index and re-reads only the visible records. Previous versions scanned the whole transcript on every switch.',
    fields: [
      { name: 'State', value: 'closed' },
      { name: 'Area', value: 'channel-host / storage' },
    ],
    footer: 'issue tracker',
  },
  {
    title: 'Weekly metrics snapshot',
    description: 'Median scroll latency stayed under one millisecond while keeping caches well below their byte caps. Peak retained transcript index memory for the largest channel is a few dozen kilobytes.',
    fields: [
      { name: 'Scroll p50', value: '0.4 ms' },
      { name: 'Scroll p95', value: '1.2 ms' },
      { name: 'Evictions', value: 'rows: 812 · messages: 640 · tokens: 593' },
    ],
    footer: 'generated from the nightly run',
  },
  {
    title: '公告：周五发布窗口',
    description: '发布窗口为周四 15:00 UTC。请在此之前合并所有待处理的变更，并在 #announcements 中确认。',
    fields: [{ name: '负责人', value: 'aria、chen、priya' }],
    footer: 'ops · 发布于 08:00 UTC',
  },
  {
    title: 'Screenshot tour: media gallery',
    description: 'A quick look at thumbnails, previews and attachment chips. Wide filenames wrap at 72 cells; narrow viewports clip with an ellipsis.',
    fields: [
      { name: 'Images', value: '4' },
      { name: 'Videos', value: '1' },
      { name: 'Documents', value: '2' },
    ],
    footer: 'media channel digest',
  },
  {
    title: 'Incident 2026-01-08: media proxy timeout',
    description: 'Uploads were queued for six minutes while the proxy restarted. No messages were lost; retries completed within 90 seconds of recovery. We added a synthetic check that uploads a 512 B text file every thirty seconds.',
    fields: [
      { name: 'Duration', value: '6m 12s' },
      { name: 'Impact', value: 'queued uploads only' },
      { name: 'Action', value: 'add upload synthetic + alert on queue depth' },
    ],
    footer: 'postmortem draft',
  },
];
const ZOO_EMBEDS = [
  {
    title: 'Unicode field guide 日本語 한국어 العربية',
    description: 'ＦＵＬＬＷＩＤＴＨ ＋ CJK ＋ emoji 👩‍💻 ＋ combining e\u0301 ＋ RTL مرحبا. Every line must wrap and clip without splitting a grapheme we claim to keep whole.',
    fields: [
      { name: 'CJK 段落', value: '天地玄黄宇宙洪荒日月盈昃辰宿列张寒来暑往秋收冬藏' },
      { name: 'Emoji', value: '👍🏽 👨‍👩‍👧‍👦 1️⃣ ✅ ❤️ 🚀' },
      { name: 'RTL', value: 'שלום לכולם, מה שלומכם? مرحبا بالعالم، كيف حالكم اليوم؟' },
    ],
    footer: '宽度测试 · wide chars · 1 cell ellipsis',
  },
  {
    title: 'Long unbroken tokens 长い単語',
    description: 'https://example.org/unicode/reports/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    fields: [{ name: 'Note', value: 'ＷＩＤＥ　ＳＰＡＣＥ　ＡＮＤ　ＭＩＸＥＤ　Ｌａｔｉｎ　１２３４５６７８９０' }],
    footer: 'zoo · ユニコード',
  },
];

const ATTACHMENT_LIBRARY = [
  { name: 'screenshot-2026-01-05-at-14.22.41.png', mime: 'image/png', size: 482113, width: 1440, height: 900 },
  { name: 'viewport-comparison.webp', mime: 'image/webp', size: 20844, width: 1280, height: 720 },
  { name: '设计评审-最终版.pdf', mime: 'application/pdf', size: 2411724 },
  { name: 'café-menu.jpg', mime: 'image/jpeg', size: 98304, width: 800, height: 600 },
  { name: 'demo-clip-4k.mp4', mime: 'video/mp4', size: 1503238553 },
  { name: 'nightly-logs.tar.gz', mime: 'application/gzip', size: 73400320 },
  { name: 'metrics.csv', mime: 'text/csv', size: 1536 },
  { name: 'notes.txt', mime: 'text/plain', size: 512 },
  { name: 'heap-snapshot-4821.json', mime: 'application/json', size: 134217728 },
  { name: 'bundle.zip', mime: 'application/zip', size: 91827364 },
  { name: 'wide-line-width-test-日本語-長いファイル名.png', mime: 'image/png', size: 65536, width: 1920, height: 1080 },
  { name: 'IMG_2048.PNG', mime: 'image/png', size: 3145728, width: 4032, height: 3024 },
  { name: 'emoji-chart-👍🏽-👩‍💻.png', mime: 'image/png', size: 40960, width: 1024, height: 768 },
  { name: 'tiny.gif', mime: 'image/gif', size: 512, width: 16, height: 16 },
];

const FOCUS = { general: HUMAN_IDS, dev: HUMAN_IDS, 'unicode-zoo': HUMAN_IDS, media: HUMAN_IDS, random: HUMAN_IDS, announcements: HUMAN_IDS };
const KIND_WEIGHTS = {
  general: { plain: 0.4, markdown: 0.28, code: 0.1, embed: 0.1, attachment: 0.12 },
  dev: { plain: 0.22, markdown: 0.24, code: 0.38, embed: 0.1, attachment: 0.06 },
  'unicode-zoo': { plain: 0.3, markdown: 0.3, code: 0.08, embed: 0.14, attachment: 0.18 },
  media: { plain: 0.28, markdown: 0.18, code: 0.04, embed: 0.22, attachment: 0.28 },
  random: { plain: 0.5, markdown: 0.25, code: 0.08, embed: 0.09, attachment: 0.08 },
  announcements: { plain: 0.25, markdown: 0.3, code: 0, embed: 0.35, attachment: 0.1 },
};

function weightedPick(rng, weights) {
  let r = rng.float();
  for (const k of Object.keys(weights)) {
    r -= weights[k];
    if (r <= 0) return k;
  }
  return Object.keys(weights)[0];
}

function mention(id, rng) {
  return rng.chance(0.2) ? `<@!${id}>` : `<@${id}>`;
}

function richZooText(rng, variant) {
  const cjk = '天地玄黄宇宙洪荒日月盈昃辰宿列张寒来暑往秋收冬藏闰余成岁律吕调阳云腾致雨露结为霜金生丽水玉出昆冈';
  const jp = 'いろはにほへとちりぬるをわかよたれそつねならむうゐのおくやまけふこえてあさきゆめみしゑひもせす';
  const kr = '다람쥐헌쳇바퀴에타고파다람쥐헌쳇바퀴에타고파';
  const ar = 'مرحبا بالعالم، كيف حالكم اليوم؟ نتمنى لكم يوما سعيدا.';
  const he = 'שלום לכולם, מה שלומכם היום? מקווים שהכל בסדר.';
  const comb = 'e\u0301 a\u0308 n\u0303 o\u0302 u\u0308';
  const pickFrom = (s, n) => {
    const cps = Array.from(s);
    let out = '';
    for (let i = 0; i < n; i++) out += cps[rng.int(cps.length)];
    return out;
  };
  if (variant === 0) {
    return `${pickFrom(cjk, 44)}，${pickFrom(jp, 26)} ${pickFrom(kr, 22)}！👩‍💻🚀✅\n${pickFrom(cjk, 30)} mixed with Latin words and emoji 👍🏽 ${comb}`;
  }
  if (variant === 1) {
    return `**${pickFrom(cjk, 24)}** *${pickFrom(jp, 18)}* ~~${pickFrom(kr, 18)}~~\n${ar}\n${he}\nＦＵＬＬＷＩＤＴＨ ＡＢＣ １２３ — ${comb} — a\u200bb zero-width`;
  }
  if (variant === 2) {
    return `See [${pickFrom(cjk, 10)} report](https://example.org/unicode/reports/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa) and ${pickFrom(jp, 20)}`;
  }
  return `emoji wall: 👨‍👩‍👧‍👦 👩‍💻 👍🏽 1️⃣ ❤️ ✅ 🎉 🚀 🔥 🐛 👀\n${pickFrom(cjk, 18)} ${pickFrom(kr, 16)} ${comb}`;
}

function randomPlainText(rng, channel, msgNo) {
  if (channel === 'unicode-zoo' && msgNo % 10 === 1) return richZooText(rng, msgNo % 3 === 1 ? 0 : 1);
  if (channel === 'unicode-zoo' && msgNo % 10 === 2) return richZooText(rng, 2);
  if (channel === 'unicode-zoo' && msgNo % 10 === 4) return richZooText(rng, 3);
  if (channel === 'unicode-zoo' && rng.chance(0.35)) return rng.pick(ZOO_SHORT) + (rng.chance(0.4) ? ' ' + rng.pick(PLAIN_SHORT) : '');
  const r = rng.float();
  if (r < 0.42) return rng.pick(PLAIN_SHORT) + (rng.chance(0.15) ? ' ' + rng.pick(EMOJI_POOL) : '');
  return rng.pick(PLAIN_MEDIUM);
}

function longMessage(rng, channel) {
  const paras = [];
  const n = rng.range(4, 9);
  for (let i = 0; i < n; i++) {
    let p = rng.pick(PLAIN_MEDIUM).replace(/\n/g, ' ');
    if (channel === 'unicode-zoo' && i % 2 === 1) p = richZooText(rng, 0).replace(/\n/g, ' ');
    paras.push(p);
  }
  return paras.join('\n\n');
}

function makeMarkdown(rng, users, channel, msgNo) {
  if (channel === 'unicode-zoo' && msgNo % 10 === 3) return richZooText(rng, 1);
  if (rng.chance(0.12)) return rng.pick(MARKDOWN_MALFORMED);
  let t = rng.pick(MARKDOWN_TEMPLATES);
  const a = rng.pick(HUMAN_IDS);
  let b = rng.pick(HUMAN_IDS);
  if (b === a) b = HUMAN_IDS[(HUMAN_IDS.indexOf(a) + 1) % HUMAN_IDS.length];
  let c = rng.pick(HUMAN_IDS);
  t = t.split('u_B').join(b).split('u_C').join(c).split('u_A').join(a);
  return t;
}

function makeCode(rng, msgNo, channel) {
  if (msgNo % 41 === 0) {
    // Long generated code block (25-45 lines) with keywords, strings, numbers and comments.
    const lang = rng.pick(['js', 'py', 'rust']);
    const lines = [];
    const n = rng.range(25, 45);
    if (lang === 'js') {
      lines.push(`// generated pipeline step (${n} lines)`);
      lines.push('export async function processBatch(items, limit = 128) {');
      for (let i = 0; i < n - 3; i++) {
        const k = i + 1;
        if (i % 5 === 0) lines.push(`  // stage ${k}: keep order stable`);
        else if (i % 3 === 0) lines.push(`  const part${k} = items.slice(${k * 10}, ${k * 10 + 10}).map((x) => x * ${k + 1});`);
        else lines.push(`  sink.write("row-${k}", part${k % 4 === 0 ? 0 : k - 1} || [], ${k});`);
      }
      lines.push('  return sink.flush();');
      lines.push('}');
    } else if (lang === 'py') {
      lines.push(`# generated pipeline step (${n} lines)`);
      lines.push('def process_batch(items, limit=128):');
      for (let i = 0; i < n - 2; i++) {
        const k = i + 1;
        if (i % 5 === 0) lines.push(`    # stage ${k}: keep order stable`);
        else if (i % 3 === 0) lines.push(`    part${k} = [x * ${k + 1} for x in items[${k * 3}:${k * 3 + 3}]]`);
        else lines.push(`    sink.write(f"row-${k}", part${k % 4 === 0 ? 0 : k - 1} or None, ${k})`);
      }
      lines.push('    return sink.flush()');
    } else {
      lines.push(`// generated pipeline step (${n} lines)`);
      lines.push('pub fn process_batch(items: &[i64], limit: usize) -> Vec<i64> {');
      for (let i = 0; i < n - 3; i++) {
        const k = i + 1;
        if (i % 5 === 0) lines.push(`    // stage ${k}: keep order stable`);
        else if (i % 3 === 0) lines.push(`    let part${k}: Vec<i64> = items.iter().map(|x| x * ${k + 1}).collect();`);
        else lines.push(`    sink.push(("row-${k}", part${k % 4 === 0 ? 1 : k - 1}.len(), ${k}));`);
      }
      lines.push('    sink');
      lines.push('}');
    }
    return { lang, source: lines.join('\n') };
  }
  const snip = rng.pick(CODE_SNIPPETS);
  // Every snippet may get an extra trailing comment line with a deterministic number.
  return { lang: snip.lang, source: snip.source };
}

function makeEmbed(rng, channel, msgNo) {
  const src = channel === 'unicode-zoo' ? rng.pick(ZOO_EMBEDS) : rng.pick(EMBED_TEMPLATES);
  const e = { title: src.title };
  if (src.description !== undefined) e.description = src.description;
  if (src.fields && (channel === 'unicode-zoo' || rng.chance(0.85))) e.fields = src.fields.map((f) => ({ name: f.name, value: f.value }));
  if (src.footer !== undefined && rng.chance(0.9)) e.footer = src.footer;
  return e;
}

function makeAttachments(rng, channel) {
  const count = rng.chance(0.78) ? 1 : rng.chance(0.7) ? 2 : 3;
  const out = [];
  const used = new Set();
  for (let i = 0; i < count; i++) {
    let a = rng.pick(ATTACHMENT_LIBRARY);
    if (used.has(a.name)) a = ATTACHMENT_LIBRARY[(ATTACHMENT_LIBRARY.indexOf(a) + 3 + i) % ATTACHMENT_LIBRARY.length];
    used.add(a.name);
    const copy = { name: a.name, mime: a.mime, size: a.size };
    if (a.mime.startsWith('image/')) { copy.width = a.width; copy.height = a.height; }
    out.push(copy);
  }
  return out;
}

export function generateCorpus(outDir, opts = {}) {
  const seed = opts.seed !== undefined ? opts.seed : CORPUS_SEED;
  const cycles = opts.cycles !== undefined ? opts.cycles : 50;
  const rng = new Rng(seed);
  const users = USERS.map((u) => ({ ...u }));
  const channels = CHANNELS.map((c) => ({ id: c.id, name: c.name, topic: c.topic }));
  const channelMap = new Map(channels.map((c) => [c.id, c]));
  const perChannel = new Map(channels.map((c) => [c.id, { records: [], msgNo: 0, lines: [] }]));

  const schedule = [];
  for (let cyc = 0; cyc < cycles; cyc++) {
    const block = [];
    for (const c of CHANNELS) for (let i = 0; i < c.weight; i++) block.push(c.id);
    schedule.push(...rng.shuffle(block));
  }

  const messages = [];
  for (let g = 0; g < schedule.length; g++) {
    const channel = schedule[g];
    const chState = perChannel.get(channel);
    const msgNo = chState.msgNo++;
    const kind = weightedPick(rng, KIND_WEIGHTS[channel]);
    let author;
    if (channel === 'announcements') author = rng.chance(0.5) ? BOT_ID : rng.pick(HUMAN_IDS);
    else if (rng.chance(0.025)) author = BOT_ID;
    else author = rng.pick(FOCUS[channel]);

    const msg = {
      id: `m${String(g + 1).padStart(6, '0')}`,
      channel,
      ts: BASE_TS + g * 1300 + rng.int(900) + (channel === 'dev' ? 2 : 0),
      author,
      kind,
    };

    const longOne = g % 37 === 0;
    if (longOne && (kind === 'plain' || kind === 'markdown')) {
      msg.text = longMessage(rng, channel);
      if (kind === 'markdown' && rng.chance(0.5)) msg.text = '**Long update** from the field:\n\n' + msg.text;
    } else if (kind === 'plain') {
      msg.text = randomPlainText(rng, channel, msgNo);
    } else if (kind === 'markdown') {
      msg.text = makeMarkdown(rng, users, channel, msgNo);
      if (msgNo % 29 === 0 && channel !== 'unicode-zoo') msg.text += '\n\n' + richZooText(rng, 1);
    } else if (kind === 'code') {
      const code = makeCode(rng, g + 1, channel);
      const cap = rng.pick(CODE_CAPTIONS);
      if (cap) msg.text = cap;
      msg.code = code;
    } else if (kind === 'embed') {
      if (rng.chance(0.25)) msg.text = rng.pick(['More details below.', 'Announcement 👇', 'Updated card:']);
      msg.embed = makeEmbed(rng, channel, msgNo);
    } else if (kind === 'attachment') {
      if (rng.chance(0.45)) msg.text = rng.pick(['Screenshot attached.', 'See the clip below 👀', 'Logs from the nightly run:', 'Here is the final version.', 'Can someone take a look?']);
      msg.attachments = makeAttachments(rng, channel);
    }

    // Replies: reference an earlier message in the same channel.
    const hist = chState.records;
    const replyProb = channel === 'unicode-zoo' ? 0.22 : 0.18;
    if (hist.length > 0 && rng.chance(replyProb)) {
      const back = rng.int(Math.min(hist.length, 80));
      msg.reply_to = hist[hist.length - 1 - back].id;
    }

    // Reactions (any kind).
    const reactProb = channel === 'unicode-zoo' ? 0.45 : channel === 'announcements' ? 0.3 : 0.34;
    if (rng.chance(reactProb)) {
      const pool = channel === 'unicode-zoo' && rng.chance(0.7) ? ZOO_EMOJI : EMOJI_POOL;
      const n = msgNo % 10 === 4 && channel === 'unicode-zoo' ? 7 : rng.range(1, 4);
      const chosen = rng.shuffle(pool).slice(0, n);
      const reactions = {};
      for (const e of chosen) reactions[e] = rng.chance(0.06) ? rng.range(120, 240) : rng.range(1, 28);
      msg.reactions = reactions;
    }

    // Flags.
    const flags = {};
    if (rng.chance(0.07)) flags.edited = true;
    if ((channel === 'announcements' && rng.chance(0.18)) || rng.chance(0.012)) flags.pinned = true;
    if (flags.edited || flags.pinned) msg.flags = flags;

    chState.records.push(msg);
    messages.push(msg);
    chState.lines.push(JSON.stringify(msg));
  }

  // Rebuild deterministic optional-key order: base fields already come first in insertion order,
  // and optionals were inserted in a stable order (text/code/embed/attachments/reply_to/reactions/flags).
  const lines = messages.map((m) => JSON.stringify(m));

  // Channel byte-range in the interleaved corpus (for stats only).
  const channelInfo = channels.map((c) => {
    const chLines = perChannel.get(c.id).lines;
    const bytes = Buffer.byteLength(chLines.join('\n') + '\n', 'utf8');
    const digest = createHash('sha256').update(chLines.join('\n') + '\n', 'utf8').digest('hex');
    return { id: c.id, messages: chLines.length, bytes, sha256: digest };
  });

  const messagesBuf = Buffer.from(lines.join('\n') + '\n', 'utf8');
  const sha256 = createHash('sha256').update(messagesBuf).digest('hex');
  const channelsJson = JSON.stringify(channels, null, 2) + '\n';
  const usersJson = JSON.stringify(users.map((u) => ({ id: u.id, handle: u.handle, bot: u.bot })), null, 2) + '\n';

  fs.mkdirSync(outDir, { recursive: true });
  fs.writeFileSync(path.join(outDir, 'channels.json'), channelsJson);
  fs.writeFileSync(path.join(outDir, 'users.json'), usersJson);
  fs.writeFileSync(path.join(outDir, 'messages.jsonl'), messagesBuf);

  const kinds = {};
  const features = {
    withReply: 0, withReactions: 0, withEmbed: 0, withAttachments: 0, withCode: 0,
    withMention: 0, withChannelRef: 0, withUnicodeNonAscii: 0, withWideChars: 0,
    withLongMessageOver512: 0, multiLineText: 0, editedFlags: 0, pinnedFlags: 0,
  };
  for (const m of messages) {
    kinds[m.kind] = (kinds[m.kind] || 0) + 1;
    if (m.reply_to) features.withReply++;
    if (m.reactions) features.withReactions++;
    if (m.embed) features.withEmbed++;
    if (m.attachments) features.withAttachments++;
    if (m.code) features.withCode++;
    const txt = m.text || '';
    if (/<@!?u_[a-z]+>/.test(txt)) features.withMention++;
    if (/<#[a-z0-9_-]+>/.test(txt)) features.withChannelRef++;
    if (/[^\x00-\x7f]/.test(txt)) features.withUnicodeNonAscii++;
    let hasWide = false;
    const wideProbe = txt + JSON.stringify(m.embed || '') + JSON.stringify(m.attachments || '');
    for (const ch of wideProbe) if (codePointWidth(ch.codePointAt(0)) === 2) { hasWide = true; break; }
    if (hasWide) features.withWideChars++;
    if (txt.length > 512) features.withLongMessageOver512++;
    if (txt.includes('\n')) features.multiLineText++;
    if (m.flags && m.flags.edited) features.editedFlags++;
    if (m.flags && m.flags.pinned) features.pinnedFlags++;
  }

  const manifest = {
    schema: 'ozma-discord-bench-corpus/1',
    generator: 'src/corpus/gen_corpus.mjs',
    seed: { decimal: seed >>> 0, hex: '0x' + (seed >>> 0).toString(16) },
    cycles,
    generatedOrder: schedule,
    messages: messages.length,
    messagesBytes: messagesBuf.length,
    sha256: {
      'messages.jsonl': sha256,
      'channels.json': createHash('sha256').update(channelsJson).digest('hex'),
      'users.json': createHash('sha256').update(usersJson).digest('hex'),
    },
    channels: channelInfo,
    kinds,
    features,
  };
  delete manifest.generatedOrder;
  fs.writeFileSync(path.join(outDir, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n');
  return manifest;
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const outDir = process.argv[2] ? path.resolve(process.argv[2]) : path.join(HERE, 'corpus');
  const manifest = generateCorpus(outDir);
  process.stdout.write(JSON.stringify({
    outDir,
    messages: manifest.messages,
    bytes: manifest.messagesBytes,
    sha256: manifest.sha256['messages.jsonl'],
    channels: manifest.channels.map((c) => ({ id: c.id, messages: c.messages, bytes: c.bytes })),
    kinds: manifest.kinds,
    features: manifest.features,
  }, null, 2) + '\n');
}
