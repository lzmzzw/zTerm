// Author: Liz
import {
  ArrowUp,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Eye,
  EyeOff,
  Folder,
  FolderKey,
  FolderSync,
  HardDrive,
  RefreshCw,
  Server,
} from "lucide-react";
import { type CSSProperties, memo, type MouseEvent, useMemo, useRef, useState } from "react";

import { ZtSelect } from "../../components/ZtSelect";
import { ZtInlineError } from "../../components/ZtUi";
import { formatBytes } from "../../lib/byteFormatters";
import { type SessionTreeListItem, visibleSessionTreeListItems } from "../sessions/sessionTreeModel";
import { formatFileModifiedTime, resolveFileIcon } from "./fileExplorerPresentation";
import { endpointDisplayPath, transferKindFromFileKind } from "./fileTransferPaths";
import type { FileTransferSide } from "./fileTransferStore";
import type { FileEntry, TransferEndpoint } from "./fileTypes";

type FileSortKey = "name" | "size" | "modified";
type FileSortState = { key: FileSortKey; direction: "ascending" | "descending" } | null;
type FileColumnRatios = { name: number; size: number; modified: number };
type FileColumnBoundary = "name-size" | "size-modified";

const DEFAULT_FILE_COLUMN_RATIOS: FileColumnRatios = { name: 70, size: 15, modified: 15 };
const MIN_FILE_COLUMN_RATIOS: FileColumnRatios = { name: 25, size: 10, modified: 10 };
const FILE_LIST_VIRTUALIZE_THRESHOLD = 120;
const FILE_LIST_ROW_HEIGHT = 28;
const FILE_LIST_OVERSCAN = 16;
const FILE_NAME_COLLATOR = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });
const SHORT_DATE_FORMATTER = new Intl.DateTimeFormat(undefined, { month: "2-digit", day: "2-digit" });

