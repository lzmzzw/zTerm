// Author: Liz
import { Play, Plus, Search } from "lucide-react";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { FormEvent, KeyboardEvent as ReactKeyboardEvent, MouseEvent as ReactMouseEvent } from "react";

import { unknownErrorMessage } from "../../lib/unknownErrorMessage";
import { ZtButton, ZtContextMenu, ZtDialog, ZtInlineError, ZtInput, ZtSwitch, ZtTextarea } from "../../components/ZtUi";
import { t } from "../settings/i18n";
import type { AppLanguage } from "../settings/settingsStore";
import type {
  CommandHistoryEntry,
  HistoryScopeKind,
  SessionCommandGroup,
  SessionCommandGroupDraft,
} from "./types";

export type CommandHistoryView = "history" | "groups";
type CommandGroupFormMode = "selected" | "new" | "edit";

interface CommandHistoryPanelProps {
  activeView: CommandHistoryView;
  commandGroups: SessionCommandGroup[];
  deduplicateHistory: boolean;
  entries: CommandHistoryEntry[];
  query: string;
  loading: boolean;
  error: string | null;
  groupLoading: boolean;
  groupError: string | null;
  language?: AppLanguage;
  historyScopeKind: HistoryScopeKind | null;
  historyScopeId: string | null;
  onViewChange: (view: CommandHistoryView) => void;
  onQueryChange: (query: string) => void;
  onSearch: (options?: { deduplicate?: boolean }) => void;
  onCopy: (command: string) => void;
  onSend: (command: string) => Promise<void> | void;
  onClear: () => void;
  onDeleteEntries: (entryIds: string[]) => Promise<void> | void;
  onDeduplicateHistoryChange: (enabled: boolean) => void;
  onSaveCommandGroup: (draft: SessionCommandGroupDraft) => Promise<unknown> | unknown;
  onDeleteCommandGroup: (groupId: string) => Promise<unknown> | unknown;
}

