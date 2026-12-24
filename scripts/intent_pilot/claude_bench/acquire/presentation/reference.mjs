// Independent direct reference for sampled viewports. It regenerates only the
// requested turn(s) from the deterministic workload and uses the shared pure
// text functions, bypassing both hosts and all caches.

import {
  DEFAULT_TAB_WIDTH,
  buildViewport,
  layoutLine,
  makeViewportRow,
  normalizeScrollArgs,
  renderRow,
  tokensForLine,
} from "./core.mjs";
import { responseText, userLine } from "./workload.mjs";

export function referenceTurnLineCount(turn, lines) {
  return turn === 0 ? 2 : lines + 4;
}

export function referenceStartGlobalLine(turn, lines) {
  return turn === 0 ? 0 : 2 + (turn - 1) * (lines + 4);
}

export function referenceTotalLines(turnCount, lines) {
  if (turnCount <= 0) return 0;
  return 2 + Math.max(0, turnCount - 1) * (lines + 4);
}

function logicalLinesForTurn(turn, lines) {
  const assistant = responseText(turn, lines);
  const assistantLines = assistant.split("\n");
  const logical = [{ raw: `> ${userLine(turn)}`, kind: "user" }];
  let inCode = false;
  for (const raw of assistantLines) {
    if (raw.startsWith("```")) {
      logical.push({ raw, kind: "fence" });
      inCode = !inCode;
    } else {
      logical.push({ raw, kind: inCode ? "code" : "text" });
    }
  }
  return logical;
}

export function referenceViewport(options) {
  const {
    turnCount,
    lines,
    rows,
    cols,
    tabWidth = DEFAULT_TAB_WIDTH,
    turn,
    line,
  } = options;
  const normalized = normalizeScrollArgs(turnCount, turn, line);
  const requestedTurn = normalized.turn;
  const requestedLocal = Math.min(
    normalized.line,
    referenceTurnLineCount(requestedTurn, lines) - 1,
  );
  const startGlobalLine =
    referenceStartGlobalLine(requestedTurn, lines) + requestedLocal;
  const viewportRows = [];
  for (
    let currentTurn = requestedTurn;
    currentTurn < turnCount && viewportRows.length < rows;
    currentTurn += 1
  ) {
    const logical = logicalLinesForTurn(currentTurn, lines);
    const startLocal = currentTurn === requestedTurn ? requestedLocal : 0;
    for (
      let localLine = startLocal;
      localLine < logical.length && viewportRows.length < rows;
      localLine += 1
    ) {
      const { raw, kind } = logical[localLine];
      const tokens = tokensForLine(raw, kind);
      const layout = layoutLine(raw, cols, tabWidth);
      const rowsInLine = layout.rows.length;
      for (let rowIndex = 0; rowIndex < rowsInLine; rowIndex += 1) {
        if (viewportRows.length >= rows) break;
        const row = layout.rows[rowIndex];
        const renderedText = renderRow(
          raw,
          tokens,
          row,
          tabWidth,
          true,
        ).text;
        viewportRows.push(
          makeViewportRow(
            currentTurn,
            localLine,
            rowIndex,
            rowsInLine,
            kind,
            row,
            renderedText,
          ),
        );
      }
    }
  }
  return buildViewport(
    requestedTurn,
    requestedLocal,
    startGlobalLine,
    referenceTotalLines(turnCount, lines),
    rows,
    cols,
    viewportRows,
  );
}
