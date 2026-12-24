import path from 'node:path';

export function viaHelper(value) {
  return [path.basename(value), path.dirname(value)];
}
