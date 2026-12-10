// Author: Liz
import { create } from "zustand";
import { reportZmodemDiagnostic } from "./zmodemDiagnostics";
import { writeTerminalBytes } from "./terminalInputApi";
import type { HistoryScopeKind } from "../history/types";

import { invokeTauri, invokeTypedTauri, listenTauri, type UnlistenFn } from "../../lib/tauriClient";
import { useTerminalLayoutStore } from "../terminal-layout/terminalLayoutStore";
import { listSshContainers as listSshContainersApi, type SshContainerInfo } from "./sshContainerApi";
import { parseSimpleCdTarget, trackTerminalInput } from "./terminalCwd";
import {
  abortActiveZmodemTransfer,
  consumeTerminalZmodemData,
  releaseTerminalZmodemRuntime,
} from "./zmodemTransfer";
import * as terminalOutputFlow from "./terminalOutputFlow";
import {
  acknowledgeTerminalOutputFlow,
  openTerminalOutputFlow,
  waitForTerminalOutputRender,
  type DecodedTerminalBinaryFrame,
  type TerminalOutputFlowEvent,
} from "./terminalOutputFlow";
import { TerminalReplayBuffer, type TerminalReplayResult } from "./terminalReplay";
import {
  TerminalRuntimeResourceRegistry,
  type TerminalRuntimeResources,
} from "./terminalRuntimeResources";

type RuntimeSessionKind = "local" | "ssh" | "ssh_container" | "rdp_placeholder";

export interface RuntimeSessionInfo {
  runtime_session_id: string;
  saved_session_id: string | null;
  history_scope_kind: HistoryScopeKind | null;
  history_scope_id: string | null;
  pane_id: string;
  title: string;
  kind: RuntimeSessionKind;
  initial_cwd: string | null;
  current_cwd?: string | null;
  cols: number;
  rows: number;
}

export interface CommandCompletionCandidate {
  provider: "history" | "system" | "path";
  replacement_text: string;
  suffix: string;
  replacement_range: {
    start: number;
    end: number;
  };
  score: number;
  source_label: string;
}

interface TerminalDataEvent {
  runtime_session_id: string;
  data: string;
  data_base64?: string;
  raw_bytes?: Uint8Array;
  generation?: number | null;
  sequence?: number | null;
}

interface TerminalOutputChunk {
  flow?: TerminalOutputFlowEvent;
  serial: number;
  data: string;
}

interface TerminalExitEvent {
  runtime_session_id: string;
  exit_code: number | null;
  message: string | null;
}

interface TerminalHistoryChangedEvent {
  runtime_session_id: string;
}

interface TerminalCompletionReadyEvent {
  saved_session_id: string;
  kind: "commands" | "paths";
}

const MAX_TERMINAL_OUTPUT_CHARS = 50_000;
const MAX_TERMINAL_VISUAL_TAIL_CHARS = 8_000;
const PATH_COMMAND_CONTEXT =
  /^(?:awk|bash|bat|cat|cd|chmod|chown|cmp|code|cp|diff|du|fd|file|find|grep|head|jq|less|ln|ls|mkdir|more|mv|nano|node|python|python3|readlink|realpath|rg|rm|rmdir|rsync|scp|sed|sftp|sh|source|sqlite3|stat|tail|tar|touch|tree|unzip|vi|vim|wc|yq|zip|zsh|\.)(?:\s|$)/i;
const PATH_COMMAND_LOOKUP =
  /^(?:awk|bash|bat|cat|cd|chmod|chown|cmp|code|cp|diff|du|fd|file|find|grep|head|jq|less|ln|ls|mkdir|more|mv|nano|node|python|python3|readlink|realpath|rg|rm|rmdir|rsync|scp|sed|sftp|sh|source|sqlite3|stat|tail|tar|touch|tree|unzip|vi|vim|wc|yq|zip|zsh|\.)\s+/i;
const PATH_SHAPED_TOKEN = /(?:^|\s)(?:~\/|~|\.\.?\/|\/|[^\s]*\/)[^\s]*$/;
const DOCKER_COMPOSE_CONTEXT = /^(?:docker\s+compose|docker-compose)(?:\s|$)/i;
const DOCKER_COMPOSE_PATH_CONTEXT =
  /(?:^|\s)(?:-f|--file|--env-file|--project-directory)(?:=[^\s]*|\s+[^\s]*)?$/i;
