// Deterministic long-session workload extended with a per-worker session
// marker. The CTXMARK_#### / ENDREPLY#### shape and 1,000-line TypeScript
// reply body match acquire/presentation/workload.mjs.

export const DEFAULT_TURNS = 650;
export const DEFAULT_LINES = 1000;

export const pad4 = (value) => String(value).padStart(4, "0");

export function validateSession(session) {
  if (typeof session !== "string" || !/^[A-Za-z0-9_-]{1,64}$/.test(session)) {
    throw new RangeError("session must match /^[A-Za-z0-9_-]{1,64}$/");
  }
  return session;
}

export function sessionMarker(session) {
  return `SESSIONMARK_${validateSession(session)}`;
}

export function userLine(session, turn) {
  return `CTXMARK_${pad4(turn)} ${sessionMarker(session)} generate a sample`;
}

export function responseText(session, turn, lines = DEFAULT_LINES) {
  const marker = sessionMarker(session);
  const end = `ENDREPLY${pad4(turn)}`;
  if (turn === 0) return `${end} ${marker}`;
  let body = "```ts\n";
  for (let j = 0; j < lines; j += 1) {
    body += `const record_${turn}_${j} = {name:"sample", count:${j * 13}};\n`;
  }
  return `${body}\`\`\`\n${end} ${marker}`;
}

export function makeTurn(session, turn, lines = DEFAULT_LINES) {
  return {
    turn,
    user: userLine(session, turn),
    assistant: responseText(session, turn, lines),
  };
}

export function expectedCounts(turn, lines = DEFAULT_LINES) {
  if (turn === 0) {
    return { assistantLines: 1, logicalLines: 2, codeLines: 0 };
  }
  return { assistantLines: lines + 3, logicalLines: lines + 4, codeLines: lines };
}
