// Author: Liz
import { type Dispatch, type SetStateAction, useEffect, useRef, useState } from "react";

import { emptySshTunnel } from "../features/sessions/sshSessionModel";
import { useSessionStore } from "../features/sessions/sessionStore";
import type { SavedSession, SavedSessionDraft, SshOptions, SshTunnel } from "../features/sessions/types";
import { listSshContainers, startSshContainer, type SshContainerInfo } from "../features/terminal/sshContainerApi";
import {
  externalSshHostServiceTarget,
  isExternalSessionId,
  updateExternalSshOptions,
  type ExternalSshLaunchEvent,
} from "../features/terminal/externalLaunchApi";
import type { RuntimeSessionInfo } from "../features/terminal/terminalStore";
import { findPane, getActiveTerminalTab } from "../features/terminal-layout/terminalLayoutLayout";
import { useTerminalLayoutStore } from "../features/terminal-layout/terminalLayoutStore";
import type { PaneTerminalTab, TerminalLayoutTab } from "../features/terminal-layout/types";
import { fallbackOnlyErrorMessage, unknownErrorMessage } from "../lib/unknownErrorMessage";
import {
  DEFAULT_EXTERNAL_SSH_OPTIONS,
  EMPTY_CONTAINER_PANEL_STATE,
  savedSessionDraftWithSshOptions,
  type ActiveSshTunnelTarget,
  type PendingSshTunnelDelete,
  type SshTunnelEditorState,
} from "./appShellModel";
import type { RightTool } from "./rightTools";

interface UseSshTunnelAndContainerControllerArgs {
  activeTool: RightTool | null;
  activeTab: TerminalLayoutTab | undefined;
  activePaneTab: PaneTerminalTab | null;
  activeSavedSession: SavedSession | null;
  activeExternalSshSession: ExternalSshLaunchEvent | null;
  activeExternalSshOptions: SshOptions | null;
  activeSshSessionId: string | null;
  activeSshContainersEnabled: boolean;
  activeRuntimeSessionId: string | null;
  externalSshOptionsById: Record<string, SshOptions>;
  setExternalSshOptionsById: Dispatch<SetStateAction<Record<string, SshOptions>>>;
  setTerminalError: Dispatch<SetStateAction<string | null>>;
  saveSession: (draft: SavedSessionDraft) => Promise<unknown>;
  enterSshContainerRuntime: (savedSessionId: string, runtimeSessionId: string, containerId: string) => Promise<void>;
  openSshContainerTerminal: (savedSessionId: string, paneId: string, containerId: string, containerName?: string | null) => Promise<RuntimeSessionInfo>;
  addPaneTabAfter: (paneId: string, afterPaneTabId: string) => PaneTerminalTab;
  updatePaneTerminalTab: (
    workbenchId: string,
    tabId: string,
    paneId: string,
    paneTabId: string,
    patch: Partial<PaneTerminalTab>,
  ) => void;
  bindOpenedTerminalRuntime: (
    terminalLayoutId: string,
    terminalLayoutTabId: string,
    paneId: string,
    paneTabId: string,
    runtime: RuntimeSessionInfo,
  ) => Promise<boolean>;
  onReconnectTerminal: (paneId: string, paneTabId: string, savedSessionId: string, runtimeSessionId: string) => Promise<void> | void;
}