const DOCKER_COMPOSE_PATH_LOOKUP =
  /(?:^|\s)(?:-f|--file|--env-file|--project-directory)(?:=[^\s]*|\s+[^\s]*)$/i;

interface TerminalState {
  runtimes: Record<string, RuntimeSessionInfo>;
  outputChunks: Record<string, TerminalOutputChunk[]>;
  inputSerialByRuntime: Record<string, number>;
  bindTerminalEvents: () => Promise<UnlistenFn>;
  openTerminal: (savedSessionId: string, paneId: string, workingDirectory?: string | null) => Promise<RuntimeSessionInfo>;
  openSshContainerTerminal: (
    savedSessionId: string,
    paneId: string,
    containerId: string,
    containerName?: string | null,
  ) => Promise<RuntimeSessionInfo>;
  enterSshContainerRuntime: (
    savedSessionId: string,
    runtimeSessionId: string,
    containerId: string,
  ) => Promise<void>;
  listSshContainers: (savedSessionId: string) => Promise<SshContainerInfo[]>;
  openDefaultLocalTerminal: (paneId: string, workingDirectory?: string | null) => Promise<RuntimeSessionInfo>;
  writeTerminal: (runtimeSessionId: string, data: string, encoding?: "binary") => Promise<void>;
  suggestCompletion: (
    runtimeSessionId: string,
    input: string,
    cursor: number,
    cwd?: string | null,
  ) => Promise<CommandCompletionCandidate[]>;
  resolveCwd: (
    runtimeSessionId: string,
    currentCwd: string | null,
    target: string | null,
  ) => Promise<string | null>;
  recordCwd: (runtimeSessionId: string, cwd: string) => void;
  resizeTerminal: (runtimeSessionId: string, cols: number, rows: number) => Promise<void>;
  closeTerminal: (runtimeSessionId: string, options?: { releaseExternalSession?: boolean }) => Promise<void>;
  forgetTerminalRuntime: (runtimeSessionId: string) => void;
  appendOutput: (runtimeSessionId: string, data: string) => Promise<void>;
  getOutputTail: (runtimeSessionId: string) => string;
  getReplayOutput: (runtimeSessionId: string) => TerminalReplayResult;
  getVisualOutputTail: (runtimeSessionId: string) => string;
  getVisualOutputTailSnapshot: () => Record<string, string>;
  beginLiveOutput: (runtimeSessionId: string) => () => void;
  discardLiveOutputChunks: (runtimeSessionId: string, throughSerial: number) => void;
}

let terminalEventBinding: Promise<UnlistenFn> | null = null;
let terminalEventSubscribers = 0;
const terminalRuntimeResources = new TerminalRuntimeResourceRegistry();
const cwdUpdateGenerations = new WeakMap<TerminalRuntimeResources, number>();
const completionReadyListeners = new Map<string, Set<() => void>>();

export function subscribeCompletionReady(savedSessionId: string, listener: () => void) {
  let listeners = completionReadyListeners.get(savedSessionId);
  if (!listeners) {
    listeners = new Set();
    completionReadyListeners.set(savedSessionId, listeners);
  }
  listeners.add(listener);
  return () => {
    const active = completionReadyListeners.get(savedSessionId);
    if (!active) return;
    active.delete(listener);
    if (active.size === 0) {
      completionReadyListeners.delete(savedSessionId);
    }
  };
}

function notifyCompletionReady(savedSessionId: string) {
  const listeners = completionReadyListeners.get(savedSessionId);
  if (!listeners) return;
  for (const listener of listeners) {
    listener();
  }
}

function nextCwdUpdateGeneration(resources: TerminalRuntimeResources) {
  const generation = (cwdUpdateGenerations.get(resources) ?? 0) + 1;
  cwdUpdateGenerations.set(resources, generation);
  return generation;
}

function publishRuntimeCwd(runtimeSessionId: string, resources: TerminalRuntimeResources, cwd: string) {
  if (!terminalRuntimeResources.isCurrent(runtimeSessionId, resources)) return;
  useTerminalStore.setState((state) => {
    const runtime = state.runtimes[runtimeSessionId];
    if (!runtime) return state;
    resources.knownCwd = cwd;
    if (runtime.current_cwd === cwd) return state;
    return { runtimes: { ...state.runtimes, [runtimeSessionId]: { ...runtime, current_cwd: cwd } } };
  });
}

