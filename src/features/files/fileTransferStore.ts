// Author: Liz
import { create } from "zustand";

import { invokeTauri, listenTauri, type UnlistenFn } from "../../lib/tauriClient";
import { unknownErrorMessage } from "../../lib/unknownErrorMessage";
import type {
  FileEntry,
  TransferConflictPolicy,
  TransferDoneEvent,
  TransferEndpoint,
  TransferKind,
  TransferTask,
} from "./fileTypes";
import { listTransferEndpoint } from "./fileTransferApi";
import { nextSelectedFilePaths, type FileSelectionEvent } from "./fileSelectionModel";
import {
  cancelTransferTask,
  clearAllTransferTasks,
  deleteTransferTask,
  pauseTransferTask,
  resumeTransferTask,
  retryTransferTask,
} from "./transferTaskApi";
import { mergeTransferTaskList, newerTransferTask } from "./transferTaskSnapshots";

export type FileTransferSide = "left" | "right";

interface FileTransferViewState {
  left: TransferEndpoint;
  right: TransferEndpoint;
}

interface FileTransferPaneState {
  endpoint: TransferEndpoint;
  entries: FileEntry[];
  selectedPaths: string[];
  selectionAnchorPath: string | null;
  loading: boolean;
  error: string | null;
}

interface TransferEndpointConflict {
  path: string;
}

interface TransferEndpointConflictCheckItem {
  destination: TransferEndpoint;
  kind: TransferKind;
}

interface FileTransferState {
  left: FileTransferPaneState;
  right: FileTransferPaneState;
  transfers: TransferTask[];
  transferLoading: boolean;
  transferError: string | null;
  transferErrorSessionId: string | null;
  conflictPolicy: TransferConflictPolicy;
  defaultLocalPath: string;
  localRoots: string[];
  viewStateInitialized: boolean;
  loadDefaultLocalPath: () => Promise<string>;
  loadLocalRoots: () => Promise<string[]>;
  restoreViewState: () => Promise<FileTransferViewState | null>;
  saveViewState: () => Promise<FileTransferViewState | null>;
  setConflictPolicy: (policy: TransferConflictPolicy) => void;
  setEndpoint: (side: FileTransferSide, endpoint: TransferEndpoint) => void;
  setPath: (side: FileTransferSide, path: string) => void;
  prepareForSession: (savedSessionId: string, remotePath?: string) => Promise<void>;
  selectPath: (side: FileTransferSide, path: string | null, event?: FileSelectionEvent) => void;
  selectPaths: (side: FileTransferSide, paths: string[]) => void;
  loadEndpoint: (side: FileTransferSide) => Promise<void>;
  renameEndpoint: (side: FileTransferSide, from: string, to: string) => Promise<void>;
  deleteEndpoint: (side: FileTransferSide, paths: string[], recursive: boolean) => Promise<void>;
  checkConflicts: (items: TransferEndpointConflictCheckItem[]) => Promise<TransferEndpointConflict[]>;
  enqueueTransfer: (
    source: TransferEndpoint,
    destination: TransferEndpoint,
    options?: {
      kind?: TransferKind;
      conflictPolicy?: TransferConflictPolicy;
      groupId?: string;
      groupName?: string;
    },
  ) => Promise<TransferTask>;
  loadTransfers: () => Promise<void>;
  retryTransfer: (taskId: string) => Promise<void>;
  pauseTransfer: (taskId: string) => Promise<void>;
  resumeTransfer: (taskId: string) => Promise<void>;
  cancelTransfer: (taskId: string) => Promise<void>;
  deleteTransfer: (taskId: string) => Promise<void>;
  pauseTransfers: (taskIds: string[]) => Promise<void>;
  resumeTransfers: (taskIds: string[]) => Promise<void>;
  clearTransfers: () => Promise<void>;
  bindTransferEvents: () => Promise<UnlistenFn>;
}

let localPathRequest: Promise<string> | null = null;
let leftRequestId = 0;
let rightRequestId = 0;
let transferListRequestId = 0;
let prepareSessionRequestId = 0;
const deletedTransferIds = new Set<string>();

const initialLeft: FileTransferPaneState = {
  endpoint: { kind: "local", saved_session_id: null, path: "" },
  entries: [],
  selectedPaths: [],
  selectionAnchorPath: null,
  loading: false,
  error: null,
};

