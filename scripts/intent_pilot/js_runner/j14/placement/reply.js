function reply(turn, lines) {
  if (arguments.length !== 2 || typeof turn !== 'number' || typeof lines !== 'number')
    throw new TypeError('expected two numbers');
  if (!Number.isInteger(turn) || !Number.isInteger(lines) ||
      turn < 0 || turn > 9999 || lines < 0 || lines > 1000)
    throw new RangeError('outside reply bounds');
  const parts = new Array(lines);
  for (let j = 0; j < lines; j++) {
    parts[j] = `const record_${turn}_${j} = {name:"sample", count:${j * 13}};\n`;
  }
  return '```ts\n' + parts.join('') + '```\nENDREPLY' + String(turn).padStart(4, '0');
}