export function resetTerminalOutputCachesForTest() {
  terminalRuntimeResources.clear();
}

export const useTerminalStore = create<TerminalState>((set, get) => ({
  runtimes: {},
  outputChunks: {},
  inputSerialByRuntime: {},
  bindTerminalEvents() {
    terminalEventSubscribers += 1;
    if (!terminalEventBinding) {
      if ("setTerminalBinaryFrameHandler" in terminalOutputFlow) {
        terminalOutputFlow.setTerminalBinaryFrameHandler((runtimeSessionId, frame) => {
          consumeTerminalBinaryFrame(runtimeSessionId, frame, get);
        });
      }
      terminalEventBinding = Promise.all([
        listenTauri<TerminalDataEvent>("terminal:data", (event) => {
          consumeTerminalDataEvent(event.payload, get);
        }),
        listenTauri<TerminalExitEvent>("terminal:exit", (event) => {
          const message = terminalExitMessage(event.payload);
          get().appendOutput(event.payload.runtime_session_id, `\r\n[已断开] ${message}\r\n`);
          useTerminalLayoutStore.getState().markRuntimeExited(
            event.payload.runtime_session_id,
            message,
            get().getVisualOutputTail(event.payload.runtime_session_id),
          );
          get().forgetTerminalRuntime(event.payload.runtime_session_id);
        }),
        listenTauri<TerminalHistoryChangedEvent>("terminal:history-changed", (event) => {
          set((state) => ({
            inputSerialByRuntime: {
              ...state.inputSerialByRuntime,
              [event.payload.runtime_session_id]:
                (state.inputSerialByRuntime[event.payload.runtime_session_id] ?? 0) + 1,
            },
          }));
        }),
        listenTauri<TerminalCompletionReadyEvent>("terminal:completion-ready", (event) => {
          notifyCompletionReady(event.payload.saved_session_id);
        }),
      ]).then(async ([unlistenData, unlistenExit, unlistenHistory, unlistenCompletionReady]) => {
        await Promise.all(
          Object.keys(get().runtimes).map((runtimeSessionId) => ensureTerminalOutputFlow(runtimeSessionId)),
        );
        return () => {
          if ("setTerminalBinaryFrameHandler" in terminalOutputFlow) {
            terminalOutputFlow.setTerminalBinaryFrameHandler(null);
          }
          unlistenData();
          unlistenExit();
          unlistenHistory();
          unlistenCompletionReady();
        };
      });
    }
    let released = false;
    return Promise.resolve(() => {
      if (released) return;
      released = true;
      terminalEventSubscribers = Math.max(0, terminalEventSubscribers - 1);
      if (terminalEventSubscribers === 0) {
        void terminalEventBinding?.then((unlisten) => {
          if (terminalEventSubscribers === 0) {
            unlisten();
            terminalEventBinding = null;
          }
        });
      }
    });
  },
  async openTerminal(savedSessionId, paneId, workingDirectory) {
    const runtime = await invokeTauri<RuntimeSessionInfo>("terminal_open", {
      savedSessionId,
      paneId,
      workingDirectory,
    });
    set((state) => ({
      runtimes: { ...state.runtimes, [runtime.runtime_session_id]: runtime },
    }));
    void ensureTerminalOutputFlow(runtime.runtime_session_id);
    return runtime;
  },
  async openSshContainerTerminal(savedSessionId, paneId, containerId, containerName) {
    const runtime = await invokeTauri<RuntimeSessionInfo>("terminal_open_ssh_container", {
      savedSessionId,
      paneId,
      containerId,
      containerName,
    });
    set((state) => ({
      runtimes: { ...state.runtimes, [runtime.runtime_session_id]: runtime },
    }));
    void ensureTerminalOutputFlow(runtime.runtime_session_id);
    return runtime;
  },
  async enterSshContainerRuntime(savedSessionId, runtimeSessionId, containerId) {
    await invokeTauri("ssh_container_enter_runtime", {
      savedSessionId,
      runtimeSessionId,
      containerId,
    });
    set((state) => ({
      inputSerialByRuntime: {
        ...state.inputSerialByRuntime,
        [runtimeSessionId]: (state.inputSerialByRuntime[runtimeSessionId] ?? 0) + 1,
      },
    }));
  },
  async listSshContainers(savedSessionId) {
    return listSshContainersApi(savedSessionId);
  },
  async openDefaultLocalTerminal(paneId, workingDirectory) {
    const runtime = await invokeTauri<RuntimeSessionInfo>("terminal_open_default_local", {
      paneId,
      workingDirectory,
    });
    set((state) => ({
      runtimes: { ...state.runtimes, [runtime.runtime_session_id]: runtime },
    }));
    void ensureTerminalOutputFlow(runtime.runtime_session_id);
    return runtime;
  },
  async writeTerminal(runtimeSessionId, data, encoding) {
    if (encoding === "binary") {
      await writeTerminalBytes(runtimeSessionId, Array.from(data, character => character.charCodeAt(0) & 255));
      return;
    }
    if (data === "\x03") {
      reportZmodemDiagnostic("frontend-ctrl-c", "", runtimeSessionId);
      abortActiveZmodemTransfer(runtimeSessionId);
    } else if (data === "\x18") {
      abortActiveZmodemTransfer(runtimeSessionId);
    }
    const resources = terminalRuntimeResources.acquire(runtimeSessionId);
    await invokeTypedTauri("terminal_write", { runtimeSessionId, data });
    if (!terminalRuntimeResources.isCurrent(runtimeSessionId, resources)) return;
    const tracked = trackTerminalInput(resources.commandInput, data);
    resources.commandInput = tracked.buffer;
    for (const command of tracked.submittedCommands) {
      if (command.trim() === "rz") reportZmodemDiagnostic("frontend-rz", "", runtimeSessionId);
      const parsedCd = parseSimpleCdTarget(command);
      if (parsedCd) queueRuntimeCwdResolution(runtimeSessionId, parsedCd.target, resources, get);
    }
    if (isSubmittedTerminalInput(data)) {
      set((state) => ({
        inputSerialByRuntime: {
          ...state.inputSerialByRuntime,
          [runtimeSessionId]: (state.inputSerialByRuntime[runtimeSessionId] ?? 0) + 1,
        },
      }));
    }
  },
  async suggestCompletion(runtimeSessionId, input, cursor, cwd) {
    const resources = terminalRuntimeResources.acquire(runtimeSessionId);
    const generation = resources.completionRequestGeneration + 1;
    resources.completionRequestGeneration = generation;
    if (cwd && !resources.knownCwd && !resources.cwdResolution) {
      resources.knownCwd = cwd;
    }
    await resources.cwdResolution?.catch(() => undefined);
    if (!terminalRuntimeResources.isCurrent(runtimeSessionId, resources)) return [];
    const request = {
      runtime_session_id: runtimeSessionId,
      input,
      cursor,
      limit: 8,
      cwd: resources.knownCwd ?? cwd,
    };
    let candidates = await invokeTauri<CommandCompletionCandidate[]>("command_completion_suggest", { request });
    const pathCompletion = isPathCompletionInput(input);
    if (pathCompletion) {
      candidates = candidates.filter((candidate) => candidate.provider === "path");
    }
    if (
      get().runtimes[runtimeSessionId]?.kind !== "ssh" ||
      !isPathCompletionLookupInput(input) ||
      candidates.length > 0
    ) {
      return candidates;
    }
    const savedSessionId = get().runtimes[runtimeSessionId]?.saved_session_id ?? null;
    for (const retryDelay of [300, 500]) {
      await waitForCompletionReadyOrDelay(savedSessionId, retryDelay);
      if (
        !terminalRuntimeResources.isCurrent(runtimeSessionId, resources) ||
        resources.completionRequestGeneration !== generation
      ) {
        return candidates;
      }
      candidates = await invokeTauri<CommandCompletionCandidate[]>("command_completion_suggest", { request });
      candidates = candidates.filter((candidate) => candidate.provider === "path");
      if (candidates.length > 0) break;
    }
    return candidates;
  },
  async resolveCwd(runtimeSessionId, currentCwd, target) {
    const resources = terminalRuntimeResources.acquire(runtimeSessionId);
    const generation = nextCwdUpdateGeneration(resources);
    const resolved = await invokeTauri<string | null>("command_completion_resolve_cwd", {
      request: {
        runtime_session_id: runtimeSessionId,
        current_cwd: currentCwd,
        target,
      },
    });
    if (resolved && cwdUpdateGenerations.get(resources) === generation) {
      publishRuntimeCwd(runtimeSessionId, resources, resolved);
    }
    return resolved;
  },
  recordCwd(runtimeSessionId, cwd) {
    if (get().runtimes[runtimeSessionId] && cwd.trim()) {
      const resources = terminalRuntimeResources.acquire(runtimeSessionId);
      nextCwdUpdateGeneration(resources);
      publishRuntimeCwd(runtimeSessionId, resources, cwd);
    }
  },
  async resizeTerminal(runtimeSessionId, cols, rows) {
    await invokeTypedTauri("terminal_resize", { runtimeSessionId, cols, rows });
    terminalRuntimeResources.get(runtimeSessionId)?.replayBuffer?.resize(cols, rows);
    set((state) => {
      const runtime = state.runtimes[runtimeSessionId];
      if (!runtime) return state;
      return {
        runtimes: {
          ...state.runtimes,
          [runtimeSessionId]: { ...runtime, cols, rows },
        },
      };
    });
  },
  async closeTerminal(runtimeSessionId, options) {
    await invokeTypedTauri("terminal_close", {
      runtimeSessionId,
      releaseExternalSession: options?.releaseExternalSession,
    });
    get().forgetTerminalRuntime(runtimeSessionId);
  },
  forgetTerminalRuntime(runtimeSessionId) {
    releaseTerminalZmodemRuntime(runtimeSessionId);
    set((state) => {
      const { [runtimeSessionId]: _runtime, ...runtimes } = state.runtimes;
      const { [runtimeSessionId]: _outputChunk, ...outputChunks } = state.outputChunks;
      const { [runtimeSessionId]: _inputSerial, ...inputSerialByRuntime } = state.inputSerialByRuntime;
      terminalRuntimeResources.release(runtimeSessionId);
      return { runtimes, outputChunks, inputSerialByRuntime };
    });
  },
  appendOutput(runtimeSessionId, data) {
    const resources = terminalRuntimeResources.acquire(runtimeSessionId);
    resources.outputTail = trimTerminalOutput(`${resources.outputTail}${data}`);
    resources.visualOutputTail = trimTerminalVisualTail(`${resources.visualOutputTail}${data}`);
    const replayed = replayBufferFor(resources, get().runtimes[runtimeSessionId]).append(data);
    resources.replayAppendCapture?.push(replayed);
    if (resources.liveOutputSubscriptions <= 0) {
      return replayed;
    }
    const nextChunk = { serial: (resources.outputSerial += 1), data };
    if (resources.liveOutputBatchCapture) {
      resources.liveOutputBatchCapture.push(nextChunk);
      return replayed;
    }
    set((state) => ({
      outputChunks: {
        ...state.outputChunks,
        [runtimeSessionId]: [...(state.outputChunks[runtimeSessionId] ?? []), nextChunk],
      },
    }));
    return replayed;
  },
  getOutputTail(runtimeSessionId) {
    return terminalRuntimeResources.get(runtimeSessionId)?.outputTail ?? "";
  },
  getReplayOutput(runtimeSessionId) {
    const resources = terminalRuntimeResources.get(runtimeSessionId);
    const rawOutput = resources?.outputTail ?? "";
    const throughSerial = resources?.outputSerial ?? 0;
    const replay = resources?.replayBuffer?.replay(rawOutput) ?? { data: rawOutput, kind: "raw" as const };
    if (replay instanceof Promise) {
      return replay.then((resolved) => ({ ...resolved, throughSerial }));
    }
    return { ...replay, throughSerial };
  },
  getVisualOutputTail(runtimeSessionId) {
    return terminalRuntimeResources.get(runtimeSessionId)?.visualOutputTail ?? "";
  },
  getVisualOutputTailSnapshot() {
    return terminalRuntimeResources.visualOutputTailSnapshot();
  },
  beginLiveOutput(runtimeSessionId) {
    const resources = terminalRuntimeResources.acquire(runtimeSessionId);
    resources.liveOutputSubscriptions += 1;
    void ensureTerminalOutputFlow(runtimeSessionId, resources);
    return () => {
      if (!terminalRuntimeResources.isCurrent(runtimeSessionId, resources)) return;
      const nextCount = Math.max(0, resources.liveOutputSubscriptions - 1);
      if (nextCount === 0) {
        resources.liveOutputSubscriptions = 0;
        set((state) => {
          const { [runtimeSessionId]: _outputChunk, ...outputChunks } = state.outputChunks;
          return { outputChunks };
        });
      } else {
        resources.liveOutputSubscriptions = nextCount;
      }
    };
  },
  discardLiveOutputChunks(runtimeSessionId, throughSerial) {
    set((state) => {
      const chunks = state.outputChunks[runtimeSessionId];
      if (!chunks?.length) return state;
      const remaining = chunks.filter((chunk) => chunk.serial > throughSerial);
      if (remaining.length === chunks.length) return state;
      if (remaining.length === 0) {
        const { [runtimeSessionId]: _outputChunks, ...outputChunks } = state.outputChunks;
        return { outputChunks };
      }
      return {
        outputChunks: {
          ...state.outputChunks,
          [runtimeSessionId]: remaining,
        },
      };
    });
  },
}));

