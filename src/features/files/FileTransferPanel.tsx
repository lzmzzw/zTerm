// Author: Liz
import { ArrowLeft, ArrowRight } from "lucide-react";
import { type CSSProperties, type MouseEvent, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useShallow } from "zustand/react/shallow";

import { ZtConfirmDialog, ZtContextMenu, ZtInlineError, ZtPromptDialog } from "../../components/ZtUi";
import { pickStoreKeys } from "../../lib/pickStoreKeys";
import { unknownErrorMessage } from "../../lib/unknownErrorMessage";
import type { AppLanguage } from "../settings/settingsStore";
import { useSessionStore } from "../sessions/sessionStore";
import { buildSessionTreeListItems } from "../sessions/sessionTreeModel";
import { FileTransferEndpointPane } from "./FileTransferEndpointPane";
import { TransferPanel } from "./TransferPanel";
import type { FileEntry, TransferEndpoint, TransferKind } from "./fileTypes";
import {
  endpointTargetPath,
  parentEndpointPath,
  transferKindFromFileKind,
} from "./fileTransferPaths";
import { listTransferEndpoint } from "./fileTransferApi";
import { useFileTransferStore, type FileTransferSide } from "./fileTransferStore";
import { resolveFileIcon } from "./fileExplorerPresentation";
import {
  createTransferTaskGroupMeta,
  expandTransferPlans,
  type TransferTaskGroupMeta,
} from "./transferTaskGroups";

interface FileTransferPanelProps {
  language?: AppLanguage;
}

type DragState = {
  sourceSide: FileTransferSide;
  paths: string[];
};

type PointerDragState = {
  sourceSide: FileTransferSide;
  entry: FileEntry;
  startX: number;
  startY: number;
  active: boolean;
};

type DragPreviewState = {
  entry: FileEntry;
  count: number;
  clientX: number;
  clientY: number;
};

type TransferPlan = {
  source: TransferEndpoint;
  destination: TransferEndpoint;
  kind: TransferKind;
};

type FileContextMenuState = {
  side: FileTransferSide;
  entries: FileEntry[];
  x: number;
  y: number;
};

const MIN_FILE_TRANSFER_PANES_HEIGHT = 200;
const MIN_TRANSFER_DOCK_HEIGHT = 120;
const POINTER_DRAG_THRESHOLD = 6;

function availableFileTransferEndpoint(
  endpoint: TransferEndpoint,
  side: FileTransferSide,
  defaultLocalPath: string,
  remoteSessions: Array<{ id: string }>,
): TransferEndpoint {
  if (endpoint.kind === "local") {
    return { kind: "local", saved_session_id: null, path: endpoint.path.trim() || defaultLocalPath };
  }
  if (endpoint.saved_session_id && remoteSessions.some((session) => session.id === endpoint.saved_session_id)) {
    return { ...endpoint, path: endpoint.path.trim() || "/" };
  }
  if (side === "right" && remoteSessions[0]) {
    return { kind: "saved_session", saved_session_id: remoteSessions[0].id, path: "/" };
  }
  return { kind: "local", saved_session_id: null, path: defaultLocalPath };
}

