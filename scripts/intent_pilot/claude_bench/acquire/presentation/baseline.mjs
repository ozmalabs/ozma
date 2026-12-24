// Baseline host: retains every message, parsed code block, highlight token,
// wrapped layout row and the full rendered transcript as JS strings/objects.

import {
  DEFAULT_COLS,
  DEFAULT_ROWS,
  DEFAULT_TAB_WIDTH,
  buildViewport,
  countLines,
  layoutLine,
  makeViewportRow,
  normalizeGlobalLine,
  normalizeScrollArgs,
  renderRow,
  sha256Text,
  tokensForLine,
  validateHostDimensions,
  validateTurn,
} from "./core.mjs";

function parseAssistant(assistant) {
  const assistantLines = assistant.split("\n");
  const codeBlocks = [];
  const lines = [];
  let inCode = false;
  let block = null;
  for (let index = 0; index < assistantLines.length; index += 1) {
    const raw = assistantLines[index];
    if (raw.startsWith("```")) {
      lines.push({ raw, kind: "fence" });
      if (!inCode) {
        inCode = true;
        block = {
          language: raw.slice(3).trim(),
          fenceStartLine: index,
          fenceEndLine: -1,
          codeLines: [],
        };
      } else {
        inCode = false;
        block.fenceEndLine = index;
        block.text = block.codeLines.join("\n");
        block.lineCount = block.codeLines.length;
        codeBlocks.push(block);
        block = null;
      }
    } else if (inCode) {
      lines.push({ raw, kind: "code" });
      block.codeLines.push(raw);
    } else {
      lines.push({ raw, kind: "text" });
    }
  }
  return { assistantLines, lines, codeBlocks };
}

export class BaselineHost {
  constructor(options = {}) {
    const rows = options.rows ?? DEFAULT_ROWS;
    const cols = options.cols ?? DEFAULT_COLS;
    const tabWidth = options.tabWidth ?? DEFAULT_TAB_WIDTH;
    validateHostDimensions(rows, cols, tabWidth);
    this.rows = rows;
    this.cols = cols;
    this.tabWidth = tabWidth;
    this.turns = [];
    this.totalLines = 0;
    this.transcript = "";
    this.retained = {
      messages: 0,
      codeBlocks: 0,
      codeBlockChars: 0,
      tokens: 0,
      layoutRows: 0,
      renderedRows: 0,
    };
  }

  get turnCount() {
    return this.turns.length;
  }

  appendTurn(input) {
    const turn = validateTurn(input, this.turns.length);
    const startGlobalLine = this.totalLines;
    const parsed = parseAssistant(turn.assistant);
    if (parsed.lines.length !== countLines(turn.assistant)) {
      throw new Error("baseline line count mismatch");
    }
    const logicalLines = [
      { raw: `> ${turn.user}`, kind: "user" },
      ...parsed.lines,
    ];
    const lines = new Array(logicalLines.length);
    let tokenCount = 0;
    let layoutRowCount = 0;
    let renderedRowCount = 0;
    let turnRendered = "";
    for (let localLine = 0; localLine < logicalLines.length; localLine += 1) {
      const { raw, kind } = logicalLines[localLine];
      const tokens = tokensForLine(raw, kind);
      const layout = layoutLine(raw, this.cols, this.tabWidth);
      const renderedRows = new Array(layout.rows.length);
      for (let rowIndex = 0; rowIndex < layout.rows.length; rowIndex += 1) {
        const row = layout.rows[rowIndex];
        renderedRows[rowIndex] = renderRow(
          raw,
          tokens,
          row,
          this.tabWidth,
          true,
        ).text;
      }
      tokenCount += tokens.length;
      layoutRowCount += layout.rows.length;
      renderedRowCount += renderedRows.length;
      lines[localLine] = {
        turn: turn.turn,
        localLine,
        raw,
        kind,
        tokens,
        layout,
        renderedRows,
      };
      if (turnRendered.length > 0 || localLine > 0) turnRendered += "\n";
      turnRendered += renderedRows.join("\n");
    }
    const lineCount = lines.length;
    this.turns.push({
      turn: turn.turn,
      user: turn.user,
      assistant: turn.assistant,
      startGlobalLine,
      lineCount,
      codeBlocks: parsed.codeBlocks,
      lines,
    });
    this.totalLines += lineCount;
    if (this.transcript.length > 0) this.transcript += "\n";
    this.transcript += turnRendered;
    this.retained.messages += 1;
    this.retained.codeBlocks += parsed.codeBlocks.length;
    for (const block of parsed.codeBlocks) {
      this.retained.codeBlockChars += block.text.length;
    }
    this.retained.tokens += tokenCount;
    this.retained.layoutRows += layoutRowCount;
    this.retained.renderedRows += renderedRowCount;
  }

  scrollTo(turnIndex, lineIndex) {
    const { turn, line } = normalizeScrollArgs(
      this.turns.length,
      turnIndex,
      lineIndex,
    );
    const turnRecord = this.turns[turn];
    const localLine = Math.min(line, turnRecord.lineCount - 1);
    const startGlobalLine = turnRecord.startGlobalLine + localLine;
    return this.viewportAt(turn, localLine, startGlobalLine);
  }

  scrollGlobal(globalLine) {
    const clamped = normalizeGlobalLine(this.totalLines, globalLine);
    let low = 0;
    let high = this.turns.length - 1;
    while (low < high) {
      const mid = Math.floor((low + high + 1) / 2);
      if (this.turns[mid].startGlobalLine <= clamped) low = mid;
      else high = mid - 1;
    }
    const turnRecord = this.turns[low];
    const localLine = clamped - turnRecord.startGlobalLine;
    return this.viewportAt(low, localLine, clamped);
  }

  viewportAt(turnIndex, localLine, startGlobalLine) {
    const viewportRows = [];
    let currentTurn = turnIndex;
    let currentLocal = localLine;
    while (viewportRows.length < this.rows && currentTurn < this.turns.length) {
      const turnRecord = this.turns[currentTurn];
      while (
        currentLocal < turnRecord.lines.length &&
        viewportRows.length < this.rows
      ) {
        const line = turnRecord.lines[currentLocal];
        const rowsInLine = line.renderedRows.length;
        for (let rowIndex = 0; rowIndex < rowsInLine; rowIndex += 1) {
          if (viewportRows.length >= this.rows) break;
          const row = line.layout.rows[rowIndex];
          viewportRows.push(
            makeViewportRow(
              currentTurn,
              currentLocal,
              rowIndex,
              rowsInLine,
              line.kind,
              row,
              line.renderedRows[rowIndex],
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
      localLine,
      startGlobalLine,
      this.totalLines,
      this.rows,
      this.cols,
      viewportRows,
    );
  }

  fullTranscriptDigest() {
    return sha256Text(this.transcript);
  }

  retainedStats() {
    return {
      fullTranscriptChars: this.transcript.length,
      fullTranscriptBytes: Buffer.byteLength(this.transcript, "utf8"),
      ...this.retained,
    };
  }

  cacheStats() {
    return null;
  }

  diskStats() {
    return null;
  }

  close() {}
}
