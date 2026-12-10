// Author: Liz
import { type Dispatch, type SetStateAction, useEffect, useRef, useState } from "react";

import {
  agentCliLabels,
  closeAgentCodex,
  openAgentCodex,
  type AgentCli,
  type AgentCodexSession,
} from "../features/ai/agentCodexApi";
import type { SavedSession } from "../features/sessions/types";
import { useTerminalStore, type RuntimeSessionInfo } from "../features/terminal/terminalStore";
import { getLeafTerminalTabs } from "../features/terminal-layout/terminalLayoutLayout";
import { useTerminalLayoutStore } from "../features/terminal-layout/terminalLayoutStore";
import type { PaneNode, PaneTerminalTab, TerminalLayoutTab } from "../features/terminal-layout/types";
import { unknownErrorMessage } from "../lib/unknownErrorMessage";
import type { RightTool } from "./rightTools";

function agentConnectionKey(
  savedSessionId: string | null,
  runtimeSessionId: string | null,
  isContainerConnection = false,
) {
  if (savedSessionId && !isContainerConnection) return `connection:${savedSessionId}`;
  return runtimeSessionId ? `runtime:${runtimeSessionId}` : null;
}

function collectLiveAgentConnectionKeys(tabs: TerminalLayoutTab[]) {
  const keys = new Set<string>();
  const visit = (node: PaneNode) => {
    if (node.kind === "split") {
      visit(node.first);
      visit(node.second);
      return;
    }
    for (const terminalTab of getLeafTerminalTabs(node)) {
      const key = agentConnectionKey(
        terminalTab.saved_session_id,
        terminalTab.runtime_session_id,
        terminalTab.connection_source === "ssh_container",
      );
      if (key) keys.add(key);
    }
  };
  tabs.forEach((tab) => visit(tab.root));
  return keys;
}

interface UseAgentSidebarControllerArgs {
  tabs: TerminalLayoutTab[];
  terminalRuntimes: Record<string, RuntimeSessionInfo>;
  activePaneTab: PaneTerminalTab | null;
  activeSavedSessionId: string | null;
  activeSavedSession: SavedSession | null;
  activeRuntimeSessionId: string | null;
  activeRuntimeInfo: RuntimeSessionInfo | null;
  activeAgentTargetLabel: string | null;
  forgetTerminalRuntime: (runtimeSessionId: string) => void;
  setActiveTool: Dispatch<SetStateAction<RightTool | null>>;
}

