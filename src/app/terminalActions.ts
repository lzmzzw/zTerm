// Author: Liz
import type { RuntimeSessionInfo } from "../features/terminal/terminalStore";
import type { PaneTerminalTab, TerminalLayoutTab } from "../features/terminal-layout/types";
import type { SavedSession } from "../features/sessions/types";
import { isReusableConnectionTab } from "../features/terminal-layout/terminalLayoutShellModel";
import { findPane, getLeafTerminalTabs } from "../features/terminal-layout/terminalLayoutLayout";
import { fallbackOnlyErrorMessage } from "../lib/unknownErrorMessage";

interface TerminalActionDependencies {
  workbenchId: string;
  workbenchTabId: string | null;
  activePaneTab: PaneTerminalTab | null;
  activeTab: TerminalLayoutTab | null | undefined;
  setTerminalError: (message: string | null) => void;
  addPaneTab: (paneId: string) => PaneTerminalTab;
  bindRuntimeToPaneTab: (
    terminalLayoutId: string,
    terminalLayoutTabId: string,
    paneId: string,
    paneTabId: string,
    runtime: RuntimeSessionInfo,
  ) => void;
  updatePaneTerminalTab: (
    terminalLayoutId: string,
    terminalLayoutTabId: string,
    paneId: string,
    paneTabId: string,
    patch: Partial<PaneTerminalTab>,
  ) => void;
  openTerminal: (savedSessionId: string, paneId: string) => Promise<RuntimeSessionInfo>;
  openSshContainerTerminal: (
    savedSessionId: string,
    paneId: string,
    containerId: string,
    containerName?: string | null,
  ) => Promise<RuntimeSessionInfo>;
  closeTerminal: (runtimeSessionId: string, options?: { releaseExternalSession?: boolean }) => Promise<void>;
  hasPaneTerminalTab: (
    terminalLayoutId: string,
    terminalLayoutTabId: string,
    paneId: string,
    paneTabId: string,
  ) => boolean;
  writeTerminal: (runtimeSessionId: string, data: string) => Promise<void>;
  activeRuntimeSessionId: string | null;
}

const pendingBindGenerations = new Map<string, number>();

function nextBindGeneration(workbenchId: string, tabId: string, paneId: string, paneTabId: string): number {
  const key = `${workbenchId}::${tabId}::${paneId}::${paneTabId}`;
  const next = (pendingBindGenerations.get(key) ?? 0) + 1;
  pendingBindGenerations.set(key, next);
  return next;
}

function isLatestBindGeneration(
  workbenchId: string,
  tabId: string,
  paneId: string,
  paneTabId: string,
  generation: number,
): boolean {
  return pendingBindGenerations.get(`${workbenchId}::${tabId}::${paneId}::${paneTabId}`) === generation;
}