export function CommandHistoryPanel({
  activeView,
  commandGroups,
  deduplicateHistory,
  entries,
  query,
  error,
  groupLoading,
  groupError,
  language = "zhCN",
  historyScopeKind,
  historyScopeId,
  onViewChange,
  onQueryChange,
  onSearch,
  onCopy,
  onSend,
  onDeleteEntries,
  onDeduplicateHistoryChange,
  onSaveCommandGroup,
  onDeleteCommandGroup,
}: CommandHistoryPanelProps) {
  const [selectedEntryIds, setSelectedEntryIds] = useState<string[]>([]);
  const [selectionAnchorId, setSelectionAnchorId] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<{ x: number; y: number } | null>(null);
  const [editingGroup, setEditingGroup] = useState<SessionCommandGroup | null>(null);
  const [formMode, setFormMode] = useState<CommandGroupFormMode | null>(null);
  const [formName, setFormName] = useState("");
  const [formCommands, setFormCommands] = useState("");
  const [formError, setFormError] = useState<string | null>(null);
  const [formSaving, setFormSaving] = useState(false);
  const [sendingProgress, setSendingProgress] = useState<{ sent: number; total: number } | null>(null);
  const [sendError, setSendError] = useState<string | null>(null);
  const historyListRef = useRef<HTMLDivElement | null>(null);
  const orderedEntries = useMemo(
    () => [...entries].sort((left, right) => historyEntryTime(left) - historyEntryTime(right)),
    [entries],
  );
  const selectedEntryIdSet = useMemo(() => new Set(selectedEntryIds), [selectedEntryIds]);
  const selectedEntries = useMemo(
    () => orderedEntries.filter((entry) => selectedEntryIdSet.has(entry.id)),
    [orderedEntries, selectedEntryIdSet],
  );
  const selectedCommands = useMemo(
    () => selectedEntries.map((entry) => entry.command),
    [selectedEntries],
  );
  const hasHistoryScope = Boolean(historyScopeKind && historyScopeId);

  useLayoutEffect(() => {
    if (activeView !== "history") return;
    const list = historyListRef.current;
    if (!list) return;
    list.scrollTop = list.scrollHeight;
  }, [activeView, orderedEntries]);

  useEffect(() => {
    setSelectedEntryIds([]);
    setSelectionAnchorId(null);
    setContextMenu(null);
    resetForm();
  }, [activeView, historyScopeKind, historyScopeId]);

  useEffect(() => {
    if (!contextMenu) return undefined;
    const closeMenu = () => setContextMenu(null);
    const closeMenuOnEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape") closeMenu();
    };
    window.addEventListener("click", closeMenu);
    window.addEventListener("keydown", closeMenuOnEscape);
    return () => {
      window.removeEventListener("click", closeMenu);
      window.removeEventListener("keydown", closeMenuOnEscape);
    };
  }, [contextMenu]);

  function changeView(view: CommandHistoryView) {
    onViewChange(view);
    if (view === "history") {
      onSearch({ deduplicate: deduplicateHistory });
    }
  }

  function selectEntry(
    entryId: string,
    modifiers: Pick<ReactMouseEvent<HTMLElement>, "ctrlKey" | "metaKey" | "shiftKey">,
  ) {
    if (!hasHistoryScope) return;
    const usesAdditiveSelection = modifiers.ctrlKey || modifiers.metaKey;
    const entryIndex = orderedEntries.findIndex((entry) => entry.id === entryId);
    const anchorIndex = selectionAnchorId ? orderedEntries.findIndex((entry) => entry.id === selectionAnchorId) : -1;

    if (modifiers.shiftKey && anchorIndex >= 0 && entryIndex >= 0) {
      const rangeIds = orderedEntries
        .slice(Math.min(anchorIndex, entryIndex), Math.max(anchorIndex, entryIndex) + 1)
        .map((entry) => entry.id);
      setSelectedEntryIds((current) => (usesAdditiveSelection ? [...new Set([...current, ...rangeIds])] : rangeIds));
      return;
    }

    if (!usesAdditiveSelection && selectedEntryIds.includes(entryId)) {
      setSelectedEntryIds((current) => current.filter((id) => id !== entryId));
      if (selectionAnchorId === entryId) setSelectionAnchorId(null);
      return;
    } else if (usesAdditiveSelection) {
      setSelectedEntryIds((current) =>
        current.includes(entryId) ? current.filter((id) => id !== entryId) : [...current, entryId],
      );
    } else {
      setSelectedEntryIds([entryId]);
    }
    setSelectionAnchorId(entryId);
  }

  function handleEntryClick(entryId: string, event: ReactMouseEvent<HTMLElement>) {
    selectEntry(entryId, event);
  }

  function handleEntryKeyDown(entryId: string, event: ReactKeyboardEvent<HTMLElement>) {
    if (event.key === "Enter") {
      if (!selectedEntryIds.includes(entryId)) return;
      event.preventDefault();
      void sendSelectedEntries();
      return;
    }
    if (event.key === "Backspace" || event.key === "Delete") {
      if (selectedEntryIds.length === 0) return;
      event.preventDefault();
      void deleteSelectedEntries();
      return;
    }
    if (event.key === " ") {
      event.preventDefault();
      selectEntry(entryId, event);
    }
  }

  function handlePanelKeyDown(event: ReactKeyboardEvent<HTMLElement>) {
    if (
      activeView !== "history" ||
      !hasHistoryScope ||
      (!event.ctrlKey && !event.metaKey) ||
      event.key.toLowerCase() !== "a"
    ) {
      return;
    }
    const target = event.target;
    if (
      target instanceof HTMLInputElement ||
      target instanceof HTMLTextAreaElement ||
      target instanceof HTMLSelectElement ||
      (target instanceof HTMLElement && (target.isContentEditable || Boolean(target.closest('[contenteditable="true"]'))))
    ) {
      return;
    }
    const allEntryIds = orderedEntries.map((entry) => entry.id);
    event.preventDefault();
    setSelectedEntryIds(allEntryIds);
    setSelectionAnchorId(allEntryIds[0] ?? null);
    setContextMenu(null);
  }

  function openContextMenu(entryId: string, event: ReactMouseEvent<HTMLElement>) {
    event.preventDefault();
    if (!hasHistoryScope) return;
    if (!selectedEntryIds.includes(entryId)) {
      setSelectedEntryIds([entryId]);
      setSelectionAnchorId(entryId);
    }
    setContextMenu({ x: event.clientX, y: event.clientY });
  }

  function copySelectedEntries() {
    if (selectedCommands.length === 0) return;
    onCopy(selectedCommands.join("\n"));
    setContextMenu(null);
  }

  async function sendCommands(commands: string[]) {
    if (commands.length === 0 || sendingProgress) return;
    setContextMenu(null);
    setSendError(null);
    setSendingProgress({ sent: 0, total: commands.length });
    let sent = 0;
    try {
      for (let index = 0; index < commands.length; index += 1) {
        await onSend(commands[index]);
        sent = index + 1;
        setSendingProgress({ sent, total: commands.length });
      }
    } catch (error) {
      setSendError(`第 ${sent + 1} 条命令发送失败，已停止：${unknownErrorMessage(error, "发送命令失败")}`);
    } finally {
      setSendingProgress(null);
    }
  }

  function sendSelectedEntries() {
    return sendCommands(selectedCommands);
  }

  async function deleteSelectedEntries() {
    if (selectedEntryIds.length === 0) return;
    setContextMenu(null);
    try {
      await onDeleteEntries(selectedEntryIds);
      setSelectedEntryIds([]);
      setSelectionAnchorId(null);
    } catch {
      // The parent store exposes the failed operation through the history error state.
    }
  }

  function openSelectedGroupForm() {
    if (!hasHistoryScope || selectedCommands.length === 0) return;
    setContextMenu(null);
    setEditingGroup(null);
    setFormName("");
    setFormCommands(selectedCommands.join("\n"));
    setFormError(null);
    setFormMode("selected");
  }

  function openNewGroupForm() {
    if (!hasHistoryScope) return;
    setEditingGroup(null);
    setFormName("");
    setFormCommands("");
    setFormError(null);
    setFormMode("new");
  }

  function openEditGroupForm(group: SessionCommandGroup) {
    setEditingGroup(group);
    setFormName(group.name);
    setFormCommands(group.items.map((item) => item.command).join("\n"));
    setFormError(null);
    setFormMode("edit");
  }

  async function saveGroup() {
    if (!historyScopeKind || !historyScopeId) {
      setFormError("当前终端没有历史作用域，不能保存指令组");
      return;
    }
    const name = formName.trim();
    const commands = normalizeCommands(formCommands);
    if (!name) {
      setFormError("请输入指令组名称");
      return;
    }
    if (commands.length === 0) {
      setFormError("请输入至少一条命令");
      return;
    }
    setFormError(null);
    setFormSaving(true);
    try {
      await onSaveCommandGroup({
        id: editingGroup?.id,
        saved_session_id: historyScopeKind === "saved_session" ? historyScopeId : null,
        scope_kind: historyScopeKind,
        scope_id: historyScopeId,
        name,
        commands,
      });
      setSelectedEntryIds([]);
      resetForm();
    } catch (error) {
      setFormError(unknownErrorMessage(error, "指令组保存失败"));
    } finally {
      setFormSaving(false);
    }
  }

  function resetForm() {
    setEditingGroup(null);
    setFormMode(null);
    setFormName("");
    setFormCommands("");
    setFormError(null);
    setFormSaving(false);
  }

  return (
    <section className="zt-history-panel" aria-label={t(language, "history")} onKeyDown={handlePanelKeyDown}>
      <div className="zt-history-mode-tabs" role="tablist" aria-label={t(language, "history")}>
        <button type="button" aria-selected={activeView === "history"} onClick={() => changeView("history")}>
          {t(language, "history")}
        </button>
        <button type="button" aria-selected={activeView === "groups"} onClick={() => changeView("groups")}>
          {t(language, "commandGroups")}
        </button>
      </div>

      {sendError ? <ZtInlineError className="zt-history-error">{sendError}</ZtInlineError> : null}
      {sendingProgress ? (
        <div className="zt-empty-line" aria-live="polite">
          正在发送 {sendingProgress.sent}/{sendingProgress.total} 条命令
        </div>
      ) : null}

      {activeView === "groups" ? (
        <div className="zt-history-groups-view">
          <CommandGroupView
            commandGroups={commandGroups}
            groupError={groupError}
            groupLoading={groupLoading}
            language={language}
            hasHistoryScope={hasHistoryScope}
            onCopy={onCopy}
            onDeleteCommandGroup={onDeleteCommandGroup}
            onEditGroup={openEditGroupForm}
            onNewGroup={openNewGroupForm}
            onSend={sendCommands}
            sending={Boolean(sendingProgress)}
          />
        </div>
      ) : (
        <div className="zt-history-entries-view">
          <div className="zt-history-toolbar">
            <label className="zt-history-search">
              <Search size={14} aria-hidden="true" />
              <input
                type="text"
                aria-label={t(language, "filterHistory")}
                placeholder="搜索命令"
                value={query}
                onChange={(event) => onQueryChange(event.currentTarget.value)}
              />
            </label>
            <ZtSwitch
              label={t(language, "deduplicated")}
              ariaLabel={t(language, "deduplicateHistory")}
              checked={deduplicateHistory}
              onChange={onDeduplicateHistoryChange}
            />
          </div>

          {error ? <ZtInlineError className="zt-history-error">{error}</ZtInlineError> : null}

          <div className="zt-history-list" role="list" ref={historyListRef}>
            {orderedEntries.length === 0 ? <div className="zt-empty-line">{t(language, "noHistory")}</div> : null}
            {orderedEntries.map((entry) => {
              const selected = selectedEntryIdSet.has(entry.id);
              return (
                <article
                  className={`zt-history-entry${selected ? " is-selected" : ""}`}
                  key={entry.id}
                  role="listitem"
                  tabIndex={hasHistoryScope ? 0 : -1}
                  aria-label={`${t(language, "selectPrefix")} ${entry.command}`}
                  aria-disabled={!hasHistoryScope}
                  onClick={(event) => handleEntryClick(entry.id, event)}
                  onContextMenu={(event) => openContextMenu(entry.id, event)}
                  onKeyDown={(event) => handleEntryKeyDown(entry.id, event)}
                >
                <code>{entry.command}</code>
                <button
                  type="button"
                  aria-label={`${t(language, "sendPrefix")} ${entry.command}`}
                  onClick={(event) => {
                    event.stopPropagation();
                    void sendCommands([entry.command]);
                  }}
                  disabled={Boolean(sendingProgress)}
                >
                  <Play size={14} aria-hidden="true" />
                </button>
              </article>
              );
            })}
          </div>
          {contextMenu ? (
            <ZtContextMenu className="zt-context-menu" role="menu" x={contextMenu.x} y={contextMenu.y}>
              <button type="button" role="menuitem" onClick={openSelectedGroupForm}>
                {t(language, "save")}
              </button>
              <button type="button" role="menuitem" onClick={copySelectedEntries}>
                复制
              </button>
              <button type="button" role="menuitem" disabled={Boolean(sendingProgress)} onClick={() => void sendSelectedEntries()}>
                发送
              </button>
              <button type="button" className="zt-delete-button" role="menuitem" onClick={() => void deleteSelectedEntries()}>
                删除
              </button>
            </ZtContextMenu>
          ) : null}
        </div>
      )}

      {formMode ? (
        <CommandGroupDialog
          commands={formCommands}
          error={formError}
          language={language}
          mode={formMode}
          name={formName}
          saving={formSaving}
          onCancel={resetForm}
          onCommandsChange={setFormCommands}
          onNameChange={setFormName}
          onSave={() => void saveGroup()}
        />
      ) : null}
    </section>
  );
}