export function useAgentSidebarController({
  tabs,
  terminalRuntimes,
  activePaneTab,
  activeSavedSessionId,
  activeSavedSession,
  activeRuntimeSessionId,
  activeRuntimeInfo,
  activeAgentTargetLabel,
  forgetTerminalRuntime,
  setActiveTool,
}: UseAgentSidebarControllerArgs) {
  const [agentSessionsByConnectionKey, setAgentSessionsByConnectionKey] = useState<Record<string, AgentCodexSession>>({});
  const agentSessionsRef = useRef<Record<string, AgentCodexSession>>({});
  const agentOpenPromisesRef = useRef<Map<string, Promise<AgentCodexSession | null>>>(new Map());
  const agentStoppingSessionIdsRef = useRef<Set<string>>(new Set());
  const [agentOpeningClis, setAgentOpeningClis] = useState<Record<string, AgentCli>>({});
  const [agentOpenError, setAgentOpenError] = useState<string | null>(null);
  const previousAgentConnectionKeyRef = useRef<string | null>(null);

  const activeAgentConnectionKey = agentConnectionKey(
    activeSavedSessionId,
    activeRuntimeSessionId,
    activePaneTab?.connection_source === "ssh_container",
  );
  const activeAgentConnectionKeyRef = useRef(activeAgentConnectionKey);
  activeAgentConnectionKeyRef.current = activeAgentConnectionKey;

  const activeAgentSession = activeAgentConnectionKey
    ? (agentSessionsByConnectionKey[activeAgentConnectionKey] ?? null)
    : null;
  const canStartActiveAgent = Boolean(
    activeAgentConnectionKey && activeRuntimeSessionId && activePaneTab &&
      activeRuntimeInfo?.kind !== "rdp_placeholder" && activeSavedSession?.type !== "rdp",
  );

  function removeAgentCodexSession(connectionKey: string, expectedSession?: AgentCodexSession) {
    if (expectedSession && agentSessionsRef.current[connectionKey] !== expectedSession) return;
    const next = Object.fromEntries(
      Object.entries(agentSessionsRef.current).filter(([currentConnectionKey]) => currentConnectionKey !== connectionKey),
    );
    agentSessionsRef.current = next;
    setAgentSessionsByConnectionKey(next);
  }

  async function stopAgentCodexSessionAndForgetRuntime(session: AgentCodexSession) {
    agentStoppingSessionIdsRef.current.add(session.agent_session_id);
    let stopped = false;
    try {
      await closeAgentCodex(session);
      stopped = true;
    } finally {
      if (stopped) forgetTerminalRuntime(session.runtime.runtime_session_id);
      agentStoppingSessionIdsRef.current.delete(session.agent_session_id);
    }
  }

  function setAgentConnectionOpening(connectionKey: string, cli: AgentCli | null) {
    setAgentOpeningClis((current) => {
      if (cli) return { ...current, [connectionKey]: cli };
      if (!current[connectionKey]) return current;
      const { [connectionKey]: _removed, ...next } = current;
      return next;
    });
  }

  function setAgentOpenErrorForConnection(connectionKey: string, error: string | null) {
    if (activeAgentConnectionKeyRef.current === connectionKey) setAgentOpenError(error);
  }

  function openAgentCodexForConnection(
    connectionKey: string,
    request: Parameters<typeof openAgentCodex>[0],
  ) {
    const existing = agentSessionsRef.current[connectionKey];
    if (existing) return Promise.resolve(existing);
    const opening = agentOpenPromisesRef.current.get(connectionKey);
    if (opening) return opening;

    setAgentConnectionOpening(connectionKey, request.cli);
    let operation: Promise<AgentCodexSession | null>;
    operation = openAgentCodex(request)
      .then(async (session) => {
        if (!collectLiveAgentConnectionKeys(useTerminalLayoutStore.getState().tabs).has(connectionKey)) {
          await stopAgentCodexSessionAndForgetRuntime(session).catch(() => undefined);
          return null;
        }
        useTerminalStore.setState((state) => ({
          runtimes: { ...state.runtimes, [session.runtime.runtime_session_id]: session.runtime },
        }));
        const next = { ...agentSessionsRef.current, [connectionKey]: session };
        agentSessionsRef.current = next;
        setAgentSessionsByConnectionKey(next);
        return session;
      })
      .finally(() => {
        if (agentOpenPromisesRef.current.get(connectionKey) === operation) {
          agentOpenPromisesRef.current.delete(connectionKey);
        }
        setAgentConnectionOpening(connectionKey, null);
      });
    agentOpenPromisesRef.current.set(connectionKey, operation);
    return operation;
  }

  function canManageActiveAgentSession(connectionKey: string, session: AgentCodexSession) {
    return activeAgentConnectionKeyRef.current === connectionKey &&
      agentSessionsRef.current[connectionKey] === session &&
      !agentOpenPromisesRef.current.has(connectionKey) &&
      !agentStoppingSessionIdsRef.current.has(session.agent_session_id);
  }

  async function startActiveAgent(cli: AgentCli) {
    if (!canStartActiveAgent || !activeAgentConnectionKey || !activeRuntimeSessionId || !activePaneTab) {
      setAgentOpenError("请先打开一个可操作的终端标签页。");
      return;
    }
    if (agentSessionsRef.current[activeAgentConnectionKey] || agentOpenPromisesRef.current.has(activeAgentConnectionKey)) return;
    const connectionKey = activeAgentConnectionKey;
    setAgentOpenErrorForConnection(connectionKey, null);
    try {
      await openAgentCodexForConnection(connectionKey, {
        tabId: activePaneTab.id,
        targetRuntimeSessionId: activeRuntimeSessionId,
        targetSavedSessionId: activeSavedSessionId,
        targetLabel: activeAgentTargetLabel ?? (activePaneTab.title || activeSavedSession?.name || "当前终端"),
        cli,
      });
    } catch (error) {
      setAgentOpenErrorForConnection(connectionKey, unknownErrorMessage(error, `${agentCliLabels[cli]} 启动失败`));
    }
  }

  async function restartActiveAgentCodex() {
    const connectionKey = activeAgentConnectionKey;
    const previousSession = activeAgentSession;
    if (!connectionKey || !previousSession || !canManageActiveAgentSession(connectionKey, previousSession)) return;
    setAgentOpenErrorForConnection(connectionKey, null);
    try {
      await stopAgentCodexSessionAndForgetRuntime(previousSession);
      removeAgentCodexSession(connectionKey, previousSession);
      if (!activePaneTab || !activeRuntimeSessionId) return;
      await openAgentCodexForConnection(connectionKey, {
        tabId: activePaneTab.id,
        targetRuntimeSessionId: activeRuntimeSessionId,
        targetSavedSessionId: activeSavedSessionId,
        targetLabel: activeAgentTargetLabel ?? (activePaneTab.title || activeSavedSession?.name || previousSession.target_label),
        cli: previousSession.cli,
      });
    } catch (error) {
      setAgentOpenErrorForConnection(connectionKey, unknownErrorMessage(error, `${agentCliLabels[previousSession.cli]} 重启失败`));
    }
  }

  async function closeActiveAgentCodex() {
    const connectionKey = activeAgentConnectionKey;
    const session = activeAgentSession;
    if (!connectionKey || !session || !canManageActiveAgentSession(connectionKey, session)) return;
    setAgentOpenErrorForConnection(connectionKey, null);
    try {
      await stopAgentCodexSessionAndForgetRuntime(session);
      removeAgentCodexSession(connectionKey, session);
      if (activeAgentConnectionKeyRef.current === connectionKey) setActiveTool(null);
    } catch (error) {
      setAgentOpenErrorForConnection(connectionKey, unknownErrorMessage(error, `${agentCliLabels[session.cli]} 关闭失败`));
    }
  }

  useEffect(() => {
    if (previousAgentConnectionKeyRef.current === activeAgentConnectionKey) return;
    previousAgentConnectionKeyRef.current = activeAgentConnectionKey;
    setAgentOpenError(null);
    setActiveTool((current) => {
      if (activeAgentConnectionKey && agentSessionsByConnectionKey[activeAgentConnectionKey]) return "agent";
      return current === "agent" ? null : current;
    });
  }, [activeAgentConnectionKey, agentSessionsByConnectionKey, setActiveTool]);

  useEffect(() => {
    const liveConnectionKeys = collectLiveAgentConnectionKeys(tabs);
    const removed = Object.entries(agentSessionsByConnectionKey).filter(([connectionKey]) => !liveConnectionKeys.has(connectionKey));
    if (removed.length === 0) return;
    for (const [, session] of removed) {
      void stopAgentCodexSessionAndForgetRuntime(session).catch(() => undefined);
    }
    const next = Object.fromEntries(Object.entries(agentSessionsRef.current).filter(([connectionKey]) => liveConnectionKeys.has(connectionKey)));
    agentSessionsRef.current = next;
    setAgentSessionsByConnectionKey(next);
  }, [agentSessionsByConnectionKey, tabs]);

  useEffect(() => {
    const exited = Object.entries(agentSessionsByConnectionKey).filter(([, session]) =>
      !terminalRuntimes[session.runtime.runtime_session_id] &&
      !agentStoppingSessionIdsRef.current.has(session.agent_session_id),
    );
    if (exited.length === 0) return;
    for (const [connectionKey, session] of exited) {
      removeAgentCodexSession(connectionKey, session);
      void stopAgentCodexSessionAndForgetRuntime(session).catch(() => undefined);
    }
  }, [agentSessionsByConnectionKey, terminalRuntimes]);

  return {
    agentSessionsByConnectionKey,
    activeAgentConnectionKey,
    activeAgentSession,
    agentOpeningClis,
    agentOpenError,
    setAgentOpenError,
    canStartActiveAgent,
    startActiveAgent,
    restartActiveAgentCodex,
    closeActiveAgentCodex,
  };
}