export const FileTransferEndpointPane = memo(function FileTransferEndpointPane({
  side,
  title,
  pane,
  sessionTreeItems,
  collapsedGroupKeys,
  onToggleGroup,
  defaultLocalPath,
  localRoots,
  showHidden,
  onShowHiddenChange,
  onEndpointChange,
  onPathChange,
  onRefresh,
  onParent,
  onSelect,
  onSelectAll,
  onOpenDirectory,
  onPointerDragStart,
  onPointerDragMove,
  onPointerDragEnd,
  onPointerDragCancel,
  onContextMenu,
  dropActive,
}: {
  side: FileTransferSide;
  title: string;
  pane: {
    endpoint: TransferEndpoint;
    entries: FileEntry[];
    selectedPaths: string[];
    loading: boolean;
    error: string | null;
  };
  sessionTreeItems: SessionTreeListItem[];
  collapsedGroupKeys: ReadonlySet<string>;
  onToggleGroup: (key: string) => void;
  defaultLocalPath: string;
  localRoots: string[];
  showHidden: boolean;
  onShowHiddenChange: (value: boolean) => void;
  onEndpointChange: (endpoint: TransferEndpoint) => void;
  onPathChange: (path: string) => void;
  onRefresh: () => Promise<void> | void;
  onParent: () => Promise<void> | void;
  onSelect: (path: string | null, event?: { ctrlKey: boolean; metaKey: boolean; shiftKey: boolean }) => void;
  onSelectAll: (paths: string[]) => void;
  onOpenDirectory: (path: string) => Promise<void> | void;
  onPointerDragStart: (entry: FileEntry, clientX: number, clientY: number) => void;
  onPointerDragMove: (clientX: number, clientY: number) => boolean;
  onPointerDragEnd: (clientX: number, clientY: number) => void;
  onPointerDragCancel: () => void;
  onContextMenu: (side: FileTransferSide, entry: FileEntry, event: MouseEvent<HTMLButtonElement>) => void;
  dropActive: boolean;
}) {
  const [sort, setSort] = useState<FileSortState>(null);
  const [columnRatios, setColumnRatios] = useState<FileColumnRatios>(DEFAULT_FILE_COLUMN_RATIOS);
  const listHeaderRef = useRef<HTMLDivElement>(null);
  const columnResizeRef = useRef<{
    boundary: FileColumnBoundary;
    startX: number;
    width: number;
    ratios: FileColumnRatios;
  } | null>(null);
  const endpointValue = pane.endpoint.kind === "local" ? "local" : `session:${pane.endpoint.saved_session_id ?? ""}`;
  const selectedSessionItem = sessionTreeItems.find(
    (item) => item.kind === "session" && item.session.id === pane.endpoint.saved_session_id,
  );
  const endpointSelectedLabel =
    pane.endpoint.kind === "local"
      ? "本机"
      : selectedSessionItem?.kind === "session"
        ? selectedSessionItem.session.name
        : undefined;
  const visibleTreeItems = visibleSessionTreeListItems(sessionTreeItems, collapsedGroupKeys);
  const endpointOptions = [
    { value: "local", label: "本机", depth: 0, icon: <HardDrive size={14} aria-hidden="true" /> },
    ...visibleTreeItems.map((item) =>
      item.kind === "group"
        ? (() => {
            const collapsed = collapsedGroupKeys.has(item.key);
            return {
              value: item.key,
              label: item.name,
              kind: "group" as const,
              collapsed,
              depth: item.depth,
              icon: <Folder size={14} aria-hidden="true" />,
              trailing: collapsed ? <ChevronRight size={14} aria-hidden="true" /> : <ChevronDown size={14} aria-hidden="true" />,
              onToggle: () => onToggleGroup(item.key),
            };
          })()
        : {
            value: `session:${item.session.id}`,
            label: item.session.name,
            depth: item.depth,
            icon: item.session.type === "ftp"
              ? <FolderSync size={14} aria-hidden="true" />
              : item.session.type === "sftp"
                ? <FolderKey size={14} aria-hidden="true" />
                : <Server size={14} aria-hidden="true" />,
          },
    ),
  ];
  const visibleEntries = useMemo(
    () => (showHidden ? pane.entries : pane.entries.filter((entry) => !entry.name.startsWith("."))),
    [pane.entries, showHidden],
  );
  const sortedEntries = useMemo(() => sortFileEntries(visibleEntries, sort), [sort, visibleEntries]);
  const selectedPathSet = useMemo(() => new Set(pane.selectedPaths), [pane.selectedPaths]);
  const listScrollRef = useRef<HTMLDivElement>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportHeight, setViewportHeight] = useState(0);
  const virtualized = sortedEntries.length > FILE_LIST_VIRTUALIZE_THRESHOLD && viewportHeight > 0;
  const visibleStart = virtualized ? Math.max(0, Math.floor(scrollTop / FILE_LIST_ROW_HEIGHT) - FILE_LIST_OVERSCAN) : 0;
  const visibleEnd = virtualized
    ? Math.min(sortedEntries.length, Math.ceil((scrollTop + viewportHeight) / FILE_LIST_ROW_HEIGHT) + FILE_LIST_OVERSCAN)
    : sortedEntries.length;
  const renderedEntries = virtualized ? sortedEntries.slice(visibleStart, visibleEnd) : sortedEntries;
  const topSpacerHeight = virtualized ? visibleStart * FILE_LIST_ROW_HEIGHT : 0;
  const bottomSpacerHeight = virtualized ? (sortedEntries.length - visibleEnd) * FILE_LIST_ROW_HEIGHT : 0;
  const endpointReady = pane.endpoint.kind === "local" || Boolean(pane.endpoint.saved_session_id);
  const localRoot = rootPathFor(pane.endpoint.path);
  const rootOptions = Array.from(new Set([...localRoots, ...(localRoot ? [localRoot] : [])])).map((root) => ({
    value: root,
    label: root,
  }));
  const hasRootSelect = pane.endpoint.kind === "local" && rootOptions.length > 0;

  function toggleSort(key: FileSortKey) {
    setSort((current) => ({
      key,
      direction: current?.key === key && current.direction === "ascending" ? "descending" : "ascending",
    }));
  }

  function beginColumnResize(boundary: FileColumnBoundary, clientX: number) {
    columnResizeRef.current = {
      boundary,
      startX: clientX,
      width: Math.max(1, listHeaderRef.current?.clientWidth ?? 1),
      ratios: columnRatios,
    };
  }

  function resizeColumns(clientX: number) {
    const resize = columnResizeRef.current;
    if (!resize) return;
    const delta = ((clientX - resize.startX) / resize.width) * 100;
    setColumnRatios(resizeFileColumnRatios(resize.ratios, resize.boundary, delta));
  }

  const columnStyle = {
    "--zt-file-name-fr": `${columnRatios.name}fr`,
    "--zt-file-size-fr": `${columnRatios.size}fr`,
    "--zt-file-modified-fr": `${columnRatios.modified}fr`,
  } as CSSProperties;

  return (
    <section
      className={dropActive ? "zt-file-transfer-pane zt-file-transfer-pane-drop" : "zt-file-transfer-pane"}
      aria-label={`${title}文件端点`}
      data-side={side}
      data-file-transfer-side={side}
      data-local={pane.endpoint.kind === "local" ? "true" : "false"}
      style={columnStyle}
    >
      <div className="zt-file-transfer-pane-header">
        {pane.endpoint.kind === "local" ? <HardDrive size={16} aria-hidden="true" /> : <Server size={16} aria-hidden="true" />}
        <ZtSelect
          ariaLabel={`${title}端点`}
          value={endpointValue}
          options={endpointOptions}
          tree
          selectedLabel={endpointSelectedLabel}
          onChange={(value) => {
            if (value === "local") {
              onEndpointChange({ kind: "local", saved_session_id: null, path: defaultLocalPath });
              return;
            }
            const savedSessionId = value.replace(/^session:/, "");
            onEndpointChange({ kind: "saved_session", saved_session_id: savedSessionId || null, path: "/" });
          }}
        />
      </div>
      <div className={hasRootSelect ? "zt-file-transfer-path zt-file-transfer-path-with-root" : "zt-file-transfer-path"}>
        {hasRootSelect ? (
          <ZtSelect
            ariaLabel={`${title}本地磁盘`}
            className="zt-file-transfer-root-select"
            value={localRoot}
            options={rootOptions}
            onChange={(path) => {
              onPathChange(path);
              void Promise.resolve().then(() => onRefresh());
            }}
          />
        ) : null}
        <input
          aria-label={`${title}路径`}
          value={endpointDisplayPath(pane.endpoint, defaultLocalPath)}
          disabled={!endpointReady}
          onChange={(event) => onPathChange(event.currentTarget.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter") void onRefresh();
          }}
        />
        <button type="button" aria-label={`${title}上级目录`} title="上级目录" disabled={!endpointReady} onClick={() => void onParent()}>
          <ArrowUp size={14} aria-hidden="true" />
        </button>
        <button type="button" aria-label={`${title}刷新`} title="刷新" disabled={!endpointReady || pane.loading} onClick={() => void onRefresh()}>
          <RefreshCw size={14} aria-hidden="true" />
        </button>
        <button
          type="button"
          aria-label={`${title}${showHidden ? "隐藏隐藏文件" : "显示隐藏文件"}`}
          title={showHidden ? "隐藏隐藏文件" : "显示隐藏文件"}
          onClick={() => onShowHiddenChange(!showHidden)}
        >
          {showHidden ? <EyeOff size={14} aria-hidden="true" /> : <Eye size={14} aria-hidden="true" />}
        </button>
      </div>
      <div className="zt-file-transfer-pane-status">
        {!endpointReady ? <div className="zt-empty-line">请选择远程连接或本机端点</div> : null}
        {pane.error ? <ZtInlineError className="zt-file-transfer-pane-error">{pane.error}</ZtInlineError> : null}
        {pane.loading ? <div className="zt-empty-line">加载中</div> : null}
        {endpointReady && !pane.loading && visibleEntries.length === 0 ? <div className="zt-empty-line">暂无文件</div> : null}
      </div>
      <div ref={listHeaderRef} className="zt-file-transfer-list-header" role="row" aria-label={`${title}文件列表表头`}>
        <span aria-hidden="true" />
        <FileColumnHeader
          label="文件名"
          sortKey="name"
          sort={sort}
          onSort={toggleSort}
          resizeLabel="调整文件名和文件大小列宽"
          onResizeStart={(clientX) => beginColumnResize("name-size", clientX)}
          onResize={resizeColumns}
          onResizeEnd={() => { columnResizeRef.current = null; }}
        />
        <FileColumnHeader
          label="文件大小"
          sortKey="size"
          sort={sort}
          numeric
          onSort={toggleSort}
          resizeLabel="调整文件大小和最近修改列宽"
          onResizeStart={(clientX) => beginColumnResize("size-modified", clientX)}
          onResize={resizeColumns}
          onResizeEnd={() => { columnResizeRef.current = null; }}
        />
        <FileColumnHeader label="最近修改" sortKey="modified" sort={sort} numeric onSort={toggleSort} />
      </div>
      <div
        ref={listScrollRef}
        className="zt-file-transfer-list"
        role="list"
        aria-label={`${title}文件列表`}
        onScroll={(event) => {
          const el = event.currentTarget;
          setScrollTop(el.scrollTop);
          if (el.clientHeight !== viewportHeight) setViewportHeight(el.clientHeight);
        }}
        onKeyDown={(event) => {
          if ((!event.ctrlKey && !event.metaKey) || event.altKey || event.key.toLowerCase() !== "a") return;
          event.preventDefault();
          onSelectAll(sortedEntries.map((entry) => entry.path));
        }}
      >
        {topSpacerHeight > 0 ? <div aria-hidden="true" style={{ height: topSpacerHeight, flexShrink: 0 }} /> : null}
        {renderedEntries.map((entry) => {
          const isSelected = selectedPathSet.has(entry.path);
          return (
            <button
              key={entry.path}
              type="button"
              role="listitem"
              data-transfer-draggable={transferKindFromFileKind(entry.kind) !== null ? "true" : "false"}
              aria-selected={isSelected}
              className={isSelected ? "active" : ""}
              onPointerDown={(event) => {
                if (event.button !== 0 || !transferKindFromFileKind(entry.kind)) return;
                event.currentTarget.setPointerCapture?.(event.pointerId);
                onPointerDragStart(entry, event.clientX, event.clientY);
              }}
              onPointerMove={(event) => {
                if (event.buttons !== 1) return;
                if (onPointerDragMove(event.clientX, event.clientY)) event.preventDefault();
              }}
              onPointerUp={(event) => {
                if (event.currentTarget.hasPointerCapture?.(event.pointerId)) {
                  event.currentTarget.releasePointerCapture(event.pointerId);
                }
                onPointerDragEnd(event.clientX, event.clientY);
              }}
              onPointerCancel={onPointerDragCancel}
              onClick={(event) =>
                onSelect(entry.path, { ctrlKey: event.ctrlKey, metaKey: event.metaKey, shiftKey: event.shiftKey })
              }
              onDoubleClick={() => {
                if (entry.kind === "directory") void onOpenDirectory(entry.path);
              }}
              onContextMenu={(event) => onContextMenu(side, entry, event)}
            >
              <span className="zt-file-kind-icon" aria-hidden="true">
                {resolveFileIcon(entry)}
              </span>
              <strong title={entry.path}>{entry.name}</strong>
              <small>{entry.kind === "directory" ? "-" : formatBytes(entry.size, { maxUnit: "MB" })}</small>
              <small title={formatFileModifiedTime(entry.modified_at_ms)}>{entry.modified_at_ms ? SHORT_DATE_FORMATTER.format(entry.modified_at_ms) : "-"}</small>
            </button>
          );
        })}
        {bottomSpacerHeight > 0 ? <div aria-hidden="true" style={{ height: bottomSpacerHeight, flexShrink: 0 }} /> : null}
      </div>
    </section>
  );
});