function CommandGroupView({
  commandGroups,
  groupError,
  groupLoading,
  hasHistoryScope,
  language,
  onCopy,
  onDeleteCommandGroup,
  onEditGroup,
  onNewGroup,
  onSend,
  sending,
}: {
  commandGroups: SessionCommandGroup[];
  groupError: string | null;
  groupLoading: boolean;
  hasHistoryScope: boolean;
  language: AppLanguage;
  onCopy: (command: string) => void;
  onDeleteCommandGroup: (groupId: string) => Promise<unknown> | unknown;
  onEditGroup: (group: SessionCommandGroup) => void;
  onNewGroup: () => void;
  onSend: (commands: string[]) => Promise<void>;
  sending: boolean;
}) {
  const [actionMenu, setActionMenu] = useState<
    | { kind: "group"; group: SessionCommandGroup; x: number; y: number }
    | { kind: "item"; command: string; x: number; y: number }
    | null
  >(null);

  useEffect(() => {
    if (!actionMenu) return undefined;
    const closeMenu = () => setActionMenu(null);
    const closeMenuOnEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape") closeMenu();
    };
    window.addEventListener("click", closeMenu);
    window.addEventListener("keydown", closeMenuOnEscape);
    return () => {
      window.removeEventListener("click", closeMenu);
      window.removeEventListener("keydown", closeMenuOnEscape);
    };
  }, [actionMenu]);

  function openGroupMenu(event: ReactMouseEvent<HTMLElement>, group: SessionCommandGroup) {
    event.preventDefault();
    setActionMenu({ kind: "group", group, x: event.clientX, y: event.clientY });
  }

  function openItemMenu(event: ReactMouseEvent<HTMLElement>, command: string) {
    event.preventDefault();
    event.stopPropagation();
    setActionMenu({ kind: "item", command, x: event.clientX, y: event.clientY });
  }

  function sendGroup(group: SessionCommandGroup) {
    return onSend(group.items.map((item) => item.command));
  }

  return (
    <>
      <div className="zt-history-group-toolbar">
        <button
          type="button"
          className="zt-panel-action-button zt-panel-action-button-labeled"
          onClick={onNewGroup}
          disabled={!hasHistoryScope || groupLoading}
        >
          <Plus size={14} aria-hidden="true" />
          {t(language, "addCommandGroup")}
        </button>
      </div>

      {groupError ? <ZtInlineError className="zt-history-error">{groupError}</ZtInlineError> : null}

      <div className="zt-history-group-list">
        {!hasHistoryScope ? <div className="zt-empty-line">{t(language, "cannotSaveCommandGroup")}</div> : null}
        {hasHistoryScope && commandGroups.length === 0 ? <div className="zt-empty-line">{t(language, "noCommandGroups")}</div> : null}
        {hasHistoryScope
          ? commandGroups.map((group) => (
              <article
                className="zt-history-group"
                key={group.id}
                onContextMenu={(event) => openGroupMenu(event, group)}
              >
                <header>
                  <strong>{group.name}</strong>
                  <button
                    type="button"
                    aria-label={`${t(language, "sendAllPrefix")} ${group.name}`}
                    title={`${t(language, "sendAllPrefix")} ${group.name}`}
                    onClick={() => void sendGroup(group)}
                    disabled={sending}
                  >
                    <Play size={14} aria-hidden="true" />
                  </button>
                </header>
                <div className="zt-history-group-items">
                  {group.items.map((item) => (
                    <div
                      className="zt-history-group-item"
                      key={item.id}
                      onContextMenu={(event) => openItemMenu(event, item.command)}
                    >
                      <code>{item.command}</code>
                    </div>
                  ))}
                </div>
              </article>
            ))
          : null}
      </div>

      {actionMenu ? (
        <ZtContextMenu className="zt-context-menu" role="menu" x={actionMenu.x} y={actionMenu.y}>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              onCopy(
                actionMenu.kind === "group"
                  ? actionMenu.group.items.map((item) => item.command).join("\n")
                  : actionMenu.command,
              );
              setActionMenu(null);
            }}
          >
            {t(language, "copyPrefix")}
          </button>
          {actionMenu.kind === "group" ? (
            <>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  onEditGroup(actionMenu.group);
                  setActionMenu(null);
                }}
              >
                {t(language, "editPrefix")}
              </button>
              <button
                type="button"
                className="zt-delete-button"
                role="menuitem"
                onClick={() => {
                  void onDeleteCommandGroup(actionMenu.group.id);
                  setActionMenu(null);
                }}
              >
                {t(language, "deletePrefix")}
              </button>
            </>
          ) : (
            <button
              type="button"
              role="menuitem"
                disabled={sending}
                onClick={() => {
                  void onSend([actionMenu.command]);
                setActionMenu(null);
              }}
            >
              {t(language, "sendPrefix")}
            </button>
          )}
        </ZtContextMenu>
      ) : null}
    </>
  );
}

