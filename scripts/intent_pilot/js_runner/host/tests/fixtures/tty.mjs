const snap = () => ({
  stdinTTY: Boolean(process.stdin.isTTY),
  stdoutTTY: Boolean(process.stdout.isTTY),
  stderrTTY: Boolean(process.stderr.isTTY),
  cols: process.stdout.columns ?? null,
  rows: process.stdout.rows ?? null,
  rawSupported: typeof process.stdin.setRawMode === 'function',
  term: process.env.TERM ?? null,
});

if (!process.stdout.isTTY) {
  process.stdout.write(
    `TTY_RESULT ${JSON.stringify({ mode: 'pipe', ...snap() })}\n`
  );
  process.exit(0);
}

const initial = snap();
let resized = null;
process.stdout.on('resize', () => {
  resized = { cols: process.stdout.columns ?? null, rows: process.stdout.rows ?? null };
  process.stdout.write(`TTY_RESIZE ${JSON.stringify(resized)}\n`);
});

process.stdout.write(
  `TTY_READY ${JSON.stringify({ mode: 'tty', ...initial })}\n`
);
process.stdin.setRawMode(true);
process.stdin.resume();
process.stdin.once('data', (chunk) => {
  const raw = chunk.toString('utf8');
  process.stdin.setRawMode(false);
  process.stdin.pause();
  const final = snap();
  process.stdout.write(
    `TTY_DONE ${JSON.stringify({ input: raw, initial, resized, final, rawAfter: true })}\n`
  );
  process.exit(0);
});
