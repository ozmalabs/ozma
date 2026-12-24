import path from 'node:path';
import { fromApp } from './app.js';
import { fromHelper } from './helper.js';

const directBasename = path.basename('/fixture/index/a');
const directDirname = path.dirname('/fixture/index/b');
const appValues = fromApp('/fixture/app/a');
const helperValues = fromHelper('/fixture/helper/a');

process.stdout.write(
  JSON.stringify({
    directBasename,
    directDirname,
    appValues,
    helperValues,
  }) + '\n'
);