function FileColumnHeader({
  label,
  sortKey,
  sort,
  numeric = false,
  onSort,
  resizeLabel,
  onResizeStart,
  onResize,
  onResizeEnd,
}: {
  label: string;
  sortKey: FileSortKey;
  sort: FileSortState;
  numeric?: boolean;
  onSort: (key: FileSortKey) => void;
  resizeLabel?: string;
  onResizeStart?: (clientX: number) => void;
  onResize?: (clientX: number) => void;
  onResizeEnd?: () => void;
}) {
  const activeDirection = sort?.key === sortKey ? sort.direction : null;
  const nextDirection = activeDirection === "ascending" ? "降序" : "升序";
  return (
    <div
      className={numeric ? "zt-file-transfer-column-header is-numeric" : "zt-file-transfer-column-header"}
      role="columnheader"
      aria-sort={activeDirection ?? "none"}
    >
      <button
        type="button"
        className="zt-file-transfer-sort-button"
        aria-label={`按${label}${nextDirection}排列`}
        title={`按${label}${nextDirection}排列`}
        onClick={() => onSort(sortKey)}
      >
        <span>{label}</span>
        {activeDirection === "ascending" ? <ChevronUp size={12} aria-hidden="true" /> : null}
        {activeDirection === "descending" ? <ChevronDown size={12} aria-hidden="true" /> : null}
      </button>
      {resizeLabel ? (
        <button
          type="button"
          className="zt-file-transfer-column-resizer"
          aria-label={resizeLabel}
          title={resizeLabel}
          onPointerDown={(event) => {
            if (event.button !== 0) return;
            event.preventDefault();
            event.currentTarget.setPointerCapture?.(event.pointerId);
            onResizeStart?.(event.clientX);
          }}
          onPointerMove={(event) => {
            if (event.buttons !== 1) return;
            onResize?.(event.clientX);
          }}
          onPointerUp={(event) => {
            if (event.currentTarget.hasPointerCapture?.(event.pointerId)) {
              event.currentTarget.releasePointerCapture(event.pointerId);
            }
            onResizeEnd?.();
          }}
          onPointerCancel={onResizeEnd}
        />
      ) : null}
    </div>
  );
}

