"""Check width parity with the published implementation, including UTF-16 edges."""

import argparse
import json
import subprocess
import tempfile
from pathlib import Path

import view

JS = r'''
import {cellWidth as base} from './base/TARGET';
import {cellWidth as indexed} from './indexed/TARGET';
for(let i=0;i<=0x10ffff;i++) {
  const s=String.fromCodePoint(i);
  if(base(s)!==indexed(s)) throw new Error(String(i));
}
const lines=['+  const value = items[42];','- café e\u0301 表示 🐈', '👩‍💻\ud800.\udc00', ' '.repeat(100), 'x'.repeat(180)];
for(const s of lines) if(base(s)!==indexed(s)) throw new Error(s);
const measure=fn=>{
  const start=performance.now();let count=0;
  for(let i=0;i<10000;i++) for(const s of lines) count+=fn(s);
  return {ms:performance.now()-start,count};
};
const samples={base:[],indexed:[]};
const ref=measure(base).count;measure(indexed);
for(let i=0;i<12;i++) {
  for(const arm of i%2?['base','indexed']:['indexed','base']) {
    const result=measure(arm==='base'?base:indexed);
    if(result.count!==ref) throw new Error('mismatch');
    samples[arm].push(result.ms);
  }
}
console.log(JSON.stringify({runtime:Bun.version,codepoints:0x110000,lines:lines.length,iterations:10000,samples}));
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repo', type=Path, required=True)
    parser.add_argument('--bun', default='bun')
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for label in ['base', 'indexed']:
            subprocess.run(['git', 'clone', '--quiet', '--local', args.repo.resolve(), root / label], check=True)
        view.apply(root / 'indexed')
        script = root / 'width.ts'
        script.write_text(JS.replace('TARGET', view.TARGET_REL.as_posix()))
        result = json.loads(subprocess.check_output([args.bun, script], cwd=root, timeout=120))
        Path(__file__).with_name('view-check.json').write_text(json.dumps(result, indent=2) + '\n')


if __name__ == '__main__':
    main()