function consumeTerminalDataEvent(event: TerminalDataEvent, getState: () => TerminalState) {
  const runtimeSessionId = event.runtime_session_id;
  const resources = terminalRuntimeResources.acquire(runtimeSessionId);
  const replayAppends: Promise<void>[] = [];
  const liveOutputBatch: Array<{ serial: number; data: string }> = [];
  resources.replayAppendCapture = replayAppends;
  resources.liveOutputBatchCapture = liveOutputBatch;
  try {
    consumeTerminalZmodemData(
      {
        runtimeSessionId,
        data: event.data,
        dataBase64: event.data_base64,
        rawBytes: event.raw_bytes,
      },
      { appendOutput: getState().appendOutput },
    );
  } finally {
    resources.replayAppendCapture = null;
    resources.liveOutputBatchCapture = null;
  }
  const waitsForRenderedOutput = replayAppends.length > 0;

  const flowEvent: TerminalOutputFlowEvent = {
    runtimeSessionId,
    generation: event.generation,
    sequence: event.sequence,
  };
  if (liveOutputBatch.length > 0) {
    const lastIndex = liveOutputBatch.length - 1;
    const committedBatch: TerminalOutputChunk[] = liveOutputBatch.map((chunk, index) =>
      index === lastIndex ? { ...chunk, flow: flowEvent } : chunk,
    );
    useTerminalStore.setState((state) => ({
      outputChunks: {
        ...state.outputChunks,
        [runtimeSessionId]: [...(state.outputChunks[runtimeSessionId] ?? []), ...committedBatch],
      },
    }));
  }
  const acknowledge = resources.outputAckChain
    .catch(() => undefined)
    .then(async () => {
      await Promise.all(replayAppends);
      if (!terminalRuntimeResources.isCurrent(runtimeSessionId, resources)) return;
      await ensureTerminalOutputFlow(runtimeSessionId, resources);
      if (!terminalRuntimeResources.isCurrent(runtimeSessionId, resources)) return;
      if (waitsForRenderedOutput) {
        await waitForTerminalOutputRender(flowEvent);
      }
      if (!terminalRuntimeResources.isCurrent(runtimeSessionId, resources)) return;
      await acknowledgeTerminalOutputFlow(flowEvent);
    })
    .catch(() => undefined);
  resources.outputAckChain = acknowledge;
}