function sortFileEntries(entries: FileEntry[], sort: FileSortState) {
  if (!sort) return entries;
  const direction = sort.direction === "ascending" ? 1 : -1;
  return entries
    .map((entry, index) => ({ entry, index }))
    .sort((left, right) => {
      const comparison = compareFileEntries(left.entry, right.entry, sort.key);
      return comparison === 0 ? left.index - right.index : comparison * direction;
    })
    .map(({ entry }) => entry);
}

function compareFileEntries(left: FileEntry, right: FileEntry, key: FileSortKey) {
  if (key === "name") return FILE_NAME_COLLATOR.compare(left.name, right.name);
  if (key === "size") return left.size - right.size;
  if (left.modified_at_ms === null && right.modified_at_ms === null) return 0;
  if (left.modified_at_ms === null) return 1;
  if (right.modified_at_ms === null) return -1;
  return left.modified_at_ms - right.modified_at_ms;
}

function resizeFileColumnRatios(
  ratios: FileColumnRatios,
  boundary: FileColumnBoundary,
  delta: number,
): FileColumnRatios {
  if (boundary === "name-size") {
    const total = ratios.name + ratios.size;
    const name = clamp(ratios.name + delta, MIN_FILE_COLUMN_RATIOS.name, total - MIN_FILE_COLUMN_RATIOS.size);
    return { ...ratios, name: roundColumnRatio(name), size: roundColumnRatio(total - name) };
  }
  const total = ratios.size + ratios.modified;
  const size = clamp(ratios.size + delta, MIN_FILE_COLUMN_RATIOS.size, total - MIN_FILE_COLUMN_RATIOS.modified);
  return { ...ratios, size: roundColumnRatio(size), modified: roundColumnRatio(total - size) };
}

function clamp(value: number, minimum: number, maximum: number) {
  return Math.min(maximum, Math.max(minimum, value));
}

function roundColumnRatio(value: number) {
  return Math.round(value * 10) / 10;
}

function rootPathFor(path: string) {
  const match = path.trim().match(/^[a-z]:[\\/]/i);
  return match ? `${match[0][0].toUpperCase()}:\\` : path.trim() === "/" ? "/" : "";
}