function CommandGroupDialog({
  commands,
  error,
  language,
  mode,
  name,
  saving,
  onCancel,
  onCommandsChange,
  onNameChange,
  onSave,
}: {
  commands: string;
  error: string | null;
  language: AppLanguage;
  mode: CommandGroupFormMode;
  name: string;
  saving: boolean;
  onCancel: () => void;
  onCommandsChange: (value: string) => void;
  onNameChange: (value: string) => void;
  onSave: () => void;
}) {
  const title =
    mode === "edit"
      ? t(language, "editCommandGroup")
      : mode === "selected"
        ? t(language, "saveAsCommandGroup")
        : t(language, "addCommandGroup");
  const formId = "zt-command-group-dialog-form";

  function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!saving) onSave();
  }

  return (
    <ZtDialog
      ariaLabel={title}
      title={title}
      size="compact"
      className="zt-command-group-dialog"
      onClose={onCancel}
      closeLabel={`${t(language, "close")}${language === "zhCN" ? "" : " "}${title}`}
      closeDisabled={saving}
      footer={
        <>
          <ZtButton disabled={saving} onClick={onCancel}>
            {t(language, "cancel")}
          </ZtButton>
          <ZtButton
            aria-label={t(language, "saveCommandGroup")}
            form={formId}
            type="submit"
            disabled={saving}
            variant="primary"
          >
            {t(language, "saveCommandGroup")}
          </ZtButton>
        </>
      }
    >
      <form id={formId} className="zt-dialog-form zt-command-group-dialog-form" onSubmit={handleSubmit}>
        <label>
          <span>{t(language, "commandGroupNameLabel")}</span>
          <ZtInput
            autoFocus
            aria-label={t(language, "commandGroupName")}
            value={name}
            disabled={saving}
            onChange={(event) => onNameChange(event.currentTarget.value)}
          />
        </label>
        <label>
          <span>{t(language, "commandGroupCommandsLabel")}</span>
          <ZtTextarea
            className="zt-command-group-dialog-commands"
            aria-label={t(language, "commandGroupCommands")}
            value={commands}
            disabled={saving}
            onChange={(event) => onCommandsChange(event.currentTarget.value)}
            placeholder={t(language, "commandGroupCommandsPlaceholder")}
          />
        </label>
        {error ? <ZtInlineError className="zt-command-group-dialog-error">{error}</ZtInlineError> : null}
      </form>
    </ZtDialog>
  );
}

function historyEntryTime(entry: CommandHistoryEntry) {
  return entry.finished_at_ms ?? entry.started_at_ms;
}

function normalizeCommands(value: string) {
  return value
    .split(/\r?\n/)
    .map((command) => command.trim())
    .filter(Boolean);
}
