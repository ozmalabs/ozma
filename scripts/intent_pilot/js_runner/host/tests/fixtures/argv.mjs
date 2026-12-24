import { realpathSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

let exe = null;
try {
  exe = realpathSync('/proc/self/exe');
} catch {}

console.log(
  JSON.stringify({
    argv0EqualsExecPath: process.argv[0] === process.execPath,
    exeEqualsExecPath: exe === process.execPath,
    entry: fileURLToPath(import.meta.url),
    arg1: process.argv[1],
    args: process.argv.slice(2),
    execArgv: process.execArgv,
    cwd: process.cwd(),
  })
);
