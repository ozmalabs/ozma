// Deterministic long-context terminal workload, shaped like acquire/terminal.py.

export const DEFAULT_TURNS = 650;
export const DEFAULT_LINES = 1000;

export const pad4 = (value) => String(value).padStart(4, "0");

export function userLine(turn) {
  return `CTXMARK_${pad4(turn)} generate a sample`;
}

export function responseText(turn, lines = DEFAULT_LINES) {
  const end = `ENDREPLY${pad4(turn)}`;
  if (turn === 0) return end;
  let body = "```ts\n";
  for (let j = 0; j < lines; j += 1) {
    body += `const record_${turn}_${j} = {name:"sample", count:${j * 13}};\n`;
  }
  return `${body}\`\`\`\n${end}`;
}

export function makeTurn(turn, lines = DEFAULT_LINES) {
  return {
    turn,
    user: userLine(turn),
    assistant: responseText(turn, lines),
  };
}

export function* generateTurns(turns = DEFAULT_TURNS, lines = DEFAULT_LINES) {
  for (let turn = 0; turn < turns; turn += 1) {
    yield makeTurn(turn, lines);
  }
}
