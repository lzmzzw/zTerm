// Author: Liz
import type { IBufferLine, IDecoration, IMarker, Terminal } from "@xterm/xterm";

type TerminalSemanticRole =
  | "permissionType"
  | "permissionRead"
  | "permissionWrite"
  | "permissionExecute"
  | "permissionNone"
  | "attributeInfo"
  | "attributeWarning"
  | "attributeError"
  | "path"
  | "prompt"
  | "command"
  | "option"
  | "number"
  | "date"
  | "ip"
  | "url"
  | "success"
  | "info"
  | "warning"
  | "error";

export interface TerminalSemanticHighlight {
  end: number;
  role: TerminalSemanticRole;
  start: number;
}

type TerminalSemanticPalette = Record<TerminalSemanticRole, string>;

interface TerminalLineHighlightPalette {
  commandLineBackground: string;
  cursorLineBackground: string;
  selectionBackground: string;
  selectionForeground: string;
}

export const DIGE_BLACK_SEMANTIC_PALETTE: TerminalSemanticPalette = {
  permissionType: "#b267e6",
  permissionRead: "#6796e6",
  permissionWrite: "#cd9731",
  permissionExecute: "#f44747",
  permissionNone: "#A6E22E",
  attributeInfo: "#6796e6",
  attributeWarning: "#cd9731",
  attributeError: "#f44747",
  path: "#E6DB74",
  prompt: "#F92672",
  command: "#66D9EF",
  option: "#FD971F",
  number: "#AE81FF",
  date: "#A6E22E",
  ip: "#A6E22E",
  url: "#66D9EF",
  success: "#32CD32",
  info: "#6796e6",
  warning: "#cd9731",
  error: "#f44747",
};

export const DIGE_WHITE_SEMANTIC_PALETTE: TerminalSemanticPalette = {
  permissionType: "#b267e6",
  permissionRead: "#6796e6",
  permissionWrite: "#cd9731",
  permissionExecute: "#f44747",
  permissionNone: "#3CB371",
  attributeInfo: "#6796e6",
  attributeWarning: "#cd9731",
  attributeError: "#f44747",
  path: "#FF8C00",
  prompt: "#4B69C6",
  command: "#1E90FF",
  option: "#FD971F",
  number: "#DDA0DD",
  date: "#20B2AA",
  ip: "#20B2AA",
  url: "#1E90FF",
  success: "#32CD32",
  info: "#6796e6",
  warning: "#cd9731",
  error: "#f44747",
};

export const DIGE_BLACK_LINE_HIGHLIGHT_PALETTE: TerminalLineHighlightPalette = {
  commandLineBackground: "#272727",
  cursorLineBackground: "#303030",
  selectionBackground: "#606060",
  selectionForeground: "#F8F8F2",
};

export const DIGE_WHITE_LINE_HIGHLIGHT_PALETTE: TerminalLineHighlightPalette = {
  commandLineBackground: "#ececec",
  cursorLineBackground: "#e1e1e1",
  selectionBackground: "#c5c5c5",
  selectionForeground: "#333333",
};

export interface TerminalSemanticHighlighter {
  clear: () => void;
  dispose: () => void;
  refresh: () => void;
  setPalettes: (
    nextPalette: TerminalSemanticPalette,
    nextLinePalette: TerminalLineHighlightPalette,
  ) => void;
}