function consumeTerminalBinaryFrame(
  runtimeSessionId: string,
  frame: DecodedTerminalBinaryFrame,
  getState: () => TerminalState,
) {
  consumeTerminalDataEvent(
    {
      runtime_session_id: runtimeSessionId,
      data: frame.data,
      raw_bytes: frame.rawBytes,
      generation: frame.generation,
      sequence: frame.sequence,
    },
    getState,
  );
}

function ensureTerminalOutputFlow(
  runtimeSessionId: string,
  resources = terminalRuntimeResources.acquire(runtimeSessionId),
) {
  if (resources.outputFlowRelease) return Promise.resolve();
  if (resources.outputFlowOpen) return resources.outputFlowOpen;
  const opening = openTerminalOutputFlow(runtimeSessionId)
    .then((release) => {
      if (!terminalRuntimeResources.isCurrent(runtimeSessionId, resources)) {
        release();
        return;
      }
      resources.outputFlowRelease = release;
    })
    .catch(() => undefined);
  resources.outputFlowOpen = opening;
  void opening.then(() => {
    if (terminalRuntimeResources.isCurrent(runtimeSessionId, resources) && resources.outputFlowOpen === opening) {
      resources.outputFlowOpen = null;
    }
  });
  return opening;
}

function queueRuntimeCwdResolution(
  runtimeSessionId: string,
  target: string | null,
  resources: TerminalRuntimeResources,
  getState: () => TerminalState,
) {
  const previous = resources.cwdResolution ?? Promise.resolve();
  const current = previous.catch(() => undefined).then(async () => {
    if (!terminalRuntimeResources.isCurrent(runtimeSessionId, resources)) return;
    const generation = nextCwdUpdateGeneration(resources);
    const currentCwd = resources.knownCwd
      ?? getState().runtimes[runtimeSessionId]?.initial_cwd
      ?? null;
    const resolved = await invokeTauri<string | null>("command_completion_resolve_cwd", {
      request: {
        runtime_session_id: runtimeSessionId,
        current_cwd: currentCwd,
        target,
      },
    });
    if (resolved && cwdUpdateGenerations.get(resources) === generation) {
      publishRuntimeCwd(runtimeSessionId, resources, resolved);
    }
  });
  resources.cwdResolution = current;
  const release = () => {
    if (terminalRuntimeResources.isCurrent(runtimeSessionId, resources) && resources.cwdResolution === current) {
      resources.cwdResolution = null;
    }
  };
  void current.then(release, release);
}

