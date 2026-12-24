// Independent direct viewport renderer for session-marked workload turns. It
// regenerates turns from workload_ext and calls the shared pure text pipeline,
// bypassing all three hosts, transcript stores and host caches. It caches only
// the two most recently generated reference turns to avoid re-splitting a turn
// for each viewport during a full sweep.

import { createHash } from "node:crypto";

import {
  DEFAULT_TAB_WIDTH,
  buildViewport,
  canonicalViewport,
  layoutLine,
  makeViewportRow,
  normalizeGlobalLine,
  renderRow,
  tokensForLine,
} from "../presentation/core.mjs";
import { responseText, userLine } from "./workload_ext.mjs";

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

function locateTurn(turnCount, lines, globalLine) {
  let low = 0;
  let high = turnCount - 1;
  while (low < high) {
    const mid = Math.floor((low + high + 1) / 2);
    if (referenceStartGlobalLine(mid, lines) <= globalLine) low = mid;
    else high = mid - 1;
  }
  return low;
}

export function createReferenceRenderer({ session, turnCount, lines, rows, cols, tabWidth = DEFAULT_TAB_WIDTH }) {
  const cache = new Map();
  function logicalLinesForTurn(turn) {
    const hit = cache.get(turn);
    if (hit !== undefined) {
      cache.delete(turn);
      cache.set(turn, hit);
      return hit;
    }
    const assistant = responseText(session, turn, lines);
    const logical = [{ raw: `> ${userLine(session, turn)}`, kind: "user" }];
    let inCode = false;
    for (const raw of assistant.split("\n")) {
      if (raw.startsWith("```")) {
        logical.push({ raw, kind: "fence" });
        inCode = !inCode;
      } else {
        logical.push({ raw, kind: inCode ? "code" : "text" });
      }
    }
    cache.set(turn, logical);
    while (cache.size > 2) cache.delete(cache.keys().next().value);
    return logical;
  }

  function viewportAtGlobal(globalLine) {
    const totalLines = referenceTotalLines(turnCount, lines);
    const clamped = normalizeGlobalLine(totalLines, globalLine);
    const turnIndex = locateTurn(turnCount, lines, clamped);
    const localStart = clamped - referenceStartGlobalLine(turnIndex, lines);
    const viewportRows = [];
    let currentTurn = turnIndex;
    let currentLocal = localStart;
    while (viewportRows.length < rows && currentTurn < turnCount) {
      const logical = logicalLinesForTurn(currentTurn);
      while (currentLocal < logical.length && viewportRows.length < rows) {
        const { raw, kind } = logical[currentLocal];
        const tokens = tokensForLine(raw, kind);
        const layout = layoutLine(raw, cols, tabWidth);
        const rowsInLine = layout.rows.length;
        for (let rowIndex = 0; rowIndex < rowsInLine; rowIndex += 1) {
          if (viewportRows.length >= rows) break;
          const row = layout.rows[rowIndex];
          const renderedText = renderRow(raw, tokens, row, tabWidth, true).text;
          viewportRows.push(
            makeViewportRow(
              currentTurn,
              currentLocal,
              rowIndex,
              rowsInLine,
              kind,
              row,
              renderedText,
            ),
          );
        }
        currentLocal += 1;
      }
      currentTurn += 1;
      currentLocal = 0;
    }
    return buildViewport(
      turnIndex,
      localStart,
      clamped,
      totalLines,
      rows,
      cols,
      viewportRows,
    );
  }

  return { viewportAtGlobal, totalLines: referenceTotalLines(turnCount, lines) };
}

export function createViewportHasher() {
  return createHash("sha256");
}

export function hashViewport(hash, viewport) {
  hash.update(JSON.stringify(canonicalViewport(viewport)));
  hash.update("\n");
}

export function fullSweepReference({ session, turnCount, lines, rows, cols, tabWidth = DEFAULT_TAB_WIDTH }) {
  const renderer = createReferenceRenderer({ session, turnCount, lines, rows, cols, tabWidth });
  const totalLines = renderer.totalLines;
  const hash = createViewportHasher();
  const started = Number(process.hrtime.bigint()) / 1e6;
  let viewportCount = 0;
  let coveredRows = 0;
  let allLinesCovered = true;
  for (let globalLine = 0; globalLine < totalLines; globalLine += rows) {
    const viewport = renderer.viewportAtGlobal(globalLine);
    hashViewport(hash, viewport);
    viewportCount += 1;
    coveredRows += viewport.lines.length;
    if (viewport.lines.length !== Math.min(rows, totalLines - globalLine)) {
      allLinesCovered = false;
    }
  }
  const elapsedMs = Number(process.hrtime.bigint()) / 1e6 - started;
  return {
    digest: hash.digest("hex"),
    totalLines,
    viewportCount,
    stepRows: rows,
    coveredRows,
    allLinesCovered: allLinesCovered && coveredRows === totalLines,
    elapsedMs,
  };
}