export function FileTransferPanel({ language: _language = "zhCN" }: FileTransferPanelProps) {
  const { groups, sessions, loadSessions } = useSessionStore(
    useShallow((state) => pickStoreKeys(state, ["groups", "sessions", "loadSessions"])),
  );
  const remoteSessionTreeItems = useMemo(
    () =>
      buildSessionTreeListItems({
        groups,
        sessions: sessions.filter((session) => session.type === "ssh" || session.type === "sftp" || session.type === "ftp"),
        hideEmptyGroups: true,
      }),
    [groups, sessions],
  );
  const {
    left, right, transfers, transferLoading, transferError, conflictPolicy, defaultLocalPath,
    loadDefaultLocalPath, localRoots, loadLocalRoots, restoreViewState, saveViewState,
    setEndpoint, setPath, selectPath, selectPaths, loadEndpoint, renameEndpoint, deleteEndpoint,
    checkConflicts, enqueueTransfer, loadTransfers, bindTransferEvents, retryTransfer,
    pauseTransfer, resumeTransfer, cancelTransfer, deleteTransfer, pauseTransfers, resumeTransfers, clearTransfers,
  } = useFileTransferStore(
    useShallow((state) => pickStoreKeys(state, [
      "left", "right", "transfers", "transferLoading", "transferError", "conflictPolicy", "defaultLocalPath",
      "loadDefaultLocalPath", "localRoots", "loadLocalRoots", "restoreViewState", "saveViewState",
      "setEndpoint", "setPath", "selectPath", "selectPaths", "loadEndpoint", "renameEndpoint", "deleteEndpoint",
      "checkConflicts", "enqueueTransfer", "loadTransfers", "bindTransferEvents", "retryTransfer",
      "pauseTransfer", "resumeTransfer", "cancelTransfer", "deleteTransfer", "pauseTransfers", "resumeTransfers", "clearTransfers",
    ])),
  );
  const [showHidden, setShowHidden] = useState<Record<FileTransferSide, boolean>>({ left: false, right: false });
  const [dragState, setDragState] = useState<DragState | null>(null);
  const [dragPreview, setDragPreview] = useState<DragPreviewState | null>(null);
  const [pendingOverwrite, setPendingOverwrite] = useState<{
    count: number;
    plans: TransferPlan[];
    groupMeta: TransferTaskGroupMeta;
  } | null>(null);
  const [contextMenu, setContextMenu] = useState<FileContextMenuState | null>(null);
  const [renameEntry, setRenameEntry] = useState<{ side: FileTransferSide; entry: FileEntry } | null>(null);
  const [deleteEntries, setDeleteEntries] = useState<{ side: FileTransferSide; entries: FileEntry[] } | null>(null);
  const [transferDockCollapsed, setTransferDockCollapsed] = useState(true);
  const [transferDockHeight, setTransferDockHeight] = useState<number | null>(null);
  const [transferPreparing, setTransferPreparing] = useState(false);
  const [transferPreparationError, setTransferPreparationError] = useState<string | null>(null);
  const [viewStateReady, setViewStateReady] = useState(false);
  const [collapsedEndpointGroupKeys, setCollapsedEndpointGroupKeys] = useState<Set<string>>(() => new Set());
  const dragStateRef = useRef<DragState | null>(null);
  const pointerDragRef = useRef<PointerDragState | null>(null);
  const transferPreparingRef = useRef(false);

  useEffect(() => {
    setRenameEntry(null);
    setDeleteEntries(null);
    setContextMenu(null);
  }, [left.endpoint, right.endpoint]);

  useEffect(() => {
    void loadLocalRoots();
  }, [loadLocalRoots]);

  useEffect(() => {
    let mounted = true;
    void (async () => {
      const [, localPath] = await Promise.all([loadSessions(), loadDefaultLocalPath()]);
      if (!useFileTransferStore.getState().viewStateInitialized) {
        await restoreViewState();
      }
      if (!mounted) return;

      const sessionSnapshot = useSessionStore.getState();
      const availableRemoteSessions = buildSessionTreeListItems({
        groups: sessionSnapshot.groups,
        sessions: sessionSnapshot.sessions.filter(
          (session) => session.type === "ssh" || session.type === "sftp" || session.type === "ftp",
        ),
        hideEmptyGroups: true,
      }).flatMap((item) => (item.kind === "session" ? [item.session] : []));
      const current = useFileTransferStore.getState();
      setEndpoint(
        "left",
        availableFileTransferEndpoint(current.left.endpoint, "left", localPath, availableRemoteSessions),
      );
      setEndpoint(
        "right",
        availableFileTransferEndpoint(current.right.endpoint, "right", localPath, availableRemoteSessions),
      );
      await Promise.all([loadEndpoint("left"), loadEndpoint("right")]);
      if (mounted) setViewStateReady(true);
    })();
    return () => {
      mounted = false;
    };
  }, [loadDefaultLocalPath, loadEndpoint, loadSessions, restoreViewState, setEndpoint]);

  useEffect(() => {
    let mounted = true;
    let cleanup: (() => void) | null = null;
    void bindTransferEvents().then((unlisten) => {
      if (mounted) {
        cleanup = unlisten;
      } else {
        unlisten();
      }
    });
    void loadTransfers();
    return () => {
      mounted = false;
      cleanup?.();
    };
  }, [bindTransferEvents, loadTransfers]);

  useEffect(() => {
    if (!viewStateReady) return undefined;
    const timeout = window.setTimeout(() => {
      void saveViewState();
    }, 250);
    return () => window.clearTimeout(timeout);
  }, [
    left.endpoint.kind,
    left.endpoint.path,
    left.endpoint.saved_session_id,
    right.endpoint.kind,
    right.endpoint.path,
    right.endpoint.saved_session_id,
    saveViewState,
    viewStateReady,
  ]);

  useEffect(() => {
    if (!contextMenu) return undefined;
    const closeMenu = () => setContextMenu(null);
    window.addEventListener("click", closeMenu);
    return () => window.removeEventListener("click", closeMenu);
  }, [contextMenu]);

  function openEntryContextMenu(side: FileTransferSide, entry: FileEntry, event: MouseEvent<HTMLButtonElement>) {
    event.preventDefault();
    event.stopPropagation();
    const pane = side === "left" ? left : right;
    if (pane.loading) return;
    const entries = pane.selectedPaths.includes(entry.path)
      ? pane.entries.filter((item) => pane.selectedPaths.includes(item.path))
      : [entry];
    if (!pane.selectedPaths.includes(entry.path)) selectPath(side, entry.path);
    setContextMenu({ side, entries, x: event.clientX, y: event.clientY });
  }

  async function transferSelected(sourceSide: FileTransferSide) {
    const sourcePane = sourceSide === "left" ? left : right;
    await transferPaths(sourceSide, sourcePane.selectedPaths);
  }

  async function enqueuePlans(plans: TransferPlan[], groupMeta: TransferTaskGroupMeta = {}) {
    for (const plan of plans) {
      await enqueueTransfer(plan.source, plan.destination, {
        kind: plan.kind,
        conflictPolicy,
        ...groupMeta,
      });
    }
    await loadTransfers();
  }

  async function transferPaths(sourceSide: FileTransferSide, paths: string[]) {
    if (transferPreparingRef.current) return;
    transferPreparingRef.current = true;
    setTransferPreparing(true);
    setTransferPreparationError(null);
    try {
      await prepareTransferPaths(sourceSide, paths);
    } catch (error) {
      setTransferPreparationError(`准备传输任务失败：${unknownErrorMessage(error, "未知错误", { objectMessage: true })}`);
    } finally {
      transferPreparingRef.current = false;
      setTransferPreparing(false);
    }
  }

  async function prepareTransferPaths(sourceSide: FileTransferSide, paths: string[]) {
    const destinationSide = sourceSide === "left" ? "right" : "left";
    const sourcePane = sourceSide === "left" ? left : right;
    const destinationPane = destinationSide === "left" ? left : right;
    const entries = sourcePane.entries.filter((entry) => paths.includes(entry.path));
    const sourcePlans = entries.flatMap((entry) => {
      const kind = transferKindFromFileKind(entry.kind);
      if (!kind) return [];
      const source: TransferEndpoint = { ...sourcePane.endpoint, path: entry.path };
      const destination: TransferEndpoint = {
        ...destinationPane.endpoint,
        path: endpointTargetPath(destinationPane.endpoint, entry.path),
      };
      return [{ source, destination, kind }];
    });
    if (sourcePlans.length === 0) return;
    const plans = await expandTransferPlans(sourcePlans, listTransferEndpoint);
    if (plans.length === 0) return;
    const groupMeta = createTransferTaskGroupMeta(
      sourcePlans,
      plans,
      destinationSide === "right" ? "传输到右侧" : "传输到左侧",
    );
    const conflicts = await checkConflicts(plans.map((plan) => ({ destination: plan.destination, kind: plan.kind })));
    if (conflicts.length > 0 && conflictPolicy === "overwrite") {
      setPendingOverwrite({ count: conflicts.length, plans, groupMeta });
      return;
    }
    await enqueuePlans(plans, groupMeta);
  }

  function beginDrag(sourceSide: FileTransferSide, path: string) {
    const sourcePane = sourceSide === "left" ? left : right;
    const paths = sourcePane.selectedPaths.includes(path) ? sourcePane.selectedPaths : [path];
    const nextDragState = { sourceSide, paths };
    dragStateRef.current = nextDragState;
    setDragState(nextDragState);
    return nextDragState;
  }

  function canDropOn(targetSide: FileTransferSide) {
    const currentDrag = dragStateRef.current;
    if (!currentDrag || currentDrag.sourceSide === targetSide) return false;
    const sourcePane = currentDrag.sourceSide === "left" ? left : right;
    const destinationPane = targetSide === "left" ? left : right;
    return canTransfer({ endpoint: sourcePane.endpoint, selectedPaths: currentDrag.paths }, destinationPane);
  }

  function clearDrag() {
    dragStateRef.current = null;
    setDragState(null);
    setDragPreview(null);
  }

  function preparePointerDrag(sourceSide: FileTransferSide, entry: FileEntry, clientX: number, clientY: number) {
    pointerDragRef.current = { sourceSide, entry, startX: clientX, startY: clientY, active: false };
  }

  function movePointerDrag(clientX: number, clientY: number) {
    const pointerDrag = pointerDragRef.current;
    if (!pointerDrag) return false;
    if (!pointerDrag.active) {
      const distance = Math.hypot(clientX - pointerDrag.startX, clientY - pointerDrag.startY);
      if (distance < POINTER_DRAG_THRESHOLD) return false;
      pointerDrag.active = true;
      const nextDragState = beginDrag(pointerDrag.sourceSide, pointerDrag.entry.path);
      setDragPreview({ entry: pointerDrag.entry, count: nextDragState.paths.length, clientX, clientY });
    } else {
      setDragPreview((current) => (current ? { ...current, clientX, clientY } : current));
    }
    return true;
  }

  function cancelPointerDrag() {
    pointerDragRef.current = null;
    clearDrag();
  }

  function finishPointerDrag(clientX: number, clientY: number) {
    const pointerDrag = pointerDragRef.current;
    pointerDragRef.current = null;
    if (!pointerDrag?.active) {
      clearDrag();
      return;
    }
    const targetSide = fileTransferSideAtPoint(clientX, clientY);
    if (!targetSide || targetSide === pointerDrag.sourceSide) {
      clearDrag();
      return;
    }
    void dropOn(targetSide);
  }

  async function dropOn(targetSide: FileTransferSide) {
    const currentDrag = dragStateRef.current;
    if (!currentDrag || !canDropOn(targetSide)) {
      clearDrag();
      return;
    }
    clearDrag();
    await transferPaths(currentDrag.sourceSide, currentDrag.paths);
  }

  function resizeTransferDock(requestedHeight: number) {
    const maxHeight = Math.max(MIN_TRANSFER_DOCK_HEIGHT, window.innerHeight - MIN_FILE_TRANSFER_PANES_HEIGHT);
    setTransferDockHeight(Math.min(maxHeight, Math.max(MIN_TRANSFER_DOCK_HEIGHT, Math.round(requestedHeight))));
  }

  function toggleEndpointGroup(key: string) {
    setCollapsedEndpointGroupKeys((current) => {
      const next = new Set(current);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  }

  const panelClassName = transferDockCollapsed
    ? "zt-file-transfer-panel zt-file-transfer-panel-transfer-collapsed"
    : "zt-file-transfer-panel";
  const panelStyle = transferDockCollapsed || transferDockHeight === null
    ? undefined
    : ({ "--zt-transfer-dock-height": `${transferDockHeight}px` } as CSSProperties);

  function renderEndpointPane(side: FileTransferSide, title: string, pane: typeof left) {
    return (
      <FileTransferEndpointPane
        side={side}
        title={title}
        pane={pane}
        sessionTreeItems={remoteSessionTreeItems}
        collapsedGroupKeys={collapsedEndpointGroupKeys}
        onToggleGroup={toggleEndpointGroup}
        defaultLocalPath={defaultLocalPath}
        localRoots={localRoots}
        showHidden={showHidden[side]}
        onShowHiddenChange={(value) => setShowHidden((current) => ({ ...current, [side]: value }))}
        onEndpointChange={(endpoint) => {
          setEndpoint(side, endpoint);
          void Promise.resolve().then(() => loadEndpoint(side));
        }}
        onPathChange={(path) => setPath(side, path)}
        onRefresh={() => loadEndpoint(side)}
        onParent={() => {
          setPath(side, parentEndpointPath(pane.endpoint));
          void Promise.resolve().then(() => loadEndpoint(side));
        }}
        onSelect={(path, event) => selectPath(side, path, event)}
        onSelectAll={(paths) => selectPaths(side, paths)}
        onOpenDirectory={(path) => {
          setPath(side, path);
          void Promise.resolve().then(() => loadEndpoint(side));
        }}
        onPointerDragStart={(entry, clientX, clientY) => preparePointerDrag(side, entry, clientX, clientY)}
        onPointerDragMove={movePointerDrag}
        onPointerDragEnd={finishPointerDrag}
        onPointerDragCancel={cancelPointerDrag}
        onContextMenu={openEntryContextMenu}
        dropActive={Boolean(dragState) && canDropOn(side)}
      />
    );
  }

  return (
    <div className={panelClassName} style={panelStyle} aria-label="文件传输面板">
      <div className="zt-file-transfer-panes">
        {renderEndpointPane("left", "左侧", left)}
        <div className="zt-file-transfer-arrows" aria-label="文件传输方向">
          <button
            type="button"
            aria-label="传输到右侧"
            title="传输到右侧"
            disabled={!canTransfer(left, right)}
            onClick={() => void transferSelected("left")}
          >
            <ArrowRight size={16} aria-hidden="true" />
          </button>
          <button
            type="button"
            aria-label="传输到左侧"
            title="传输到左侧"
            disabled={!canTransfer(right, left)}
            onClick={() => void transferSelected("right")}
          >
            <ArrowLeft size={16} aria-hidden="true" />
          </button>
        </div>
        {renderEndpointPane("right", "右侧", right)}
      </div>
      <div className="zt-file-transfer-operation-status">
        {transferPreparationError || transferError ? (
          <ZtInlineError className="zt-file-transfer-error">{transferPreparationError || transferError}</ZtInlineError>
        ) : null}
        {transferPreparing ? <div className="zt-empty-line">正在扫描文件夹并准备传输任务…</div> : null}
        {transferLoading ? <div className="zt-empty-line">传输任务加载中</div> : null}
      </div>
      <TransferPanel
        collapsible
        defaultCollapsed
        tasks={transfers}
        onCancel={cancelTransfer}
        onDelete={deleteTransfer}
        onPause={pauseTransfer}
        onRetry={retryTransfer}
        onResume={resumeTransfer}
        onPauseAll={pauseTransfers}
        onResumeAll={resumeTransfers}
        onClearAll={clearTransfers}
        onCollapsedChange={setTransferDockCollapsed}
        onResize={resizeTransferDock}
      />
      {dragPreview
        ? createPortal(
            <div
              className="zt-file-transfer-drag-preview"
              style={{ left: dragPreview.clientX + 14, top: dragPreview.clientY + 14 }}
              aria-hidden="true"
            >
              <span className="zt-file-transfer-drag-preview-icon">{resolveFileIcon(dragPreview.entry)}</span>
              <strong>{dragPreview.entry.name}</strong>
              {dragPreview.count > 1 ? <span className="zt-file-transfer-drag-preview-count">{dragPreview.count}</span> : null}
            </div>,
            document.body,
          )
        : null}
      {pendingOverwrite ? (
        <ZtConfirmDialog
          title="覆盖传输目标"
          message={`检测到 ${pendingOverwrite.count} 个目标已存在，确认覆盖？`}
          confirmLabel="确认覆盖"
          danger
          onCancel={() => setPendingOverwrite(null)}
          onConfirm={() => {
            const plans = pendingOverwrite.plans;
            const groupMeta = pendingOverwrite.groupMeta;
            setPendingOverwrite(null);
            void enqueuePlans(plans, groupMeta);
          }}
        />
      ) : null}
      {contextMenu
        ? createPortal(
            <ZtContextMenu className="zt-context-menu" role="menu" x={contextMenu.x} y={contextMenu.y}>
              <button
                type="button"
                role="menuitem"
                disabled={contextMenu.entries.length !== 1}
                onClick={() => setRenameEntry({ side: contextMenu.side, entry: contextMenu.entries[0] })}
              >
                重命名
              </button>
              <button
                type="button"
                role="menuitem"
                className="zt-delete-button"
                onClick={() => setDeleteEntries({ side: contextMenu.side, entries: contextMenu.entries })}
              >
                删除
              </button>
            </ZtContextMenu>,
            document.body,
          )
        : null}
      {renameEntry ? (
        <ZtPromptDialog
          title="重命名"
          label="重命名为"
          initialValue={renameEntry.entry.name}
          requiredMessage="请填写新名称"
          confirmLabel="确认重命名"
          onCancel={() => setRenameEntry(null)}
          onSubmit={(name) => {
            const pending = renameEntry;
            setRenameEntry(null);
            const to = renamedSiblingPath(pending.entry.path, name);
            if (to !== pending.entry.path) void renameEndpoint(pending.side, pending.entry.path, to);
          }}
        />
      ) : null}
      {deleteEntries ? (
        <ZtConfirmDialog
          title="删除文件"
          message={`确认删除选中的 ${deleteEntries.entries.length} 个项目？`}
          confirmLabel="确认删除"
          danger
          onCancel={() => setDeleteEntries(null)}
          onConfirm={() => {
            const pending = deleteEntries;
            setDeleteEntries(null);
            void deleteEndpoint(
              pending.side,
              pending.entries.map((entry) => entry.path),
              pending.entries.some((entry) => entry.kind === "directory"),
            );
          }}
        />
      ) : null}
    </div>
  );
}

function renamedSiblingPath(path: string, name: string) {
  const separatorIndex = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  return separatorIndex < 0 ? name : `${path.slice(0, separatorIndex + 1)}${name}`;
}

function fileTransferSideAtPoint(clientX: number, clientY: number): FileTransferSide | null {
  const target = document.elementFromPoint(clientX, clientY)?.closest<HTMLElement>("[data-file-transfer-side]");
  const side = target?.dataset.fileTransferSide;
  return side === "left" || side === "right" ? side : null;
}

function canTransfer(
  source: { endpoint: TransferEndpoint; selectedPaths: string[] },
  destination: { endpoint: TransferEndpoint },
) {
  if (source.selectedPaths.length === 0) return false;
  if (source.endpoint.kind === "saved_session" && !source.endpoint.saved_session_id) return false;
  if (destination.endpoint.kind === "saved_session" && !destination.endpoint.saved_session_id) return false;
  if (source.endpoint.kind === "local" && destination.endpoint.kind === "local") return false;
  return Boolean(destination.endpoint.path.trim());
}