function isPathCompletionInput(input: string) {
  const segment = input.split(/[|;&](?![|&])/).at(-1)?.trimStart() ?? "";
  return PATH_COMMAND_CONTEXT.test(segment) || PATH_SHAPED_TOKEN.test(segment) || (
    DOCKER_COMPOSE_CONTEXT.test(segment) && DOCKER_COMPOSE_PATH_CONTEXT.test(segment)
  );
}

function isPathCompletionLookupInput(input: string) {
  const segment = input.split(/[|;&](?![|&])/).at(-1)?.trimStart() ?? "";
  return PATH_COMMAND_LOOKUP.test(segment) || PATH_SHAPED_TOKEN.test(segment) || (
    DOCKER_COMPOSE_CONTEXT.test(segment) && DOCKER_COMPOSE_PATH_LOOKUP.test(segment)
  );
}

function waitForCompletionReadyOrDelay(savedSessionId: string | null, milliseconds: number) {
  if (!savedSessionId) {
    return new Promise<void>((resolve) => window.setTimeout(resolve, milliseconds));
  }
  return new Promise<void>((resolve) => {
    let settled = false;
    const finish = () => {
      if (settled) return;
      settled = true;
      window.clearTimeout(timer);
      unsubscribe();
      resolve();
    };
    const unsubscribe = subscribeCompletionReady(savedSessionId, finish);
    const timer = window.setTimeout(finish, milliseconds);
  });
}