export function useSshTunnelAndContainerController({
  activeTool,
  activeTab,
  activePaneTab,
  activeSavedSession,
  activeExternalSshSession,
  activeExternalSshOptions,
  activeSshSessionId,
  activeSshContainersEnabled,
  activeRuntimeSessionId,
  externalSshOptionsById,
  setExternalSshOptionsById,
  setTerminalError,
  saveSession,
  enterSshContainerRuntime,
  openSshContainerTerminal,
  addPaneTabAfter,
  updatePaneTerminalTab,
  bindOpenedTerminalRuntime,
  onReconnectTerminal,
}: UseSshTunnelAndContainerControllerArgs) {
  const [containerPanelState, setContainerPanelState] = useState(EMPTY_CONTAINER_PANEL_STATE);
  const [externalSshTunnelEditor, setExternalSshTunnelEditor] = useState<string | null>(null);
  const [sshTunnelEditor, setSshTunnelEditor] = useState<SshTunnelEditorState | null>(null);
  const [pendingSshTunnelDelete, setPendingSshTunnelDelete] = useState<PendingSshTunnelDelete | null>(null);
  const [sshTunnelNeedsReconnectBySessionId, setSshTunnelNeedsReconnectBySessionId] = useState<Record<string, boolean>>({});
  const containerTargetKey = `${activeSshSessionId ?? ""}:${activeRuntimeSessionId ?? ""}:${activePaneTab?.id ?? ""}:${activeExternalSshOptions?.container?.runtime ?? activeSavedSession?.ssh_options?.container?.runtime ?? ""}`;
  const containerTargetKeyRef = useRef(containerTargetKey);
  containerTargetKeyRef.current = containerTargetKey;
  const containerStartPendingRef = useRef(false);

  async function loadSshContainers(
    savedSessionId: string,
    runtimeSessionId: string | null = null,
    isCancelled: () => boolean = () => false,
  ) {
    setContainerPanelState((current) => ({ ...current, loading: true, error: null }));
    try {
      const items = isExternalSessionId(savedSessionId)
        ? await listSshContainers(savedSessionId, { runtimeSessionId })
        : await listSshContainers(savedSessionId);
      if (isCancelled()) return;
      setContainerPanelState({ items, loading: false, error: null });
    } catch (error) {
      if (isCancelled()) return;
      setContainerPanelState({
        items: [],
        loading: false,
        error: isExternalSessionId(savedSessionId)
          ? unknownErrorMessage(error, "加载容器失败", { blankStringFallback: true, objectMessage: true })
          : fallbackOnlyErrorMessage(error, "加载容器失败"),
      });
    }
  }

  useEffect(() => {
    if (activeTool !== "containers") return undefined;
    if (!activeSshContainersEnabled || !activeSshSessionId) {
      setContainerPanelState(EMPTY_CONTAINER_PANEL_STATE);
      return undefined;
    }
    let cancelled = false;
    void loadSshContainers(
      activeSshSessionId,
      isExternalSessionId(activeSshSessionId) ? activeRuntimeSessionId : null,
      () => cancelled,
    );
    return () => {
      cancelled = true;
    };
  }, [activeRuntimeSessionId, activeSshContainersEnabled, activeSshSessionId, activeTool]);

  async function refreshActiveSshContainers() {
    if (!activeSshContainersEnabled || !activeSshSessionId) {
      setContainerPanelState(EMPTY_CONTAINER_PANEL_STATE);
      return;
    }
    await loadSshContainers(
      activeSshSessionId,
      isExternalSessionId(activeSshSessionId) ? activeRuntimeSessionId : null,
    );
  }

  async function changeExternalContainerRuntime(runtime: string) {
    if (!activeExternalSshSession || !activeExternalSshOptions) return;
    const nextOptions: SshOptions = {
      ...activeExternalSshOptions,
      container: {
        ...(activeExternalSshOptions.container ?? DEFAULT_EXTERNAL_SSH_OPTIONS.container!),
        enabled: true,
        runtime,
      },
    };
    try {
      const savedOptions = await updateExternalSshOptions(activeExternalSshSession.id, nextOptions);
      setExternalSshOptionsById((current) => ({ ...current, [activeExternalSshSession.id]: savedOptions }));
      await loadSshContainers(activeExternalSshSession.id, activeRuntimeSessionId);
    } catch (error) {
      setTerminalError(fallbackOnlyErrorMessage(error, "更新临时 SSH 容器类型失败"));
    }
  }

  async function saveExternalTunnelOptions(sessionId: string, options: SshOptions) {
    try {
      const savedOptions = await updateExternalSshOptions(sessionId, options);
      setExternalSshOptionsById((current) => ({ ...current, [sessionId]: savedOptions }));
      setSshTunnelNeedsReconnectBySessionId((current) => ({ ...current, [sessionId]: true }));
      setExternalSshTunnelEditor(null);
    } catch (error) {
      setTerminalError(fallbackOnlyErrorMessage(error, "保存临时 SSH 隧道失败"));
    }
  }

  function activeSshTunnelTarget(): ActiveSshTunnelTarget | null {
    if (!activeSshSessionId) return null;
    if (activeSavedSession?.type === "ssh") {
      return {
        sessionId: activeSavedSession.id,
        savedSession: activeSavedSession,
        baseOptions: activeSavedSession.ssh_options ?? {},
        host: activeSavedSession.host,
        hostServiceTargetHost: activeSavedSession.host,
        external: false,
      };
    }
    if (activeExternalSshSession) {
      return {
        sessionId: activeExternalSshSession.id,
        savedSession: null,
        baseOptions: activeExternalSshOptions ?? DEFAULT_EXTERNAL_SSH_OPTIONS,
        host: activeExternalSshSession.host,
        hostServiceTargetHost: externalSshHostServiceTarget(activeExternalSshSession),
        external: true,
      };
    }
    return null;
  }

  function openActiveSshTunnelEditor(mode: "create" | "edit", index: number | null = null) {
    const target = activeSshTunnelTarget();
    if (!target) return;
    const tunnels = target.baseOptions.tunnels ?? [];
    const selectedTunnel = mode === "edit" && index !== null ? tunnels[index] : null;
    if (mode === "edit" && !selectedTunnel) return;
    const initialTunnel = selectedTunnel ?? {
      ...emptySshTunnel("host_service"),
      remote_host: target.hostServiceTargetHost,
    };
    setSshTunnelEditor({ ...target, mode, index: mode === "edit" ? index : null, tunnel: initialTunnel });
  }

  function requestDeleteActiveSshTunnel(index: number) {
    const target = activeSshTunnelTarget();
    const tunnel = target?.baseOptions.tunnels?.[index];
    if (!target || !tunnel) return;
    setPendingSshTunnelDelete({ ...target, index, tunnel });
  }

  async function persistSshTunnelChanges(target: ActiveSshTunnelTarget, tunnels: SshTunnel[]) {
    const options = { ...target.baseOptions, tunnels };
    if (target.external) {
      const savedOptions = await updateExternalSshOptions(target.sessionId, options);
      setExternalSshOptionsById((current) => ({ ...current, [target.sessionId]: savedOptions }));
    } else {
      if (!target.savedSession) throw new Error("SSH 会话不存在");
      await saveSession(savedSessionDraftWithSshOptions(target.savedSession, options));
    }
    setSshTunnelNeedsReconnectBySessionId((current) => ({ ...current, [target.sessionId]: true }));
  }

  async function saveSshTunnel(tunnel: SshTunnel) {
    const editor = sshTunnelEditor;
    if (!editor) return;
    const tunnels = [...(editor.baseOptions.tunnels ?? [])];
    if (editor.mode === "create") tunnels.push(tunnel);
    else if (editor.index !== null) tunnels[editor.index] = tunnel;
    try {
      await persistSshTunnelChanges(editor, tunnels);
      setSshTunnelEditor(null);
    } catch (error) {
      setTerminalError(fallbackOnlyErrorMessage(error, "保存 SSH 隧道失败"));
    }
  }

  async function confirmDeleteSshTunnel() {
    const pending = pendingSshTunnelDelete;
    if (!pending) return;
    try {
      const tunnels = (pending.baseOptions.tunnels ?? []).filter((_, index) => index !== pending.index);
      await persistSshTunnelChanges(pending, tunnels);
      setPendingSshTunnelDelete(null);
    } catch (error) {
      setTerminalError(fallbackOnlyErrorMessage(error, "删除 SSH 隧道失败"));
    }
  }

  function reconnectActiveSsh() {
    if (!activePaneTab?.runtime_session_id || !activePaneTab.saved_session_id) return;
    void onReconnectTerminal(
      activeTab?.active_pane_id ?? "",
      activePaneTab.id,
      activePaneTab.saved_session_id,
      activePaneTab.runtime_session_id,
    );
    setSshTunnelNeedsReconnectBySessionId((current) => ({
      ...current,
      [activePaneTab.saved_session_id as string]: false,
    }));
  }

  async function startStoppedSshContainer(container: SshContainerInfo) {
    if (!activeSshContainersEnabled || !activeSshSessionId || container.running || containerStartPendingRef.current) return;
    containerStartPendingRef.current = true;
    const sessionId = activeSshSessionId;
    const runtimeId = isExternalSessionId(sessionId) ? activeRuntimeSessionId : null;
    const sourceTargetKey = containerTargetKey;
    const isCancelled = () => containerTargetKeyRef.current !== sourceTargetKey;
    setContainerPanelState((current) => ({ ...current, error: null }));
    try {
      await startSshContainer(sessionId, container.id, runtimeId);
      if (!isCancelled()) await loadSshContainers(sessionId, runtimeId, isCancelled);
    } catch (error) {
      if (isCancelled()) return;
      setContainerPanelState((current) => ({
        ...current,
        error: unknownErrorMessage(error, "启动容器失败", { blankStringFallback: true, objectMessage: true }),
      }));
    } finally {
      containerStartPendingRef.current = false;
    }
  }

  async function enterSshContainer(container: SshContainerInfo) {
    const terminalLayoutState = useTerminalLayoutStore.getState();
    const latestActiveTab = terminalLayoutState.tabs.find((tab) => tab.id === terminalLayoutState.activeTabId) ?? terminalLayoutState.tabs[0];
    const latestActivePane = latestActiveTab ? findPane(latestActiveTab.root, latestActiveTab.active_pane_id) : null;
    const latestActiveLeaf = latestActivePane?.kind === "leaf" ? latestActivePane : null;
    const latestActivePaneTab = latestActiveLeaf ? getActiveTerminalTab(latestActiveLeaf) : null;
    const latestSavedSessionId = latestActivePaneTab?.saved_session_id ?? null;
    const latestSavedSession = latestSavedSessionId
      ? (useSessionStore.getState().sessions.find((session) => session.id === latestSavedSessionId) ?? null)
      : null;
    const latestExternalOptions =
      latestSavedSessionId && isExternalSessionId(latestSavedSessionId)
        ? (externalSshOptionsById[latestSavedSessionId] ?? DEFAULT_EXTERNAL_SSH_OPTIONS)
        : null;
    const latestContainerEnabled =
      latestSavedSession?.type === "ssh"
        ? latestSavedSession.ssh_options?.container?.enabled === true
        : latestExternalOptions?.container?.enabled === true;
    if (!latestActiveTab || !latestActivePaneTab || !latestContainerEnabled || !latestSavedSessionId) return;

    const targetTerminalLayoutId = terminalLayoutState.activeTerminalLayoutId;
    const targetTerminalLayoutTabId = latestActiveTab.id;
    const targetPaneId = latestActiveTab.active_pane_id;
    const afterPaneTabId = latestActivePaneTab.id;
    const targetSavedSessionId = latestSavedSessionId;
    if (isExternalSessionId(targetSavedSessionId)) {
      const targetRuntimeSessionId = latestActivePaneTab.runtime_session_id;
      if (!targetRuntimeSessionId) return;
      try {
        await enterSshContainerRuntime(targetSavedSessionId, targetRuntimeSessionId, container.id);
      } catch (error) {
        setTerminalError(fallbackOnlyErrorMessage(error, "进入容器失败"));
      }
      return;
    }
    const title = container.name?.trim() || container.id.slice(0, 12);
    const targetPaneTab = addPaneTabAfter(targetPaneId, afterPaneTabId);
    setTerminalError(null);
    updatePaneTerminalTab(targetTerminalLayoutId, targetTerminalLayoutTabId, targetPaneId, targetPaneTab.id, {
      title: `容器: ${title}`,
      saved_session_id: targetSavedSessionId,
      connection_source: "ssh_container",
      container_target: { id: container.id, name: container.name?.trim() || null },
      restore_status: "pending",
      restore_error: null,
    });
    try {
      const runtime = await openSshContainerTerminal(targetSavedSessionId, targetPaneId, container.id, container.name);
      await bindOpenedTerminalRuntime(targetTerminalLayoutId, targetTerminalLayoutTabId, targetPaneId, targetPaneTab.id, runtime);
    } catch (error) {
      const message = fallbackOnlyErrorMessage(error, "进入容器失败");
      updatePaneTerminalTab(targetTerminalLayoutId, targetTerminalLayoutTabId, targetPaneId, targetPaneTab.id, {
        restore_status: "failed",
        restore_error: message,
      });
      setTerminalError(message);
    }
  }

  return {
    containerPanelState,
    externalSshTunnelEditor,
    setExternalSshTunnelEditor,
    sshTunnelEditor,
    setSshTunnelEditor,
    pendingSshTunnelDelete,
    setPendingSshTunnelDelete,
    sshTunnelNeedsReconnectBySessionId,
    refreshActiveSshContainers,
    changeExternalContainerRuntime,
    saveExternalTunnelOptions,
    openActiveSshTunnelEditor,
    requestDeleteActiveSshTunnel,
    saveSshTunnel,
    confirmDeleteSshTunnel,
    reconnectActiveSsh,
    startStoppedSshContainer,
    enterSshContainer,
  };
}
