function synthetic_reply(turn, lines) {
  let result = '```ts\n';
  for (let j = 0; j < lines; j++) {
    result += `const record_${turn}_${j} = {name:"sample", count:${j * 13}};\n`;
  }
  return result + '```\nENDREPLY' + String(turn).padStart(4, '0');
}
