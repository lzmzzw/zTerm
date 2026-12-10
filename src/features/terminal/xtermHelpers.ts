// Author: Liz
import type { Terminal } from "@xterm/xterm";

import {
  DIGE_BLACK_LINE_HIGHLIGHT_PALETTE,
  DIGE_BLACK_SEMANTIC_PALETTE,
  DIGE_WHITE_LINE_HIGHLIGHT_PALETTE,
  DIGE_WHITE_SEMANTIC_PALETTE,
} from "./terminalSemanticHighlight";
import type { CommandCompletionCandidate } from "./terminalStore";
import type { TerminalOutputFlowEvent } from "./terminalOutputFlow";
import type { TerminalReplayKind } from "./terminalReplay";

export interface TerminalLiveOutputChunk {
  data: string;
  flow?: TerminalOutputFlowEvent;
  serial: number;
}

const DIGE_BLACK_TERMINAL_THEME = {
  background: "#141414",
  selectionBackground: DIGE_BLACK_LINE_HIGHLIGHT_PALETTE.selectionBackground,
  selectionInactiveBackground: DIGE_BLACK_LINE_HIGHLIGHT_PALETTE.selectionBackground,
  selectionForeground: DIGE_BLACK_LINE_HIGHLIGHT_PALETTE.selectionForeground,
  foreground: "#F8F8F2",
  cursor: "#F99D46",
  cursorAccent: "#141414",
  black: "#333333",
  red: "#C4265E",
  green: "#86B42B",
  yellow: "#D0A500",
  blue: "#3465A4",
  magenta: "#8C6BC8",
  cyan: "#56ADBC",
  white: "#e3e3dd",
  brightBlack: "#666666",
  brightRed: "#f92672",
  brightGreen: "#A6E22E",
  brightYellow: "#9e862f",
  brightBlue: "#819aff",
  brightMagenta: "#AE81FF",
  brightCyan: "#66D9EF",
  brightWhite: "#f8f8f2",
};

const DIGE_WHITE_TERMINAL_THEME = {
  background: "#fafafa",
  selectionBackground: DIGE_WHITE_LINE_HIGHLIGHT_PALETTE.selectionBackground,
  selectionInactiveBackground: DIGE_WHITE_LINE_HIGHLIGHT_PALETTE.selectionBackground,
  selectionForeground: DIGE_WHITE_LINE_HIGHLIGHT_PALETTE.selectionForeground,
  foreground: "#333333",
  cursor: "#F99D46",
  cursorAccent: "#141414",
  black: "#272822",
  red: "#dc322f",
  green: "#32CD32",
  yellow: "#FFD700",
  blue: "#3465A4",
  magenta: "#d33682",
  cyan: "#3A96DD",
  white: "#D3D3D3",
  brightBlack: "#333333",
  brightRed: "#ff7882",
  brightGreen: "#3CB371",
  brightYellow: "#D2691E",
  brightBlue: "#80baff",
  brightMagenta: "#d778ff",
  brightCyan: "#78ffff",
  brightWhite: "#708090",
};

