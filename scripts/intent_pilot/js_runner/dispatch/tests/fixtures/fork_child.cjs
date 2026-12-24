const path = require('node:path');
process.send(
  {
    basename: path.basename('/child/a/b'),
    dirname: path.dirname('//child/a/b'),
    argv1: process.argv[1],
  },
  () => {
    process.disconnect();
  }
);
