import path from 'node:path';

export function fromApp(value) {
  return [path.basename(value), path.dirname(value)];
}
