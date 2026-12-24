const addonPath = process.argv[2];
const addonModule = { exports: {} };
process.dlopen(addonModule, addonPath);
const addon = addonModule.exports;

function call(name, args) {
  try {
    const value = addon[name](...args);
    return { ok: value, units: typeof value === 'string' ? Array.from(value, (c) => c.charCodeAt(0)) : null };
  } catch (error) {
    return { error: { name: error.name, message: error.message } };
  }
}

const initial = addon.getStats();
const first = call('basename', ['/a/b']);
const second = call('dirname', ['//a/b']);
const third = call('basename', ['']);
const invalid = {
  noArgsBasename: call('basename', []),
  numberBasename: call('basename', [1]),
  suffixBasename: call('basename', ['/a/b', '/b']),
  tooLongBasename: call('basename', ['x'.repeat(4097)]),
  noArgsDirname: call('dirname', []),
  objectDirname: call('dirname', [{}]),
  extraDirname: call('dirname', ['/a/b', 'x']),
  tooLongDirname: call('dirname', ['/'.repeat(4097)]),
};
const final = addon.getStats();
process.stdout.write(
  JSON.stringify({
    exports: Object.keys(addon).sort(),
    initial,
    first,
    second,
    third,
    invalid,
    final,
    basenameLength: addon.basename.length,
    dirnameLength: addon.dirname.length,
  }) + '\n'
);
