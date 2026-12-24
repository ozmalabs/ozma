import path from 'node:path';

export function fromHelper(value) {
  return [path.basename(value), path.dirname(value)];
}