export function createTerminalSemanticHighlighter(
  terminal: Terminal,
  initialPalette: TerminalSemanticPalette,
  initialLinePalette: TerminalLineHighlightPalette = DIGE_BLACK_LINE_HIGHLIGHT_PALETTE,
  applicationMode = false,
): TerminalSemanticHighlighter {
  let palette = initialPalette;
  let linePalette = initialLinePalette;
  const highlightedLines = new Map<number, HighlightedTerminalLine>();
  let scheduledFrame: number | null = null;
  let trailingRefreshNeeded = false;
  let disposed = false;

  const scheduleRefresh = () => {
    if (disposed) return;
    if (scheduledFrame !== null) {
      trailingRefreshNeeded = true;
      return;
    }
    refresh();
    if (typeof window !== "undefined" && typeof window.requestAnimationFrame === "function") {
      scheduledFrame = window.requestAnimationFrame(() => {
        scheduledFrame = null;
        if (!disposed && trailingRefreshNeeded) {
          trailingRefreshNeeded = false;
          refresh();
        }
      });
    }
  };

  const writeDisposable = terminal.onWriteParsed(() => {
    trailingRefreshNeeded = false;
    refresh();
  });
  const scrollDisposable = terminal.onScroll(scheduleRefresh);
  const cursorDisposable = applicationMode ? null : terminal.onCursorMove(scheduleRefresh);

  function refresh() {
    // A TUI can move through many intermediate cursor positions within one frame.
    if (applicationMode && terminal.modes?.synchronizedOutputMode) return;
    const buffer = terminal.buffer.active;
    if (buffer.type !== "normal") {
      clear();
      return;
    }

    const firstLine = Math.max(0, buffer.viewportY);
    const lastLine = Math.min(buffer.length, firstLine + terminal.rows);
    retainVisibleLines(highlightedLines, firstLine, lastLine);
    const cursorLine = buffer.baseY + buffer.cursorY;
    for (let lineIndex = firstLine; lineIndex < lastLine; lineIndex += 1) {
      const bufferLine = buffer.getLine(lineIndex);
      if (!bufferLine) continue;
      const line = readTerminalLine(bufferLine, terminal.cols);
      const isCursorLine = lineIndex === cursorLine;
      const existing = highlightedLines.get(lineIndex);
      // Fast-path: check line + cursor signature BEFORE running 17+ semantic regexes!
      // In applicationMode, cursor-line background is disabled so cursor moves don't invalidate decorations.
      const signature = `${line.signature}\u0000${!applicationMode && isCursorLine ? "1" : "0"}`;
      if (existing?.signature === signature) continue;
      if (existing) disposeHighlightedLine(highlightedLines, lineIndex, existing);

      const highlights = findTerminalSemanticHighlights(line.text);
      // Readline uses default-color inverse video for pasted regions. Render both colors
      // with the selection palette; retain explicitly colored shell output unchanged.
      const backgroundColor = applicationMode || line.cells.some((cell) => !cell.defaultBackground)
        ? undefined
        : isCursorLine
        ? linePalette.cursorLineBackground
        : highlights.some((highlight) => highlight.role === "prompt")
          ? linePalette.commandLineBackground
          : undefined;

      const selectionCells = line.cells.filter((cell) => cell.selectionStyled);
      if (!backgroundColor && highlights.length === 0 && selectionCells.length === 0) continue;
      const marker = terminal.registerMarker(lineIndex - cursorLine);
      if (!marker) continue;
      const decorations: IDecoration[] = [];
      if (backgroundColor) {
        const decoration = terminal.registerDecoration({
          marker,
          x: 0,
          width: terminal.cols,
          backgroundColor,
          layer: "bottom",
        });
        if (decoration) decorations.push(decoration);
      }
      const decorationRanges: Array<{ color: string; width: number; x: number }> = [];
      for (const highlight of highlights) {
        for (const range of defaultForegroundRanges(line.cells, highlight.start, highlight.end)) {
          decorationRanges.push({ ...range, color: palette[highlight.role] });
        }
      }
      for (const range of mergeDecorationRanges(decorationRanges)) {
        const decoration = terminal.registerDecoration({
          marker,
          x: range.x,
          width: range.width,
          foregroundColor: range.color,
          layer: "bottom",
        });
        if (decoration) decorations.push(decoration);
      }
      for (const range of mergeDecorationRanges(selectionCells.map((cell) => ({
        x: cell.column, width: cell.width, color: linePalette.selectionForeground,
      })))) {
        const decoration = terminal.registerDecoration({
          marker, x: range.x, width: range.width,
          foregroundColor: range.color,
          backgroundColor: linePalette.selectionBackground,
          layer: "bottom",
        });
        if (decoration) decorations.push(decoration);
      }
      if (decorations.length === 0) {
        marker.dispose();
        continue;
      }
      highlightedLines.set(lineIndex, { decorations, marker, signature });
    }
  }

  function clear() {
    for (const line of highlightedLines.values()) disposeLine(line);
    highlightedLines.clear();
  }

  return {
    clear,
    dispose: () => {
      disposed = true;
      trailingRefreshNeeded = false;
      if (scheduledFrame !== null && typeof window !== "undefined" && typeof window.cancelAnimationFrame === "function") {
        window.cancelAnimationFrame(scheduledFrame);
        scheduledFrame = null;
      }
      writeDisposable.dispose();
      scrollDisposable.dispose();
      cursorDisposable?.dispose();
      clear();
    },
    refresh,
    setPalettes: (nextPalette, nextLinePalette) => {
      palette = nextPalette;
      linePalette = nextLinePalette;
      clear();
      refresh();
    },
  };
}