export function createTerminalActions({
  workbenchId,
  workbenchTabId,
  activePaneTab,
  activeTab,
  setTerminalError,
  addPaneTab,
  bindRuntimeToPaneTab,
  updatePaneTerminalTab,
  openTerminal,
  openSshContainerTerminal,
  closeTerminal,
  hasPaneTerminalTab,
  writeTerminal,
  activeRuntimeSessionId,
}: TerminalActionDependencies) {
  async function openSession(session: SavedSession) {
    if (!activeTab || !activePaneTab) return;
    const targetWorkbenchId = workbenchId;
    const targetTerminalLayoutTabId = activeTab.id;
    const targetPaneId = activeTab.active_pane_id;
    const targetPaneTab = isReusableConnectionTab(activePaneTab) ? activePaneTab : addPaneTab(targetPaneId);
    const generation = nextBindGeneration(targetWorkbenchId, targetTerminalLayoutTabId, targetPaneId, targetPaneTab.id);
    setTerminalError(null);
    try {
      const runtime = await openTerminal(session.id, targetPaneId);
      if (
        !isLatestBindGeneration(targetWorkbenchId, targetTerminalLayoutTabId, targetPaneId, targetPaneTab.id, generation) ||
        !hasPaneTerminalTab(targetWorkbenchId, targetTerminalLayoutTabId, targetPaneId, targetPaneTab.id)
      ) {
        await closeTerminal(runtime.runtime_session_id);
        return;
      }
      bindRuntimeToPaneTab(targetWorkbenchId, targetTerminalLayoutTabId, targetPaneId, targetPaneTab.id, runtime);
    } catch (openError) {
      setTerminalError(fallbackOnlyErrorMessage(openError, "打开终端失败"));
    }
  }

  async function disconnectTerminal(paneId: string, paneTabId: string, runtimeSessionId: string) {
    if (!workbenchTabId) return;
    setTerminalError(null);
    try {
      await closeTerminal(runtimeSessionId);
      updatePaneTerminalTab(workbenchId, workbenchTabId, paneId, paneTabId, {
        runtime_session_id: null,
        restore_status: "failed",
        restore_error: "已断开连接",
      });
    } catch (error) {
      setTerminalError(fallbackOnlyErrorMessage(error, "断开连接失败"));
    }
  }

  async function reconnectTerminal(
    paneId: string,
    paneTabId: string,
    savedSessionId: string,
    runtimeSessionId: string | null,
  ) {
    if (!workbenchTabId) return;
    const targetPane = activeTab ? findPane(activeTab.root, paneId) : null;
    const targetPaneTab = targetPane?.kind === "leaf"
      ? getLeafTerminalTabs(targetPane).find((tab) => tab.id === paneTabId)
      : null;
    if (!targetPaneTab) return;
    const generation = nextBindGeneration(workbenchId, workbenchTabId, paneId, paneTabId);
    setTerminalError(null);
    try {
      if (runtimeSessionId) {
        await closeTerminal(runtimeSessionId, { releaseExternalSession: !isExternalSessionId(savedSessionId) });
      }
      if (!isLatestBindGeneration(workbenchId, workbenchTabId, paneId, paneTabId, generation)) return;
      updatePaneTerminalTab(workbenchId, workbenchTabId, paneId, paneTabId, {
        runtime_session_id: null,
        restore_status: "pending",
        restore_error: null,
      });
      if (!hasPaneTerminalTab(workbenchId, workbenchTabId, paneId, paneTabId)) return;
      const runtime =
        targetPaneTab.connection_source === "ssh_container" && targetPaneTab.container_target?.id
          ? await openSshContainerTerminal(
              savedSessionId,
              paneId,
              targetPaneTab.container_target.id,
              targetPaneTab.container_target.name ?? null,
            )
          : await openTerminal(savedSessionId, paneId);
      if (
        !isLatestBindGeneration(workbenchId, workbenchTabId, paneId, paneTabId, generation) ||
        !hasPaneTerminalTab(workbenchId, workbenchTabId, paneId, paneTabId)
      ) {
        await closeTerminal(runtime.runtime_session_id, { releaseExternalSession: !isExternalSessionId(savedSessionId) });
        return;
      }
      updatePaneTerminalTab(workbenchId, workbenchTabId, paneId, paneTabId, {
        runtime_session_id: runtime.runtime_session_id,
        saved_session_id: runtime.saved_session_id,
        title: runtime.title,
        restore_status: "connected",
        restore_error: null,
      });
    } catch (error) {
      const message = fallbackOnlyErrorMessage(error, "重新连接失败");
      updatePaneTerminalTab(workbenchId, workbenchTabId, paneId, paneTabId, {
        restore_status: "failed",
        restore_error: message,
      });
      setTerminalError(message);
    }
  }

  async function sendCommand(command: string) {
    if (!activeRuntimeSessionId) {
      setTerminalError("当前没有活动终端");
      return;
    }
    const value = command.trim();
    if (!value) return;
    setTerminalError(null);
    try {
      await writeTerminal(activeRuntimeSessionId, `${value}\r`);
    } catch (sendError) {
      setTerminalError(fallbackOnlyErrorMessage(sendError, "发送命令失败"));
    }
  }

  return {
    openSession,
    disconnectTerminal,
    reconnectTerminal,
    sendCommand,
  };
}

function isExternalSessionId(value: string | null | undefined) {
  return typeof value === "string" && value.startsWith("external:");
}