const MAX_REPLAY_OUTPUT_CHARS = 16_000;
const TERMINAL_STATUS_QUERY_PATTERN = /\x1b\[[0-9?;]*n/g;
const ANSI_CONTROL_SEQUENCE_PATTERN =
  /\x1b\](?:[^\x07\x1b]|\x1b(?!\\))*?(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[@-Z\\-_]/g;
const TERMINAL_PROTOCOL_RESPONSE_PATTERN =
  /^(?:\x1b\[\d+;\d+R|\x1b\[[?>=]?[\d;]*c|\x1b\[[03]n|\x1b\](?:10|11|12);[^\x07\x1b]*(?:\x07|\x1b\\))$/;

export function resolveConfiguredTerminalFontSize() {
  const value = window
    .getComputedStyle(document.documentElement)
    .getPropertyValue("--zt-terminal-font-size")
    .trim();
  const size = Number.parseInt(value, 10);
  return Number.isFinite(size) ? size : 13;
}

export function resolveTerminalTheme() {
  return document.documentElement.dataset.ztTheme === "light"
    ? DIGE_WHITE_TERMINAL_THEME
    : DIGE_BLACK_TERMINAL_THEME;
}

export function resolveTerminalSemanticPalette() {
  return document.documentElement.dataset.ztTheme === "light"
    ? DIGE_WHITE_SEMANTIC_PALETTE
    : DIGE_BLACK_SEMANTIC_PALETTE;
}

export function resolveTerminalLineHighlightPalette() {
  return document.documentElement.dataset.ztTheme === "light"
    ? DIGE_WHITE_LINE_HIGHLIGHT_PALETTE
    : DIGE_BLACK_LINE_HIGHLIGHT_PALETTE;
}

export function applyTerminalInputState(current: string, suspended: boolean, value: string) {
  if (value.startsWith("\x1b")) {
    return { next: "", suspended: true };
  }
  let next = suspended ? "" : current;
  let nextSuspended = suspended;
  for (const character of value) {
    if (character === "\r" || character === "\n" || character === "\x03" || character === "\x15") {
      next = "";
      nextSuspended = false;
    } else if (nextSuspended) {
      continue;
    } else if (character === "\b" || character === "\x7f") {
      next = Array.from(next).slice(0, -1).join("");
    } else if (character === "\x17") {
      next = next.replace(/\S+\s*$/, "");
    } else if (
      character === "\t" ||
      character === "\x01" ||
      character === "\x04" ||
      character === "\x05" ||
      character === "\x0b" ||
      character === "\x12"
    ) {
      next = "";
      nextSuspended = true;
    } else if (!isControlCharacter(character)) {
      next += character;
    }
  }
  return { next, suspended: nextSuspended };
}

export function shouldTabAcceptCandidate(candidate: CommandCompletionCandidate) {
  if (candidate.provider === "path" || candidate.provider === "system") {
    return true;
  }
  return !/\s/.test(candidate.replacement_text.trim());
}

export function isAlternateTerminalBuffer(terminal: Terminal | null) {
  return terminal?.buffer.active.type === "alternate";
}

export function prepareReplayOutput(data: string, replayKind: TerminalReplayKind) {
  const tail = replayKind === "screen" || data.length <= MAX_REPLAY_OUTPUT_CHARS
    ? data
    : sliceTerminalTailSafe(data, MAX_REPLAY_OUTPUT_CHARS);
  return tail.replace(TERMINAL_STATUS_QUERY_PATTERN, "");
}

export function sliceTerminalChunkSafe(data: string, offset: number, maxLength: number) {
  let end = Math.min(data.length, offset + maxLength);
  if (end < data.length) {
    const lastCode = data.charCodeAt(end - 1);
    if (lastCode >= 0xd800 && lastCode <= 0xdbff) {
      end = end > offset + 1 ? end - 1 : Math.min(data.length, end + 1);
    }
  }
  return data.slice(offset, end);
}

export function sliceTerminalTailSafe(data: string, maxLength: number) {
  if (data.length <= maxLength) return data;
  let start = data.length - maxLength;
  if (start < data.length) {
    const code = data.charCodeAt(start);
    if (code >= 0xdc00 && code <= 0xdfff) {
      start += 1;
    }
  }
  const lookbackStart = Math.max(0, start - 64);
  const lastEsc = data.lastIndexOf("\x1b", start - 1);
  if (lastEsc >= lookbackStart) {
    const afterEsc = data.slice(lastEsc, Math.min(data.length, start + 64));
    const completeMatch = /^(?:\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_])/.exec(afterEsc);
    if (completeMatch && lastEsc + completeMatch[0].length > start) {
      start = lastEsc + completeMatch[0].length;
    }
  }
  return data.slice(start);
}

export function isOnlyTerminalStatusQuery(data: string) {
  const withoutQueries = data.replace(TERMINAL_STATUS_QUERY_PATTERN, "");
  if (withoutQueries === data) return false;
  return data.replace(ANSI_CONTROL_SEQUENCE_PATTERN, "").trim().length === 0;
}

export function isLiveDataCoveredByReplay(data: string, liveData: string | null, liveSerial: number | null | undefined) {
  if (liveSerial === undefined || liveSerial === null) return false;
  if (!liveData) return true;
  return data.endsWith(liveData);
}

export function liveChunksCoveredByReplay(data: string, liveChunks: readonly TerminalLiveOutputChunk[] | null) {
  if (!liveChunks?.length) return false;
  return data.endsWith(liveChunks.map((chunk) => chunk.data).join(""));
}

function isControlCharacter(character: string) {
  return character.charCodeAt(0) < 32 || character.charCodeAt(0) === 127;
}

export function isTerminalProtocolResponse(value: string) {
  return value.startsWith("\x1b") && TERMINAL_PROTOCOL_RESPONSE_PATTERN.test(value);
}

export function countChars(value: string) {
  return Array.from(value).length;
}

export function resolveGhostPosition(
  terminal: Terminal | null,
  container: HTMLElement | null,
  pane: HTMLElement | null,
) {
  if (!terminal || !container || !pane) {
    return { left: 10, maxWidth: 1, top: 8 };
  }
  const screen = container.querySelector<HTMLElement>(".xterm-screen");
  const firstRow = container.querySelector<HTMLElement>(".xterm-rows > div");
  const screenRect = screen?.getBoundingClientRect();
  const rowRect = firstRow?.getBoundingClientRect();
  const paneRect = pane.getBoundingClientRect();
  const fontSize = Number(terminal.options.fontSize) || resolveConfiguredTerminalFontSize();
  const columns = Math.max(1, terminal.cols);
  const rows = Math.max(1, terminal.rows);
  const cellWidth = screenRect && screenRect.width > 0
    ? screenRect.width / columns
    : Math.max(6, fontSize * 0.62);
  const rowHeight = screenRect && screenRect.height > 0
    ? screenRect.height / rows
    : Math.max(fontSize * 1.2, rowRect?.height || fontSize * 1.35);
  const rawCursorX = Math.max(0, terminal.buffer.active.cursorX);
  const cursorRowOffset = Math.floor(rawCursorX / columns);
  const cursorX = rawCursorX % columns;
  const cursorY = Math.max(0, terminal.buffer.active.cursorY + cursorRowOffset);
  const originLeft = (screenRect?.left ?? paneRect.left + 4) - paneRect.left;
  const originTop = (screenRect?.top ?? paneRect.top) - paneRect.top;
  const left = Math.max(originLeft, originLeft + cursorX * cellWidth);
  return {
    left,
    maxWidth: Math.max(cellWidth, (screenRect?.right ?? paneRect.right - 4) - paneRect.left - left),
    rowHeight,
    top: Math.max(originTop, originTop + Math.min(rows - 1, cursorY) * rowHeight),
  };
}

export function hasTerminalTextAfterCursor(terminal: Terminal | null) {
  if (!terminal) return false;
  const buffer = terminal.buffer.active;
  const line = buffer.getLine(buffer.baseY + buffer.cursorY);
  if (!line) return false;
  for (let column = buffer.cursorX; column < Math.min(terminal.cols, line.length); column += 1) {
    if (line.getCell(column)?.getChars().trim()) return true;
  }
  return false;
}

export function normalizedCandidatesForInput(candidates: CommandCompletionCandidate[], input: string) {
  const inputChars = Array.from(input);
  const inputLength = inputChars.length;
  const result: CommandCompletionCandidate[] = [];
  for (const item of candidates) {
    if (
      item.replacement_text === input ||
      item.replacement_range.start < 0 ||
      item.replacement_range.start > item.replacement_range.end ||
      item.replacement_range.end > inputLength
    ) {
      continue;
    }
    const replacementChars = Array.from(item.replacement_text);
    if (
      replacementChars.slice(0, item.replacement_range.start).join("") !==
      inputChars.slice(0, item.replacement_range.start).join("")
    ) {
      continue;
    }
    result.push({ ...item, suffix: item.suffix });
  }
  return result;
}

export function projectCandidatesForInput(candidates: CommandCompletionCandidate[], input: string) {
  const inputLength = countChars(input);
  const projected: CommandCompletionCandidate[] = [];
  for (const candidate of candidates) {
    if (candidate.replacement_text.length > input.length && candidate.replacement_text.startsWith(input)) {
      projected.push({
        ...candidate,
        replacement_range: { start: candidate.replacement_range.start, end: inputLength },
        suffix: candidate.replacement_text.slice(input.length),
      });
    }
  }
  return projected;
}

export function completionInputForCandidate(candidate: CommandCompletionCandidate, input: string) {
  if (candidate.replacement_text.startsWith(input)) {
    return candidate.replacement_text.slice(input.length);
  }
  const eraseCount = Math.max(0, countChars(input) - candidate.replacement_range.start);
  const replacement = Array.from(candidate.replacement_text)
    .slice(candidate.replacement_range.start)
    .join("");
  return `${"\x7f".repeat(eraseCount)}${replacement}`;
}
