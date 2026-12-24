import path from 'node:path';
import { viaHelper } from './helper.mjs';

const directBasename = path.basename('/direct/a/b');
const directDirname = path.dirname('//direct/a/b');
const transitive = viaHelper('/helper/a/b');
process.stdout.write(
  JSON.stringify({ directBasename, directDirname, transitive }) + '\n'
);
