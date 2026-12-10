// Author: Liz
import { FitAddon } from "@xterm/addon-fit";
import { SearchAddon } from "@xterm/addon-search";
import { WebLinksAddon } from "@xterm/addon-web-links";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import {
  type ClipboardEvent as ReactClipboardEvent,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";

import { ZtContextMenu, ZtInlineError } from "../../components/ZtUi";
import { scheduleNextTask } from "../../lib/renderScheduling";
import { reportZmodemDiagnostic } from "./zmodemDiagnostics";
import { readClipboardTextWithRetry, sanitizeTerminalPaste } from "./terminalClipboard";
import { parseOsc7Cwd, parseSimpleCdTarget } from "./terminalCwd";
import { createTerminalCursorPresentation } from "./terminalCursorPresentation";
import { TERMINAL_APPEARANCE_CHANGED_EVENT } from "../settings/applyAppSettings";
import { createTerminalSelectionScroll } from "./terminalSelectionScroll";
import {
  createTerminalSemanticHighlighter,
  DIGE_BLACK_SEMANTIC_PALETTE,
  DIGE_BLACK_LINE_HIGHLIGHT_PALETTE,
  DIGE_WHITE_LINE_HIGHLIGHT_PALETTE,
  DIGE_WHITE_SEMANTIC_PALETTE,
  type TerminalSemanticHighlighter,
} from "./terminalSemanticHighlight";
import { subscribeCompletionReady, type CommandCompletionCandidate } from "./terminalStore";
import {
  beginTerminalOutputRender,
  markTerminalOutputRendered,
  type TerminalOutputFlowEvent,
} from "./terminalOutputFlow";
import type { TerminalReplayKind } from "./terminalReplay";
import type { TerminalInputSource } from "./syncInputStore";

interface XtermPaneProps {
  applicationMode?: boolean;
  autoFocus?: boolean;
  followOutput?: boolean;
  data?: string;
  initialCwd?: string | null;
  liveData?: string | null;
  liveSerial?: number | null;
  liveOutputFlow?: TerminalOutputFlowEvent | null;
  liveChunks?: readonly TerminalLiveOutputChunk[] | null;
  onLiveChunksQueued?: (throughSerial: number) => void;
  replayKey?: number | string | null;
  replayKind?: TerminalReplayKind;
  replayThroughSerial?: number | null;
  savedSessionId?: string | null;
  streamId?: string | null;
  syncInputActive?: boolean;
  contextMenuEnabled?: boolean;
  contextMenuClearEnabled?: boolean;
  contextMenuSearchEnabled?: boolean;
  onCompletionRequest?: (
    input: string,
    cursor: number,
    cwd: string | null,
  ) => Promise<CommandCompletionCandidate[]>;
  onCwdResolve?: (currentCwd: string | null, target: string | null) => Promise<string | null>;
  onCwdChange?: (cwd: string) => void;
  onDisconnect?: () => void;
  onInput?: (data: string, metadata?: { source: TerminalInputSource; encoding?: "binary" }) => void;
  onCloseTerminal?: () => void;
  onReconnect?: () => void;
  onRestart?: () => void;
  onResize?: (cols: number, rows: number) => void;
}

interface TerminalLiveOutputChunk {
  data: string;
  flow?: TerminalOutputFlowEvent;
  serial: number;
}

// Keep xterm's palette aligned with the shell surface; CSS controls the surrounding chrome.
// ANSI text colors reference WindTerm's dige-black and dige-white themes.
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
const MAX_TERMINAL_WRITE_CHUNK_CHARS = 65_536;
const MAX_APPLICATION_WRITE_CHUNK_CHARS = 65_536;
const TERMINAL_STATUS_QUERY_PATTERN = /\x1b\[[0-9?;]*n/g;
const ANSI_CONTROL_SEQUENCE_PATTERN = /\x1b\](?:[^\x07\x1b]|\x1b(?!\\))*?(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[@-Z\\-_]/g;

interface QueuedTerminalWrite {
  data: string;
  suppressGeneratedInput: boolean;
  onComplete?: () => void;
}

export function XtermPane({
  applicationMode = false,
  autoFocus = true,
  followOutput = false,
  data = "",
  initialCwd = null,
  liveData = null,
  liveSerial,
  liveOutputFlow = null,
  liveChunks = null,
  onLiveChunksQueued,
  replayKey = null,
  replayKind = "raw",
  replayThroughSerial = null,
  savedSessionId = null,
  streamId = null,
  syncInputActive = false,
  contextMenuEnabled = true,
  contextMenuClearEnabled = true,
  contextMenuSearchEnabled = true,
  onCompletionRequest,
  onCwdResolve,
  onCwdChange,
  onDisconnect,
  onInput,
  onCloseTerminal,
  onReconnect,
  onRestart,
  onResize,
}: XtermPaneProps) {
  const paneRef = useRef<HTMLDivElement | null>(null);
  const containerRef = useRef<HTMLDivElement | null>(null);
  const ghostElementRef = useRef<HTMLDivElement | null>(null);
  const terminalRef = useRef<Terminal | null>(null);
  const cursorPresentationRef = useRef<ReturnType<typeof createTerminalCursorPresentation> | null>(null);
  const semanticHighlighterRef = useRef<TerminalSemanticHighlighter | null>(null);
  const searchAddonRef = useRef<SearchAddon | null>(null);
  const writtenLengthRef = useRef(0);
  const streamIdRef = useRef<string | null>(streamId);
  const replayKeyRef = useRef<number | string | null>(null);
  const liveSerialRef = useRef<number | null>(null);
  const liveChunkSerialRef = useRef<number | null>(null);
  const replayCoveredLiveSerialRef = useRef(0);
  const completionRequestIdRef = useRef(0);
  const completionInFlightRef = useRef(false);
  const completionDebounceTimerRef = useRef<number | null>(null);
  const ghostCandidatesRef = useRef<CommandCompletionCandidate[]>([]);
  const ghostCandidateRef = useRef<CommandCompletionCandidate | null>(null);
  const lastResizeRef = useRef<{ cols: number; rows: number } | null>(null);
  const replayingOutputRef = useRef(false);
  const parsingOutputRef = useRef(false);
  const outputWriteQueueRef = useRef<QueuedTerminalWrite[]>([]);
  const outputWriteInProgressRef = useRef(false);
  const outputWriteGenerationRef = useRef(0);
  const outputWriteTimerRef = useRef<number | null>(null);
  const activeOutputWriteItemRef = useRef<{
    data: string;
    suppressGeneratedInput: boolean;
    onComplete?: () => void;
  } | null>(null);
  const lineInputRef = useRef("");
  const lineTrackingSuspendedRef = useRef(false);
  const cwdRef = useRef<string | null>(initialCwd);
  const cwdResolveGenerationRef = useRef(0);
  const pasteInFlightRef = useRef<Promise<void> | null>(null);
  const [clipboardError, setClipboardError] = useState<string | null>(null);
  const [selectionHint, setSelectionHint] = useState<string | null>(null);
  const selectionScrollRef = useRef<ReturnType<typeof createTerminalSelectionScroll> | null>(null);
  const followOutputRef = useRef(followOutput);
  const syncInputActiveRef = useRef(syncInputActive);
  const viewportAtBottomRef = useRef(true);
  const onInputRef = useRef(onInput);
  const onCwdResolveRef = useRef(onCwdResolve);
  const onCwdChangeRef = useRef(onCwdChange);
  const onResizeRef = useRef(onResize);
  const onLiveChunksQueuedRef = useRef(onLiveChunksQueued);
  const [ghostCandidates, setGhostCandidates] = useState<CommandCompletionCandidate[]>([]);
  const [ghostIndex, setGhostIndex] = useState(0);
  const [completionRefreshTick, setCompletionRefreshTick] = useState(0);
  const [lineInput, setLineInput] = useState("");
  const [contextMenu, setContextMenu] = useState<{ x: number; y: number } | null>(null);
  const ghostCandidate = ghostCandidates[ghostIndex] ?? null;

  const clearOutputWriteTimer = useCallback(() => {
    if (outputWriteTimerRef.current !== null) {
      window.clearTimeout(outputWriteTimerRef.current);
      outputWriteTimerRef.current = null;
    }
  }, []);

  const cancelQueuedOutputWrites = useCallback(() => {
    outputWriteGenerationRef.current += 1;
    const activeItem = activeOutputWriteItemRef.current;
    activeOutputWriteItemRef.current = null;
    const droppedItems = outputWriteQueueRef.current.splice(0);
    outputWriteInProgressRef.current = false;
    replayingOutputRef.current = false;
    clearOutputWriteTimer();
    cursorPresentationRef.current?.reset();
    // Always settle flow-control acknowledgements for cancelled/superseded items (INV-03).
    activeItem?.onComplete?.();
    for (const item of droppedItems) {
      item.onComplete?.();
    }
  }, [clearOutputWriteTimer]);

  const syncGhostPosition = useCallback(() => {
    const element = ghostElementRef.current;
    if (!element) return;
    // PSReadLine and other shells render their own inline predictions in the
    // terminal buffer. Keep the fallback completion from painting over them,
    // over scrolled-up history, or inside alternate-screen TUIs.
    element.hidden =
      !viewportAtBottomRef.current ||
      isAlternateTerminalBuffer(terminalRef.current) ||
      hasTerminalTextAfterCursor(terminalRef.current);
    const position = resolveGhostPosition(
      terminalRef.current,
      containerRef.current,
      paneRef.current,
    );
    element.style.left = `${position.left}px`;
    element.style.top = `${position.top}px`;
    element.style.maxWidth = `${position.maxWidth}px`;
    element.style.lineHeight = `${position.rowHeight}px`;
  }, []);

  const drainQueuedOutputWrites = useCallback(() => {
    const terminal = terminalRef.current;
    if (!terminal || outputWriteInProgressRef.current) return;
    const item = outputWriteQueueRef.current.shift();
    if (!item) { cursorPresentationRef.current?.settle(); return; }

    const generation = outputWriteGenerationRef.current;
    outputWriteInProgressRef.current = true;
    activeOutputWriteItemRef.current = item;
    replayingOutputRef.current = item.suppressGeneratedInput;
    let offset = 0;

    const finishItem = () => {
      if (activeOutputWriteItemRef.current === item) {
        activeOutputWriteItemRef.current = null;
      }
      if (item.suppressGeneratedInput) {
        replayingOutputRef.current = false;
      }
      item.onComplete?.();
      outputWriteInProgressRef.current = false;
      drainQueuedOutputWrites();
    };

    const writeNextChunk = () => {
      if (generation !== outputWriteGenerationRef.current || terminalRef.current !== terminal) {
        outputWriteInProgressRef.current = false;
        replayingOutputRef.current = false;
        return;
      }
      // Keep typical TUI redraws together; xterm already budgets parsing time.
      // Retain a finite cap for unusually large output and the shell's smaller chunks.
      const chunkSize = applicationMode ? MAX_APPLICATION_WRITE_CHUNK_CHARS : MAX_TERMINAL_WRITE_CHUNK_CHARS;
      const chunk = sliceTerminalChunkSafe(item.data, offset, chunkSize);
      offset += chunk.length;
      cursorPresentationRef.current?.begin();
      parsingOutputRef.current = true;
      terminal.write(chunk, () => {
        if (generation !== outputWriteGenerationRef.current || terminalRef.current !== terminal) {
          outputWriteInProgressRef.current = false;
          replayingOutputRef.current = false;
          return;
        }
        if (followOutputRef.current && viewportAtBottomRef.current && (!applicationMode || offset >= item.data.length)) terminal.scrollToBottom();
        if (offset < item.data.length) {
          outputWriteTimerRef.current = window.setTimeout(writeNextChunk, 0);
          return;
        }
        semanticHighlighterRef.current?.refresh();
        finishItem();
      });
      parsingOutputRef.current = false;
    };

    writeNextChunk();
  }, [applicationMode]);

  const enqueueTerminalOutput = useCallback(
    (data: string, suppressGeneratedInput: boolean, onComplete?: () => void) => {
      const output = suppressGeneratedInput ? prepareReplayOutput(data, replayKind) : data;
      if (!output) {
        replayingOutputRef.current = false;
        onComplete?.();
        return;
      }
      outputWriteQueueRef.current.push({
        data: output,
        suppressGeneratedInput,
        onComplete,
      });
      drainQueuedOutputWrites();
    },
    [drainQueuedOutputWrites, replayKind],
  );

  useEffect(() => {
    followOutputRef.current = followOutput;
    syncInputActiveRef.current = syncInputActive;
    onInputRef.current = onInput;
    onCwdResolveRef.current = onCwdResolve;
    onCwdChangeRef.current = onCwdChange;
    onResizeRef.current = onResize;
    onLiveChunksQueuedRef.current = onLiveChunksQueued;
  }, [followOutput, onCwdChange, onCwdResolve, onInput, onLiveChunksQueued, onResize, syncInputActive]);

  useEffect(() => {
    ghostCandidatesRef.current = ghostCandidates;
    ghostCandidateRef.current = ghostCandidate;
  }, [ghostCandidate, ghostCandidates]);

  useEffect(() => {
    lineInputRef.current = lineInput;
  }, [lineInput]);

  useEffect(() => {
    if (!savedSessionId) return undefined;
    return subscribeCompletionReady(savedSessionId, () => {
      if (lineInputRef.current.trim() && !lineTrackingSuspendedRef.current) {
        setCompletionRefreshTick((tick) => tick + 1);
      }
    });
  }, [savedSessionId]);

  useEffect(() => {
    cwdResolveGenerationRef.current += 1;
    cwdRef.current = initialCwd;
    setSelectionHint(null);
  }, [initialCwd, streamId]);

  useEffect(() => {
    // Release a drag belonging to the old tab without sending its mouse-up to
    // the newly bound runtime. This also stops xterm's own history drag timer.
    const wasReplaying = replayingOutputRef.current;
    replayingOutputRef.current = true;
    selectionScrollRef.current?.reset();
    replayingOutputRef.current = wasReplaying;
    lineInputRef.current = "";
    lineTrackingSuspendedRef.current = false;
    completionRequestIdRef.current += 1;
    ghostCandidatesRef.current = [];
    ghostCandidateRef.current = null;
    setLineInput("");
    setGhostCandidates([]);
    setGhostIndex(0);
  }, [streamId]);

  useEffect(() => {
    if (completionDebounceTimerRef.current !== null) {
      window.clearTimeout(completionDebounceTimerRef.current);
      completionDebounceTimerRef.current = null;
    }
    const requestId = (completionRequestIdRef.current += 1);
    if (
      !onCompletionRequest ||
      !lineInput.trim() ||
      lineTrackingSuspendedRef.current ||
      isAlternateTerminalBuffer(terminalRef.current)
    ) {
      ghostCandidatesRef.current = [];
      ghostCandidateRef.current = null;
      setGhostCandidates([]);
      setGhostIndex(0);
      return;
    }

    // Keep matching ghost visible and narrowed in-place while refreshing so typing never flickers.
    const projected = projectCandidatesForInput(ghostCandidatesRef.current, lineInput);
    if (projected.length > 0) {
      ghostCandidatesRef.current = projected;
      ghostCandidateRef.current = projected[0];
      setGhostCandidates(projected);
      setGhostIndex(0);
    } else {
      ghostCandidatesRef.current = [];
      ghostCandidateRef.current = null;
      setGhostCandidates([]);
      setGhostIndex(0);
    }

    const executeRequest = () => {
      completionInFlightRef.current = true;
      void onCompletionRequest(lineInput, countChars(lineInput), cwdRef.current)
        .then((candidates) => {
          if (completionRequestIdRef.current !== requestId) return;
          if (lineTrackingSuspendedRef.current || isAlternateTerminalBuffer(terminalRef.current)) {
            ghostCandidatesRef.current = [];
            ghostCandidateRef.current = null;
            setGhostCandidates([]);
            setGhostIndex(0);
            return;
          }
          const normalized = normalizedCandidatesForInput(candidates, lineInput);
          ghostCandidatesRef.current = normalized;
          ghostCandidateRef.current = normalized[0] ?? null;
          setGhostCandidates(normalized);
          setGhostIndex(0);
        })
        .catch(() => {
          if (completionRequestIdRef.current === requestId) {
            ghostCandidatesRef.current = [];
            ghostCandidateRef.current = null;
            setGhostCandidates([]);
            setGhostIndex(0);
          }
        })
        .finally(() => {
          if (completionRequestIdRef.current === requestId) {
            completionInFlightRef.current = false;
          }
        });
    };

    if (completionInFlightRef.current) {
      completionDebounceTimerRef.current = window.setTimeout(() => {
        completionDebounceTimerRef.current = null;
        if (completionRequestIdRef.current === requestId) {
          executeRequest();
        }
      }, 55);
    } else {
      executeRequest();
    }

    return () => {
      if (completionDebounceTimerRef.current !== null) {
        window.clearTimeout(completionDebounceTimerRef.current);
        completionDebounceTimerRef.current = null;
      }
      if (completionRequestIdRef.current === requestId) completionRequestIdRef.current += 1;
    };
  }, [completionRefreshTick, lineInput, onCompletionRequest]);

  useLayoutEffect(() => {
    if (ghostCandidate) syncGhostPosition();
  }, [ghostCandidate, syncGhostPosition]);

  const handleTerminalInput = useCallback(
    (value: string) => {
      if (value === "\x03" && streamIdRef.current) {
        reportZmodemDiagnostic(replayingOutputRef.current ? "xterm-ctrl-c-replay" : "xterm-ctrl-c", "", streamIdRef.current);
      }
      if (replayingOutputRef.current) {
        return;
      }

      const isTerminalResponse = parsingOutputRef.current || isTerminalProtocolResponse(value);
      if (isTerminalResponse) {
        onInputRef.current?.(value, { source: "terminal_response" });
        return;
      }

      const clearGhost = () => {
        ghostCandidatesRef.current = [];
        ghostCandidateRef.current = null;
        setGhostCandidates([]);
        setGhostIndex(0);
      };

      const alternateScreen = isAlternateTerminalBuffer(terminalRef.current);
      const candidate =
        alternateScreen ||
        !viewportAtBottomRef.current ||
        lineTrackingSuspendedRef.current ||
        hasTerminalTextAfterCursor(terminalRef.current)
          ? null
          : ghostCandidateRef.current;

      const acceptCandidate = (selected: CommandCompletionCandidate) => {
        const inputText = completionInputForCandidate(selected, lineInputRef.current);
        onInputRef.current?.(inputText);
        lineInputRef.current = selected.replacement_text;
        clearGhost();
        setLineInput(selected.replacement_text);
      };

      const requiresBackspaceRewrite = Boolean(
        candidate && !candidate.replacement_text.startsWith(lineInputRef.current),
      );
      const syncRewriteBlocked = syncInputActiveRef.current && requiresBackspaceRewrite;

      if (candidate && !syncRewriteBlocked) {
        if (value === "\x1b[C" || value === "\x1bOC") {
          acceptCandidate(candidate);
          return;
        }
        if (value === "\t" && shouldTabAcceptCandidate(candidate)) {
          acceptCandidate(candidate);
          return;
        }
        if (value === "\x1b") {
          clearGhost();
          return;
        }
      }

      completionRequestIdRef.current += 1;
      onInputRef.current?.(value);
      if (alternateScreen) {
        lineInputRef.current = "";
        lineTrackingSuspendedRef.current = false;
        clearGhost();
        setLineInput("");
        return;
      }

      const currentInput = lineInputRef.current;
      const submittedParts = value.split(/[\r\n]/);
      const submittedPrefix = submittedParts[0];
      const hasAdditionalCommand = submittedParts.slice(1).some((part) => part.trim().length > 0);
      if (value.includes("\x03") || value.includes("\r") || value.includes("\n")) {
        cwdResolveGenerationRef.current += 1;
      }
      if (value.includes("\r") || value.includes("\n")) {
        const parsedCd = hasAdditionalCommand || lineTrackingSuspendedRef.current
          ? null
          : parseSimpleCdTarget(currentInput + submittedPrefix);
        const resolveCwd = onCwdResolveRef.current;
        if (parsedCd && resolveCwd) {
          const generation = cwdResolveGenerationRef.current;
          void resolveCwd(cwdRef.current, parsedCd.target)
            .then((resolvedCwd) => {
              if (resolvedCwd && cwdResolveGenerationRef.current === generation) {
                cwdRef.current = resolvedCwd;
              }
            })
            .catch(() => undefined);
        }
      }
      const nextState = applyTerminalInputState(currentInput, lineTrackingSuspendedRef.current, value);
      lineTrackingSuspendedRef.current = nextState.suspended;
      lineInputRef.current = nextState.next;
      if (nextState.suspended || !nextState.next.trim()) {
        clearGhost();
      }
      if (nextState.next !== currentInput) {
        setLineInput(nextState.next);
      } else if (value !== "\t") {
        clearGhost();
      }
    },
    [],
  );

  const pastePlainText = useCallback((text: string) => {
    setClipboardError(null);
    const plainText = sanitizeTerminalPaste(text);
    if (plainText) {
      terminalRef.current?.paste(plainText);
    }
  }, []);

  const pasteClipboardText = useCallback(() => {
    if (pasteInFlightRef.current) {
      return pasteInFlightRef.current;
    }

    const sourceTerminal = terminalRef.current;
    const sourceStream = streamIdRef.current;
    const read = typeof navigator.clipboard?.readText === "function"
      ? readClipboardTextWithRetry(navigator.clipboard)
      : Promise.reject(new Error("Clipboard unavailable"));
    const pasteTask = read
      .then((text) => {
        if (sourceTerminal !== terminalRef.current || sourceStream !== streamIdRef.current) {
          setClipboardError("终端已切换，未粘贴；请在目标终端重试。");
          return;
        }
        pastePlainText(text);
      })
      .catch(() => setClipboardError("无法读取剪贴板，请重新复制后重试。"))
      .finally(() => {
        if (pasteInFlightRef.current === pasteTask) {
          pasteInFlightRef.current = null;
        }
      });
    pasteInFlightRef.current = pasteTask;
    return pasteTask;
  }, [pastePlainText]);

  const handlePasteCapture = useCallback(
    (event: ReactClipboardEvent<HTMLDivElement>) => {
      event.preventDefault();
      event.stopPropagation();
      if (pasteInFlightRef.current) {
        return;
      }
      pastePlainText(event.clipboardData.getData("text/plain"));
    },
    [pastePlainText],
  );

  useLayoutEffect(() => {
    return () => {
      containerRef.current?.replaceChildren();
    };
  }, []);

  useEffect(() => {
    if (!containerRef.current) return undefined;

    const terminal = new Terminal({
      allowProposedApi: true,
      cursorBlink: !applicationMode,
      minimumContrastRatio: 4.5,
      cursorInactiveStyle: "outline",
      cursorStyle: "block",
      fontFamily:
        'ui-monospace, "SFMono-Regular", "Cascadia Mono", "Microsoft YaHei Mono", Consolas, "Liberation Mono", monospace',
      fontSize: resolveConfiguredTerminalFontSize(),
      fontWeight: 350,
      theme: resolveTerminalTheme(),
    });
    terminal.attachCustomKeyEventHandler((event) => {
      const hasPrimaryModifier = (event.ctrlKey || event.metaKey) && !event.altKey;
      const key = event.key.toLowerCase();
      if (hasPrimaryModifier && key === "v") {
        event.preventDefault();
        event.stopPropagation();
        if (event.type === "keydown" && !event.repeat) {
          void pasteClipboardText();
        }
        return false;
      }
      if (hasPrimaryModifier && key === "a") {
        terminal.selectAll();
        return false;
      }
      if (
        event.type === "keydown" &&
        event.altKey &&
        !event.ctrlKey &&
        !event.metaKey &&
        (event.key === "]" || event.key === "[") &&
        ghostCandidatesRef.current.length > 1 &&
        viewportAtBottomRef.current &&
        !isAlternateTerminalBuffer(terminal) &&
        !hasTerminalTextAfterCursor(terminal)
      ) {
        event.preventDefault();
        event.stopPropagation();
        const delta = event.key === "]" ? 1 : -1;
        setGhostIndex((current) => {
          const total = ghostCandidatesRef.current.length;
          if (total <= 1) return 0;
          return (current + delta + total) % total;
        });
        return false;
      }
      return true;
    });
    const fitAddon = new FitAddon();
    const searchAddon = new SearchAddon();
    terminal.loadAddon(fitAddon);
    terminal.loadAddon(searchAddon);
    terminal.loadAddon(new WebLinksAddon());
    terminal.open(containerRef.current);
    const handleBinaryInput = (data: string) => {
      if (!replayingOutputRef.current) onInputRef.current?.(data, { source: "terminal_response", encoding: "binary" });
    };
    const selectionScroll = createTerminalSelectionScroll(
      terminal, containerRef.current,
      () => setSelectionHint("Vim 鼠标尚未启用：新建或重连 zTerm 会话可自动配置；当前 Vim 可执行 :set mouse=a。按住 Shift 可临时选择当前终端画面。"),
      handleTerminalInput,
      !applicationMode,
      handleBinaryInput,
    );
    selectionScrollRef.current = selectionScroll;
    const cwdDisposable = terminal.parser.registerOscHandler(7, (payload) => {
      const cwd = parseOsc7Cwd(payload);
      if (cwd) {
        cwdResolveGenerationRef.current += 1;
        cwdRef.current = cwd;
        onCwdChangeRef.current?.(cwd);
      }
      return true;
    });
    const semanticHighlighter = createTerminalSemanticHighlighter(
      terminal,
      resolveTerminalSemanticPalette(),
      resolveTerminalLineHighlightPalette(),
      applicationMode,
    );
    terminalRef.current = terminal;
    cursorPresentationRef.current = applicationMode && paneRef.current
      ? createTerminalCursorPresentation(
        paneRef.current,
        () => !outputWriteInProgressRef.current && outputWriteQueueRef.current.length === 0 && !terminal.modes?.synchronizedOutputMode,
        () => terminal.refresh(0, terminal.rows - 1),
      )
      : null;
    semanticHighlighterRef.current = semanticHighlighter;
    searchAddonRef.current = searchAddon;

    const inputDisposable = terminal.onData(handleTerminalInput);
    const binaryInputDisposable = terminal.onBinary(handleBinaryInput);
    const reportTerminalSize = (size: { cols: number; rows: number }) => {
      const previousSize = lastResizeRef.current;
      if (previousSize?.cols === size.cols && previousSize.rows === size.rows) {
        return;
      }
      lastResizeRef.current = { cols: size.cols, rows: size.rows };
      onResizeRef.current?.(size.cols, size.rows);
    };
    const cursorDisposable = terminal.onCursorMove(syncGhostPosition);
    const ghostWriteDisposable = terminal.onWriteParsed(syncGhostPosition);
    const scrollDisposable = terminal.onScroll(() => {
      const buffer = terminal.buffer.active;
      viewportAtBottomRef.current = buffer.viewportY >= buffer.baseY;
      syncGhostPosition();
    });
    const resizeDisposable = terminal.onResize((size) => {
      reportTerminalSize(size);
      syncGhostPosition();
    });
    let fitFrameId: number | null = null;
    const fit = () => {
      const bounds = containerRef.current?.getBoundingClientRect();
      if (!bounds || bounds.width <= 0 || bounds.height <= 0) return;
      fitAddon.fit();
      reportTerminalSize({ cols: terminal.cols, rows: terminal.rows });
      if (followOutputRef.current && viewportAtBottomRef.current) terminal.scrollToBottom();
      syncGhostPosition();
    };
    const scheduleFit = () => {
      if (fitFrameId !== null) return;
      if (typeof window.requestAnimationFrame === "function") {
        fitFrameId = window.requestAnimationFrame(() => {
          fitFrameId = null;
          fit();
        });
      } else {
        fit();
      }
    };
    const handleAppearanceChanged = () => {
      terminal.options.theme = resolveTerminalTheme();
      terminal.options.fontSize = resolveConfiguredTerminalFontSize();
      semanticHighlighter.setPalettes(
        resolveTerminalSemanticPalette(),
        resolveTerminalLineHighlightPalette(),
      );
      fit();
    };
    fit();
    const resizeObserver = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(scheduleFit);
    resizeObserver?.observe(containerRef.current);
    window.addEventListener("resize", fit);
    window.addEventListener(TERMINAL_APPEARANCE_CHANGED_EVENT, handleAppearanceChanged);

    return () => {
      cancelQueuedOutputWrites();
      if (fitFrameId !== null && typeof window.cancelAnimationFrame === "function") {
        window.cancelAnimationFrame(fitFrameId);
        fitFrameId = null;
      }
      selectionScroll.dispose();
      selectionScrollRef.current = null;
      cursorPresentationRef.current?.dispose();
      cursorPresentationRef.current = null;
      resizeObserver?.disconnect();
      window.removeEventListener("resize", fit);
      window.removeEventListener(TERMINAL_APPEARANCE_CHANGED_EVENT, handleAppearanceChanged);
      inputDisposable.dispose();
      binaryInputDisposable.dispose();
      cursorDisposable.dispose();
      ghostWriteDisposable.dispose();
      scrollDisposable.dispose();
      resizeDisposable.dispose();
      cwdDisposable.dispose();
      semanticHighlighter?.dispose();
      terminalRef.current = null;
      semanticHighlighterRef.current = null;
      searchAddonRef.current = null;
      writtenLengthRef.current = 0;
      streamIdRef.current = null;
      replayKeyRef.current = null;
      liveSerialRef.current = null;
      liveChunkSerialRef.current = null;
      replayCoveredLiveSerialRef.current = 0;
      replayingOutputRef.current = false;
      lastResizeRef.current = null;
      viewportAtBottomRef.current = true;
      scheduleNextTask(() => terminal.dispose());
    };
  }, [applicationMode, cancelQueuedOutputWrites, handleTerminalInput, pasteClipboardText, syncGhostPosition]);

  useEffect(() => {
    if (autoFocus) terminalRef.current?.focus();
  }, [autoFocus]);

  useEffect(() => {
    if (!streamId) return undefined;
    return beginTerminalOutputRender(streamId);
  }, [streamId]);

  useEffect(() => {
    const terminal = terminalRef.current;
    if (!terminal) return;

    const coveredSerial =
      replayThroughSerial !== null && replayThroughSerial !== undefined
        ? replayThroughSerial
        : liveChunksCoveredByReplay(data, liveChunks)
          ? (liveChunks?.at(-1)?.serial ?? 0)
          : 0;
    const replayFlow =
      coveredSerial > 0
        ? liveChunks?.filter((chunk) => chunk.serial <= coveredSerial && chunk.flow).at(-1)?.flow
        : undefined;

    const enqueueReplayOutput = (output: string, suppressGeneratedInput: boolean, onComplete?: () => void) => {
      // Only the chunks explicitly included in the replay snapshot (by monotonic serial, INV-02)
      // can be skipped by the live stream; later chunks are always written verbatim.
      replayCoveredLiveSerialRef.current = coveredSerial;
      enqueueTerminalOutput(output, suppressGeneratedInput, onComplete);
    };

    if (liveSerial !== undefined) {
      const streamChanged = streamIdRef.current !== streamId;
      const replayChanged = replayKeyRef.current !== replayKey;
      if (!streamChanged && !replayChanged) return;
      streamIdRef.current = streamId;
      replayKeyRef.current = replayKey;
      const replayCoversLiveData = isLiveDataCoveredByReplay(data, liveData, liveSerial);
      if (
        !streamChanged &&
        replayChanged &&
        replayCoversLiveData &&
        liveSerialRef.current === liveSerial &&
        writtenLengthRef.current === data.length
      ) {
        return;
      }
      liveSerialRef.current = replayCoversLiveData ? (liveSerial ?? null) : null;
      writtenLengthRef.current = data.length;
      cancelQueuedOutputWrites();
      semanticHighlighterRef.current?.clear();
      terminal.clear();
      if (data) {
        enqueueReplayOutput(
          data,
          !isOnlyTerminalStatusQuery(data),
          replayCoversLiveData && liveOutputFlow
            ? () => markTerminalOutputRendered(liveOutputFlow)
            : undefined,
        );
      }
      return;
    }

    const streamChanged = streamIdRef.current !== streamId;
    if (streamChanged) {
      streamIdRef.current = streamId;
      writtenLengthRef.current = 0;
      liveChunkSerialRef.current = null;
      replayCoveredLiveSerialRef.current = 0;
      cancelQueuedOutputWrites();
      semanticHighlighterRef.current?.clear();
      terminal.clear();
      if (data) {
        enqueueReplayOutput(
          data,
          !isOnlyTerminalStatusQuery(data),
          replayFlow ? () => markTerminalOutputRendered(replayFlow) : undefined,
        );
      }
      writtenLengthRef.current = data.length;
      return;
    }

    if (!data) return;
    const previousLength = writtenLengthRef.current;
    if (data.length >= previousLength) {
      const nextChunk = data.slice(previousLength);
      if (nextChunk) {
        const suppressGeneratedInput = previousLength === 0 && !isOnlyTerminalStatusQuery(nextChunk);
        enqueueReplayOutput(
          nextChunk,
          suppressGeneratedInput,
          replayFlow ? () => markTerminalOutputRendered(replayFlow) : undefined,
        );
      }
    } else {
      cancelQueuedOutputWrites();
      semanticHighlighterRef.current?.clear();
      terminal.clear();
      enqueueReplayOutput(
        data,
        !isOnlyTerminalStatusQuery(data),
        replayFlow ? () => markTerminalOutputRendered(replayFlow) : undefined,
      );
    }
    writtenLengthRef.current = data.length;
  }, [
    cancelQueuedOutputWrites,
    data,
    enqueueTerminalOutput,
    liveData,
    liveOutputFlow,
    liveChunks,
    liveSerial,
    replayKey,
    replayThroughSerial,
    streamId,
  ]);

  useEffect(() => {
    const terminal = terminalRef.current;
    if (!terminal || liveSerial === undefined || liveSerial === null || !liveData) return;
    if (liveSerialRef.current === liveSerial) return;
    enqueueTerminalOutput(
      liveData,
      false,
      liveOutputFlow ? () => markTerminalOutputRendered(liveOutputFlow) : undefined,
    );
    liveSerialRef.current = liveSerial;
    writtenLengthRef.current += liveData.length;
  }, [enqueueTerminalOutput, liveData, liveOutputFlow, liveSerial]);

  useEffect(() => {
    const terminal = terminalRef.current;
    if (!terminal || !liveChunks?.length) return;
    let throughSerial = liveChunkSerialRef.current ?? 0;
    const applicationChunks: TerminalLiveOutputChunk[] = [];
    for (const chunk of liveChunks) {
      if (chunk.serial <= throughSerial) continue;
      if (chunk.serial > replayCoveredLiveSerialRef.current) {
        const flow = chunk.flow;
        if (applicationMode) applicationChunks.push(chunk);
        else enqueueTerminalOutput(
          chunk.data,
          false,
          flow ? () => markTerminalOutputRendered(flow) : undefined,
        );
      }
      throughSerial = chunk.serial;
    }
    if (applicationChunks.length) {
      enqueueTerminalOutput(applicationChunks.map((chunk) => chunk.data).join(""), false, () => {
        for (const chunk of applicationChunks) {
          if (chunk.flow) markTerminalOutputRendered(chunk.flow);
        }
      });
    }
    if (throughSerial === (liveChunkSerialRef.current ?? 0)) return;
    liveChunkSerialRef.current = throughSerial;
    onLiveChunksQueuedRef.current?.(throughSerial);
  }, [applicationMode, data, enqueueTerminalOutput, liveChunks]);

  return (
    <div
      className={`zt-xterm-pane${applicationMode ? " zt-xterm-application" : ""}`}
      ref={paneRef}
      onPasteCapture={handlePasteCapture}
      onContextMenu={(event) => {
        event.preventDefault();
        if (!contextMenuEnabled) return;
        setContextMenu({ x: event.clientX, y: event.clientY });
      }}
    >
      <TerminalContextMenu
        menu={contextMenu}
        onClear={() => {
          semanticHighlighterRef.current?.clear();
          terminalRef.current?.clear();
        }}
        onCopy={() => {
          const selection = terminalRef.current?.getSelection();
          if (selection) {
            setClipboardError(null);
            const copy = typeof navigator.clipboard?.writeText === "function"
              ? navigator.clipboard.writeText(selection)
              : Promise.reject(new Error("Clipboard unavailable"));
            void copy.catch(() => setClipboardError("复制失败，请重试。"));
          }
        }}
        onDisconnect={onDisconnect}
        onCloseTerminal={onCloseTerminal}
        onPaste={() => void pasteClipboardText()}
        onReconnect={onReconnect}
        onRestart={onRestart}
        onSearch={() => {
          const term = window.prompt("搜索");
          if (term) searchAddonRef.current?.findNext(term);
        }}
        showClear={contextMenuClearEnabled}
        showSearch={contextMenuSearchEnabled}
        onClose={() => setContextMenu(null)}
      />
      {clipboardError ? <ZtInlineError>{clipboardError}</ZtInlineError> : null}
      {selectionHint ? <div role="status">{selectionHint} <button type="button" onClick={() => setSelectionHint(null)}>关闭提示</button></div> : null}
      <div className="zt-xterm-host" ref={containerRef} />
      {ghostCandidate ? (
        <div className="zt-command-ghost" aria-hidden="true" ref={ghostElementRef}>
          {ghostCandidate.suffix}
        </div>
      ) : null}
    </div>
  );
}

function TerminalContextMenu({
  menu,
  onClear,
  onCopy,
  onDisconnect,
  onClose,
  onCloseTerminal,
  onPaste,
  onReconnect,
  onRestart,
  onSearch,
  showClear,
  showSearch,
}: {
  menu: { x: number; y: number } | null;
  onClear: () => void;
  onCopy: () => void;
  onDisconnect?: () => void;
  onClose: () => void;
  onCloseTerminal?: () => void;
  onPaste: () => void;
  onReconnect?: () => void;
  onRestart?: () => void;
  onSearch: () => void;
  showClear: boolean;
  showSearch: boolean;
}) {
  useEffect(() => {
    if (!menu) return undefined;
    window.addEventListener("click", onClose);
    return () => window.removeEventListener("click", onClose);
  }, [menu, onClose]);

  if (!menu) return null;
  const hasLifecycleActions = Boolean(onRestart || onCloseTerminal);
  const hasConnectionActions = Boolean(onReconnect || onDisconnect);

  return (
    <ZtContextMenu className="zt-context-menu" role="menu" x={menu.x} y={menu.y}>
      <button type="button" role="menuitem" onClick={onCopy}>
        复制
      </button>
      <button type="button" role="menuitem" onClick={onPaste}>
        粘贴
      </button>
      {showClear ? (
        <button type="button" role="menuitem" onClick={onClear}>
          清屏
        </button>
      ) : null}
      {showSearch ? (
        <button type="button" role="menuitem" onClick={onSearch}>
          搜索
        </button>
      ) : null}
      {hasLifecycleActions ? (
        <>
          <div className="zt-context-menu-separator" role="separator" />
          {onRestart ? (
            <button type="button" role="menuitem" onClick={onRestart}>
              重启 CLI
            </button>
          ) : null}
          {onCloseTerminal ? (
            <button type="button" className="zt-delete-button" role="menuitem" onClick={onCloseTerminal}>
              关闭 CLI
            </button>
          ) : null}
        </>
      ) : null}
      {hasConnectionActions ? (
        <>
          <div className="zt-context-menu-separator" role="separator" />
          {onReconnect ? (
            <button type="button" role="menuitem" onClick={onReconnect}>
              重新连接
            </button>
          ) : null}
          {onDisconnect ? (
            <button type="button" role="menuitem" onClick={onDisconnect}>
              断开连接
            </button>
          ) : null}
        </>
      ) : null}
    </ZtContextMenu>
  );
}

function resolveConfiguredTerminalFontSize() {
  const value = window
    .getComputedStyle(document.documentElement)
    .getPropertyValue("--zt-terminal-font-size")
    .trim();
  const size = Number.parseInt(value, 10);
  return Number.isFinite(size) ? size : 13;
}

function resolveTerminalTheme() {
  return document.documentElement.dataset.ztTheme === "light"
    ? DIGE_WHITE_TERMINAL_THEME
    : DIGE_BLACK_TERMINAL_THEME;
}

function resolveTerminalSemanticPalette() {
  return document.documentElement.dataset.ztTheme === "light"
    ? DIGE_WHITE_SEMANTIC_PALETTE
    : DIGE_BLACK_SEMANTIC_PALETTE;
}

function resolveTerminalLineHighlightPalette() {
  return document.documentElement.dataset.ztTheme === "light"
    ? DIGE_WHITE_LINE_HIGHLIGHT_PALETTE
    : DIGE_BLACK_LINE_HIGHLIGHT_PALETTE;
}

function applyTerminalInputState(current: string, suspended: boolean, value: string) {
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

function shouldTabAcceptCandidate(candidate: CommandCompletionCandidate) {
  if (candidate.provider === "path" || candidate.provider === "system") {
    return true;
  }
  // Multi-word history predictions belong to RightArrow so Tab remains available
  // for the remote shell's native context-aware completion (git, kubectl, bash-completion).
  return !/\s/.test(candidate.replacement_text.trim());
}

function isAlternateTerminalBuffer(terminal: Terminal | null) {
  return terminal?.buffer.active.type === "alternate";
}

function prepareReplayOutput(data: string, replayKind: TerminalReplayKind) {
  const tail = replayKind === "screen" || data.length <= MAX_REPLAY_OUTPUT_CHARS
    ? data
    : sliceTerminalTailSafe(data, MAX_REPLAY_OUTPUT_CHARS);
  return tail.replace(TERMINAL_STATUS_QUERY_PATTERN, "");
}

function sliceTerminalChunkSafe(data: string, offset: number, maxLength: number) {
  let end = Math.min(data.length, offset + maxLength);
  // Avoid splitting a UTF-16 surrogate pair across xterm write chunks (INV-04).
  if (end < data.length) {
    const lastCode = data.charCodeAt(end - 1);
    if (lastCode >= 0xd800 && lastCode <= 0xdbff) {
      end = end > offset + 1 ? end - 1 : Math.min(data.length, end + 1);
    }
  }
  return data.slice(offset, end);
}

function sliceTerminalTailSafe(data: string, maxLength: number) {
  if (data.length <= maxLength) return data;
  let start = data.length - maxLength;
  // Avoid starting on a UTF-16 low surrogate (INV-04).
  if (start < data.length) {
    const code = data.charCodeAt(start);
    if (code >= 0xdc00 && code <= 0xdfff) {
      start += 1;
    }
  }
  // Avoid landing mid-ANSI escape sequence when slicing raw terminal history.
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

function isOnlyTerminalStatusQuery(data: string) {
  const withoutQueries = data.replace(TERMINAL_STATUS_QUERY_PATTERN, "");
  if (withoutQueries === data) {
    return false;
  }
  return data.replace(ANSI_CONTROL_SEQUENCE_PATTERN, "").trim().length === 0;
}

function isLiveDataCoveredByReplay(data: string, liveData: string | null, liveSerial: number | null | undefined) {
  if (liveSerial === undefined || liveSerial === null) {
    return false;
  }
  if (!liveData) {
    return true;
  }
  return data.endsWith(liveData);
}

function liveChunksCoveredByReplay(data: string, liveChunks: readonly TerminalLiveOutputChunk[] | null) {
  if (!liveChunks?.length) return false;
  return data.endsWith(liveChunks.map((chunk) => chunk.data).join(""));
}

function isControlCharacter(character: string) {
  return character.charCodeAt(0) < 32 || character.charCodeAt(0) === 127;
}

const TERMINAL_PROTOCOL_RESPONSE_PATTERN =
  /^(?:\x1b\[\d+;\d+R|\x1b\[[?>=]?[\d;]*c|\x1b\[[03]n|\x1b\](?:10|11|12);[^\x07\x1b]*(?:\x07|\x1b\\))$/;

function isTerminalProtocolResponse(value: string) {
  return value.startsWith("\x1b") && TERMINAL_PROTOCOL_RESPONSE_PATTERN.test(value);
}

function countChars(value: string) {
  return Array.from(value).length;
}

function resolveGhostPosition(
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
    maxWidth: Math.max(
      cellWidth,
      (screenRect?.right ?? paneRect.right - 4) - paneRect.left - left,
    ),
    rowHeight,
    top: Math.max(originTop, originTop + Math.min(rows - 1, cursorY) * rowHeight),
  };
}

function hasTerminalTextAfterCursor(terminal: Terminal | null) {
  if (!terminal) return false;
  const buffer = terminal.buffer.active;
  const line = buffer.getLine(buffer.baseY + buffer.cursorY);
  if (!line) return false;
  for (let column = buffer.cursorX; column < Math.min(terminal.cols, line.length); column += 1) {
    if (line.getCell(column)?.getChars().trim()) return true;
  }
  return false;
}

function normalizedCandidatesForInput(candidates: CommandCompletionCandidate[], input: string) {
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
    result.push({
      ...item,
      suffix: item.suffix,
    });
  }
  return result;
}

function projectCandidatesForInput(candidates: CommandCompletionCandidate[], input: string) {
  const inputLength = countChars(input);
  const projected: CommandCompletionCandidate[] = [];
  for (const candidate of candidates) {
    if (candidate.replacement_text.length > input.length && candidate.replacement_text.startsWith(input)) {
      projected.push({
        ...candidate,
        replacement_range: {
          start: candidate.replacement_range.start,
          end: inputLength,
        },
        suffix: candidate.replacement_text.slice(input.length),
      });
    }
  }
  return projected;
}

function completionInputForCandidate(candidate: CommandCompletionCandidate, input: string) {
  if (candidate.replacement_text.startsWith(input)) {
    return candidate.replacement_text.slice(input.length);
  }
  const eraseCount = Math.max(0, countChars(input) - candidate.replacement_range.start);
  const replacement = Array.from(candidate.replacement_text)
    .slice(candidate.replacement_range.start)
    .join("");
  return `${"\x7f".repeat(eraseCount)}${replacement}`;
}