interface HighlightedTerminalLine {
  decorations: IDecoration[];
  marker: IMarker;
  signature: string;
}

interface TerminalLineCell {
  column: number;
  defaultForeground: boolean;
  defaultBackground: boolean;
  selectionStyled: boolean;
  textEnd: number;
  textStart: number;
  width: number;
}

function readTerminalLine(bufferLine: IBufferLine, columns: number) {
  const cells: TerminalLineCell[] = [];
  let text = "";
  const lastColumn = Math.min(bufferLine.length, columns);
  for (let column = 0; column < lastColumn; column += 1) {
    const cell = bufferLine.getCell(column);
    if (!cell || cell.getWidth() === 0) continue;
    const characters = cell.getChars() || " ";
    const textStart = text.length;
    text += characters;
    cells.push({
      column,
      defaultForeground: cell.isFgDefault() && cell.isBgDefault() && !cell.isInverse(),
      defaultBackground: cell.isBgDefault() && !cell.isInverse(),
      selectionStyled: cell.isFgDefault() && cell.isBgDefault() && Boolean(cell.isInverse()),
      textEnd: text.length,
      textStart,
      width: cell.getWidth(),
    });
  }
  const trimmedText = text.trimEnd();
  return {
    cells,
    signature: `${trimmedText}\u0000${cells.map((cell) => `${Number(cell.defaultForeground)}${Number(cell.defaultBackground)}${Number(cell.selectionStyled)}`).join("")}`,
    text: trimmedText,
  };
}

function defaultForegroundRanges(cells: TerminalLineCell[], start: number, end: number) {
  const ranges: Array<{ width: number; x: number }> = [];
  for (const cell of cells) {
    if (cell.textStart >= end || cell.textEnd <= start || !cell.defaultForeground) continue;
    const previous = ranges[ranges.length - 1];
    if (previous && previous.x + previous.width === cell.column) {
      previous.width += cell.width;
    } else {
      ranges.push({ x: cell.column, width: cell.width });
    }
  }
  return ranges;
}

function mergeDecorationRanges(ranges: Array<{ color: string; width: number; x: number }>) {
  const merged: Array<{ color: string; width: number; x: number }> = [];
  for (const range of ranges.sort((left, right) => left.x - right.x)) {
    const previous = merged[merged.length - 1];
    if (previous && previous.color === range.color && previous.x + previous.width === range.x) {
      previous.width += range.width;
    } else {
      merged.push({ ...range });
    }
  }
  return merged;
}

function retainVisibleLines(
  lines: Map<number, HighlightedTerminalLine>,
  firstLine: number,
  lastLine: number,
) {
  const retained = new Map<number, HighlightedTerminalLine>();
  for (const line of lines.values()) {
    const lineIndex = line.marker.line;
    if (line.marker.isDisposed || lineIndex < firstLine || lineIndex >= lastLine) {
      disposeLine(line);
      continue;
    }
    retained.set(lineIndex, line);
  }
  lines.clear();
  for (const [lineIndex, line] of retained) lines.set(lineIndex, line);
}