const initialRight: FileTransferPaneState = {
  endpoint: { kind: "saved_session", saved_session_id: null, path: "/" },
  entries: [],
  selectedPaths: [],
  selectionAnchorPath: null,
  loading: false,
  error: null,
};

export const useFileTransferStore = create<FileTransferState>((set, get) => ({
  left: initialLeft,
  right: initialRight,
  transfers: [],
  transferLoading: false,
  transferError: null,
  transferErrorSessionId: null,
  conflictPolicy: "overwrite",
  defaultLocalPath: "",
  localRoots: [],
  viewStateInitialized: false,
  async loadDefaultLocalPath() {
    if (!localPathRequest) {
      localPathRequest = invokeTauri<string>("file_transfer_default_local_path");
    }
    try {
      const path = await localPathRequest;
      set({ defaultLocalPath: path });
      return path;
    } catch (error) {
      localPathRequest = null;
      set({ transferError: fileTransferErrorMessage(error), transferErrorSessionId: null });
      return "";
    }
  },
  async loadLocalRoots() {
    try {
      const roots = await invokeTauri<string[]>("file_transfer_local_roots");
      set({ localRoots: roots });
      return roots;
    } catch (error) {
      set({ transferError: fileTransferErrorMessage(error), transferErrorSessionId: null });
      return [];
    }
  },
  async restoreViewState() {
    const leftEndpoint = get().left.endpoint;
    const rightEndpoint = get().right.endpoint;
    try {
      const viewState = await invokeTauri<FileTransferViewState | null>("file_transfer_view_state_get");
      if (viewState) {
        if (get().left.endpoint === leftEndpoint) get().setEndpoint("left", viewState.left);
        if (get().right.endpoint === rightEndpoint) get().setEndpoint("right", viewState.right);
      }
      set({ viewStateInitialized: true });
      return viewState;
    } catch (error) {
      set({ viewStateInitialized: true, transferError: fileTransferErrorMessage(error), transferErrorSessionId: null });
      return null;
    }
  },
  async saveViewState() {
    const viewState = { left: get().left.endpoint, right: get().right.endpoint };
    if (!isPersistableEndpoint(viewState.left) || !isPersistableEndpoint(viewState.right)) return null;
    try {
      return await invokeTauri<FileTransferViewState>("file_transfer_view_state_save", { viewState });
    } catch (error) {
      set({ transferError: fileTransferErrorMessage(error), transferErrorSessionId: null });
      return null;
    }
  },
  setConflictPolicy: (policy) => set({ conflictPolicy: policy }),
  setEndpoint(side, endpoint) {
    nextPaneRequestId(side);
    const previousEndpoint = get()[side].endpoint;
    const errorSessionId = get().transferErrorSessionId;
    updatePane(set, side, {
      endpoint,
      entries: [],
      selectedPaths: [],
      selectionAnchorPath: null,
      loading: false,
      error: null,
    });
    if (
      errorSessionId &&
      previousEndpoint.kind === "saved_session" &&
      previousEndpoint.saved_session_id === errorSessionId &&
      (endpoint.kind !== "saved_session" || endpoint.saved_session_id !== errorSessionId)
    ) {
      set({ transferError: null, transferErrorSessionId: null });
    }
  },
  setPath(side, path) {
    get().setEndpoint(side, { ...get()[side].endpoint, path });
  },
  async prepareForSession(savedSessionId, remotePath = "/") {
    const requestId = ++prepareSessionRequestId;
    set({ viewStateInitialized: true });
    const defaultLocalPath = get().defaultLocalPath || (await get().loadDefaultLocalPath());
    if (requestId !== prepareSessionRequestId) return;
    get().setEndpoint("left", { kind: "local", saved_session_id: null, path: defaultLocalPath });
    get().setEndpoint("right", { kind: "saved_session", saved_session_id: savedSessionId, path: remotePath || "/" });
    await Promise.all([get().loadEndpoint("left"), get().loadEndpoint("right")]);
    await get().saveViewState();
  },
  selectPath(side, path, event) {
    if (!path) {
      updatePane(set, side, { selectedPaths: [], selectionAnchorPath: null });
      return;
    }
    const pane = get()[side];
    const selectedPaths = nextSelectedFilePaths(pane.entries, pane.selectedPaths, pane.selectionAnchorPath, path, event);
    updatePane(set, side, { selectedPaths, selectionAnchorPath: event?.shiftKey ? pane.selectionAnchorPath : path });
  },
  selectPaths(side, paths) {
    updatePane(set, side, { selectedPaths: paths, selectionAnchorPath: paths.at(-1) ?? null });
  },
  async loadEndpoint(side) {
    const requestId = nextPaneRequestId(side);
    let endpoint = get()[side].endpoint;
    if (endpoint.kind === "local" && !endpoint.path.trim()) {
      const defaultLocalPath = await get().loadDefaultLocalPath();
      endpoint = { ...endpoint, path: defaultLocalPath };
      if (!isCurrentPaneRequest(side, requestId)) return;
      updatePane(set, side, (pane) => ({ endpoint: { ...pane.endpoint, path: defaultLocalPath } }));
    }
    if (endpoint.kind === "saved_session" && !endpoint.saved_session_id) {
      updatePane(set, side, { entries: [], selectedPaths: [], loading: false, error: null });
      return;
    }
    updatePane(set, side, { loading: true, error: null });
    try {
      const entries = await listTransferEndpoint(endpoint);
      if (!isCurrentPaneRequest(side, requestId)) return;
      updatePane(set, side, {
        entries,
        loading: false,
        selectedPaths: [],
        selectionAnchorPath: null,
        error: null,
      });
    } catch (error) {
      if (isCurrentPaneRequest(side, requestId)) {
        updatePane(set, side, { loading: false, error: fileTransferErrorMessage(error) });
      }
    }
  },
  async renameEndpoint(side, from, to) {
    const paneEndpoint = get()[side].endpoint;
    const endpoint = { ...paneEndpoint, path: from };
    try {
      await invokeTauri("file_transfer_rename_endpoint", { endpoint, to });
      if (get()[side].endpoint === paneEndpoint) await get().loadEndpoint(side);
    } catch (error) {
      if (get()[side].endpoint === paneEndpoint) {
        updatePane(set, side, { error: fileTransferErrorMessage(error) });
      }
    }
  },
  async deleteEndpoint(side, paths, recursive) {
    const paneEndpoint = get()[side].endpoint;
    let operationError: unknown = null;
    try {
      for (const path of paths) {
        await invokeTauri("file_transfer_delete_endpoint", {
          endpoint: { ...paneEndpoint, path },
          recursive,
        });
      }
    } catch (error) {
      operationError = error;
    }
    if (get()[side].endpoint !== paneEndpoint) return;
    await get().loadEndpoint(side);
    if (operationError && get()[side].endpoint === paneEndpoint) {
      updatePane(set, side, { error: fileTransferErrorMessage(operationError) });
    }
  },
  checkConflicts(items) {
    return invokeTauri<TransferEndpointConflict[]>("file_transfer_check_conflicts", { items });
  },
  async enqueueTransfer(source, destination, options = {}) {
    const task = await invokeTauri<TransferTask>("file_transfer_enqueue", {
      source,
      destination,
      kind: options.kind,
      conflictPolicy: options.conflictPolicy,
      groupId: options.groupId,
      groupName: options.groupName,
    });
    upsertTransfer(set, task);
    return task;
  },
  async loadTransfers() {
    const requestId = transferListRequestId + 1;
    transferListRequestId = requestId;
    set({ transferLoading: true, transferError: null, transferErrorSessionId: null });
    try {
      const transfers = await invokeTauri<TransferTask[]>("file_transfer_list", { limit: 1000 });
      if (transferListRequestId === requestId) {
        set((state) => ({
          transfers: mergeTransferTaskList(state.transfers, transfers),
          transferLoading: false,
        }));
      }
    } catch (error) {
      if (transferListRequestId === requestId) {
        set({ transferLoading: false, transferError: fileTransferErrorMessage(error), transferErrorSessionId: null });
      }
    }
  },
  async retryTransfer(taskId) {
    await runTransferTaskAction(set, get, taskId, retryTransferTask);
  },
  async pauseTransfer(taskId) {
    await runTransferTaskAction(set, get, taskId, pauseTransferTask);
  },
  async resumeTransfer(taskId) {
    await runTransferTaskAction(set, get, taskId, resumeTransferTask);
  },
  async cancelTransfer(taskId) {
    await runTransferTaskAction(set, get, taskId, cancelTransferTask);
  },
  async deleteTransfer(taskId) {
    await runTransferTaskVoidAction(set, get, taskId, deleteTransferTask);
    deletedTransferIds.add(taskId);
    set((state) => ({ transfers: state.transfers.filter((task) => task.id !== taskId) }));
  },
  async pauseTransfers(taskIds) {
    for (const taskId of taskIds) {
      await get().pauseTransfer(taskId);
    }
  },
  async resumeTransfers(taskIds) {
    for (const taskId of taskIds) {
      await get().resumeTransfer(taskId);
    }
  },
  async clearTransfers() {
    const visibleTaskIds = get().transfers.map((task) => task.id);
    try {
      await clearAllTransferTasks();
      visibleTaskIds.forEach((taskId) => deletedTransferIds.add(taskId));
      set({ transfers: [], transferError: null, transferErrorSessionId: null });
    } catch (error) {
      set({ transferError: fileTransferErrorMessage(error), transferErrorSessionId: null });
      throw error;
    }
  },
  async bindTransferEvents() {
    let progress: UnlistenFn | undefined;
    try {
      progress = await listenTauri<TransferTask>("transfer:progress", (event) => {
        upsertTransfer(set, event.payload);
      });
      const done = await listenTauri<TransferDoneEvent>("transfer:done", (event) => {
        if (event.payload.task) upsertTransfer(set, event.payload.task);
        if (event.payload.error) {
          set({
            transferError: event.payload.error,
            transferErrorSessionId: event.payload.task?.saved_session_id ?? null,
          });
        }
      });
      return () => {
        progress?.();
        done();
      };
    } catch (error) {
      progress?.();
      set({ transferError: fileTransferErrorMessage(error), transferErrorSessionId: null });
      return () => {};
    }
  },
}));