function isSubmittedTerminalInput(data: string) {
  return data.includes("\r") || data.includes("\n");
}

function terminalExitMessage(event: TerminalExitEvent) {
  const message = event.message?.trim();
  if (message) return message;
  return event.exit_code === null ? "终端已退出" : `终端已退出（退出码 ${event.exit_code}）`;
}

function sliceTailPreservingSurrogatesAndAnsi(output: string, maxChars: number) {
  if (output.length <= maxChars) {
    return output;
  }
  let start = output.length - maxChars;
  if (start < output.length) {
    const code = output.charCodeAt(start);
    if (code >= 0xdc00 && code <= 0xdfff) {
      start += 1;
    }
  }
  const lookbackStart = Math.max(0, start - 64);
  const lastEsc = output.lastIndexOf("\x1b", start - 1);
  if (lastEsc >= lookbackStart) {
    const afterEsc = output.slice(lastEsc, Math.min(output.length, start + 64));
    const completeMatch = /^(?:\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_])/.exec(afterEsc);
    if (completeMatch && lastEsc + completeMatch[0].length > start) {
      start = lastEsc + completeMatch[0].length;
    }
  }
  return output.slice(start);
}

function trimTerminalOutput(output: string) {
  return sliceTailPreservingSurrogatesAndAnsi(output, MAX_TERMINAL_OUTPUT_CHARS);
}

function trimTerminalVisualTail(output: string) {
  return sliceTailPreservingSurrogatesAndAnsi(output, MAX_TERMINAL_VISUAL_TAIL_CHARS);
}

function replayBufferFor(resources: TerminalRuntimeResources, runtime: RuntimeSessionInfo | undefined) {
  if (resources.replayBuffer) {
    return resources.replayBuffer;
  }
  const buffer = new TerminalReplayBuffer(runtime?.cols, runtime?.rows);
  resources.replayBuffer = buffer;
  return buffer;
}