function disposeHighlightedLine(
  lines: Map<number, HighlightedTerminalLine>,
  lineIndex: number,
  line: HighlightedTerminalLine,
) {
  disposeLine(line);
  lines.delete(lineIndex);
}

function disposeLine(line: HighlightedTerminalLine) {
  line.decorations.forEach((decoration) => decoration.dispose());
  line.marker.dispose();
}

const MONTH = "(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Sept|Oct|Nov|Dec)";
const URL_REGEX = /\b(?:https?|ftps?|file|scp|sftp):\/\/[^\s<>'"]+[^\s<>'".,;:!?)]/gi;
const IP_REGEX = /\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b/g;
const MONTH_DATE_REGEX = new RegExp(`\\b${MONTH}\\s+\\d{1,2}\\s+(?:\\d{1,2}:\\d{2}(?::\\d{2})?|\\d{4})\\b`, "gi");
const ISO_DATE_REGEX = /\b\d{4}[/-]\d{1,2}[/-]\d{1,2}\b/g;
const SHORT_DATE_REGEX = /\b\d{1,2}[/-]\d{1,2}[/-]\d{2,4}\b/g;
const TIME_REGEX = /\b\d{1,2}:\d{2}(?::\d{2})?(?:\.\d+)?(?:\s+(?:AM|PM|GMT))?\b/gi;
const DIR_REGEX = /<DIR>/gi;
const SUCCESS_REGEX = /\b(?:success(?:ful(?:ly)?)?|passed|pass|supported|valid|yes|ok)\b/gi;
const WARNING_REGEX = /\b(?:warning|warn|closed|exited|debug|disconnected|skipped|stopped|terminated)\b/gi;
const ERROR_REGEX = /\b(?:bad|cannot|denied|deprecated|disabled|errors?|failed|fail|failure|incorrect|invalid|refused|unknown|unsupported|wrong)\b/gi;
const INFO_REGEX = /\b(?:access|authentication|connection|disconnection|info|login|operation|password|permission)\b/gi;
const WIN_PATH_REGEX = /\b[A-Za-z]:[\\/][^\s<>"|?*]+/g;
const OPTION_REGEX = /(?:^|\s)([-/]{1,2}[A-Za-z][\w-]*)\b/g;
const NUMBER_REGEX = /(?<![\w.-])\d+(?:\.\d+)*%?(?![\w-])/g;

export function findTerminalSemanticHighlights(line: string): TerminalSemanticHighlight[] {
  const highlights: TerminalSemanticHighlight[] = [];

  addUnixPermissions(line, highlights);
  addPowerShellAttributes(line, highlights);
  addShellPrompt(line, highlights);
  addMatches(line, URL_REGEX, "url", highlights);
  addMatches(line, IP_REGEX, "ip", highlights);
  addMatches(line, MONTH_DATE_REGEX, "date", highlights);
  addMatches(line, ISO_DATE_REGEX, "date", highlights);
  addMatches(line, SHORT_DATE_REGEX, "date", highlights);
  addMatches(line, TIME_REGEX, "date", highlights);
  addMatches(line, DIR_REGEX, "info", highlights);
  addMatches(line, SUCCESS_REGEX, "success", highlights);
  addMatches(line, WARNING_REGEX, "warning", highlights);
  addMatches(line, ERROR_REGEX, "error", highlights);
  addMatches(line, INFO_REGEX, "info", highlights);
  addMatches(line, WIN_PATH_REGEX, "path", highlights);
  addCapturedMatches(line, OPTION_REGEX, 1, "option", highlights);
  addMatches(line, NUMBER_REGEX, "number", highlights);

  return highlights.sort((left, right) => left.start - right.start || left.end - right.end);
}

function addUnixPermissions(line: string, highlights: TerminalSemanticHighlight[]) {
  const match =
    /(?:^|\s)([bcdlps?-][r-][w-][xsStT-][r-][w-][xsStT-][r-][w-][xsStT-][.+]?)(?=\s)/.exec(line);
  if (!match) return;
  const start = match.index + match[0].indexOf(match[1]);
  Array.from(match[1]).forEach((character, index) => {
    const role =
      index === 0 && character !== "-"
        ? "permissionType"
        : character === "r"
          ? "permissionRead"
          : character === "w"
            ? "permissionWrite"
            : /[xsStT]/.test(character)
              ? "permissionExecute"
              : "permissionNone";
    addHighlight(highlights, { start: start + index, end: start + index + 1, role });
  });
}

function addPowerShellAttributes(line: string, highlights: TerminalSemanticHighlight[]) {
  const match = /^([d-][darhsl-]{5,6})(?=\s)/i.exec(line);
  if (!match) return;
  Array.from(match[1]).forEach((character, index) => {
    const normalized = character.toLowerCase();
    const role =
      normalized === "d" || normalized === "l"
        ? "attributeWarning"
        : normalized === "a" || normalized === "s"
          ? "attributeInfo"
          : normalized === "h" || normalized === "r"
            ? "attributeError"
            : "permissionNone";
    addHighlight(highlights, { start: index, end: index + 1, role });
  });
}

function addShellPrompt(line: string, highlights: TerminalSemanticHighlight[]) {
  const windowsPrompt = /^(?:PS\s+)?([A-Za-z]:[\\/][^>\r\n]*)(>)[ \t]*([A-Za-z][\w.-]*)?/.exec(line);
  if (windowsPrompt) {
    addCapture(line, windowsPrompt, 1, "path", highlights);
    addCapture(line, windowsPrompt, 2, "prompt", highlights);
    addCapture(line, windowsPrompt, 3, "command", highlights);
    return;
  }

  const posixPrompt = /^(?:\[[^\]]+\]\s*)?(?:[^@#$%\r\n]*@[^#$%\r\n]*)?([#$%])[ \t]*([A-Za-z_][\w.-]*)?/.exec(line);
  if (!posixPrompt) return;
  addCapture(line, posixPrompt, 1, "prompt", highlights);
  addCapture(line, posixPrompt, 2, "command", highlights);
}

function addMatches(
  line: string,
  pattern: RegExp,
  role: TerminalSemanticRole,
  highlights: TerminalSemanticHighlight[],
) {
  for (const match of line.matchAll(pattern)) {
    if (match.index === undefined || !match[0]) continue;
    addHighlight(highlights, { start: match.index, end: match.index + match[0].length, role });
  }
}

function addCapturedMatches(
  line: string,
  pattern: RegExp,
  captureIndex: number,
  role: TerminalSemanticRole,
  highlights: TerminalSemanticHighlight[],
) {
  for (const match of line.matchAll(pattern)) {
    addCapture(line, match, captureIndex, role, highlights);
  }
}

function addCapture(
  _line: string,
  match: RegExpMatchArray | RegExpExecArray,
  captureIndex: number,
  role: TerminalSemanticRole,
  highlights: TerminalSemanticHighlight[],
) {
  const value = match[captureIndex];
  if (!value || match.index === undefined) return;
  let captureStart = 0;
  for (let index = 1; index < captureIndex; index += 1) {
    const precedingCapture = match[index];
    if (!precedingCapture) continue;
    const nextStart = match[0].indexOf(precedingCapture, captureStart);
    if (nextStart >= 0) captureStart = nextStart + precedingCapture.length;
  }
  const relativeStart = match[0].indexOf(value, captureStart);
  if (relativeStart < 0) return;
  addHighlight(highlights, {
    start: match.index + relativeStart,
    end: match.index + relativeStart + value.length,
    role,
  });
}

function addHighlight(highlights: TerminalSemanticHighlight[], candidate: TerminalSemanticHighlight) {
  const overlaps = highlights.some(
    (highlight) => candidate.start < highlight.end && candidate.end > highlight.start,
  );
  if (!overlaps) highlights.push(candidate);
}