type FileTransferSet = (
  partial: Partial<FileTransferState> | ((state: FileTransferState) => Partial<FileTransferState>),
) => void;

function updatePane(
  set: FileTransferSet,
  side: FileTransferSide,
  update: Partial<FileTransferPaneState> | ((pane: FileTransferPaneState) => Partial<FileTransferPaneState>),
) {
  set((state) => {
    const pane = state[side];
    const next = typeof update === "function" ? update(pane) : update;
    return { [side]: { ...pane, ...next } };
  });
}

function isPersistableEndpoint(endpoint: TransferEndpoint) {
  if (!endpoint.path.trim()) return false;
  return endpoint.kind === "local" || Boolean(endpoint.saved_session_id?.trim());
}

function nextPaneRequestId(side: FileTransferSide) {
  if (side === "left") {
    leftRequestId += 1;
    return leftRequestId;
  }
  rightRequestId += 1;
  return rightRequestId;
}

function isCurrentPaneRequest(side: FileTransferSide, requestId: number) {
  return side === "left" ? leftRequestId === requestId : rightRequestId === requestId;
}

function upsertTransfer(set: FileTransferSet, task: TransferTask) {
  if (deletedTransferIds.has(task.id)) return;
  set((state) => {
    const idx = state.transfers.findIndex((item) => item.id === task.id);
    if (idx < 0) return { transfers: [task, ...state.transfers] };
    const next = newerTransferTask(state.transfers[idx], task);
    if (next === state.transfers[idx]) return state;
    const transfers = state.transfers.slice();
    transfers[idx] = next;
    return { transfers };
  });
}

async function runTransferTaskAction(
  set: FileTransferSet,
  get: () => FileTransferState,
  taskId: string,
  action: (taskId: string) => Promise<TransferTask>,
) {
  try {
    const task = await action(taskId);
    upsertTransfer(set, task);
  } catch (error) {
    const failedTask = get().transfers.find((task) => task.id === taskId);
    set({
      transferError: fileTransferErrorMessage(error),
      transferErrorSessionId: failedTask?.saved_session_id ?? null,
    });
    throw error;
  }
}

async function runTransferTaskVoidAction(
  set: FileTransferSet,
  get: () => FileTransferState,
  taskId: string,
  action: (taskId: string) => Promise<void>,
) {
  try {
    await action(taskId);
  } catch (error) {
    const failedTask = get().transfers.find((task) => task.id === taskId);
    set({
      transferError: fileTransferErrorMessage(error),
      transferErrorSessionId: failedTask?.saved_session_id ?? null,
    });
    throw error;
  }
}

function fileTransferErrorMessage(error: unknown) {
  const message = unknownErrorMessage(error, "文件传输操作失败");
  if (message.includes("reading 'invoke'") || message.includes("transformCallback")) {
    return "文件传输需要 Tauri 运行环境";
  }
  return message;
}
