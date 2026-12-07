// Author: Liz
import { LoaderCircle } from "lucide-react";
import { useEffect, useMemo, type ReactNode } from "react";

import { ZtSelect } from "../../components/ZtSelect";
import { ZtInlineError } from "../../components/ZtUi";
import { AgentApprovalQueue } from "./AgentApprovalQueue";
import { XtermPane } from "../terminal/XtermPane";
import { useTerminalStore } from "../terminal/terminalStore";
import type { McpApprovalMode, McpToolSecretInputs } from "./mcpStore";
import { agentCliLabels, type AgentCli, type AgentCodexSession, type AgentPendingInvocation } from "./agentCodexApi";

const EMPTY_LIVE_OUTPUT_CHUNKS: never[] = [];

export function AgentCodexPanel({
  session,
  active = true,
  activeTargetLabel,
  openingCli = null,
  emptyState,
  error,
  approvalMode,
  pendingInvocations,
  onApprovalModeChange,
  onClose,
  onConfirmTool,
  onRestart,
}: {
  session: AgentCodexSession | null;
  active?: boolean;
  activeTargetLabel?: string | null;
  openingCli?: AgentCli | null;
  emptyState?: ReactNode;
  error: string | null;
  approvalMode: McpApprovalMode;
  pendingInvocations: AgentPendingInvocation[];
  onApprovalModeChange: (mode: McpApprovalMode) => Promise<unknown> | unknown;
  onClose: () => Promise<unknown> | unknown;
  onConfirmTool: (invocationId: string, approved: boolean, secretInputs?: McpToolSecretInputs) => Promise<unknown> | unknown;
  onRestart: () => Promise<unknown> | unknown;
}) {
  const runtimeSessionId = session?.runtime.runtime_session_id ?? null;
  const cli = session?.cli ?? openingCli;
  const title = cli ? agentCliLabels[cli] : "Agent";
  const startupState = openingCli ? (
    <div className="zt-agent-codex-state" role="status"><LoaderCircle className="zt-spin" size={18} />正在启动本机 {agentCliLabels[openingCli]}...</div>
  ) : null;
  const errorState = error ? (
    <div className="zt-agent-codex-state is-error"><ZtInlineError>{error}</ZtInlineError></div>
  ) : null;
  const outputChunks = useTerminalStore((state) =>
    runtimeSessionId ? (state.outputChunks[runtimeSessionId] ?? EMPTY_LIVE_OUTPUT_CHUNKS) : EMPTY_LIVE_OUTPUT_CHUNKS,
  );
  const discardLiveOutputChunks = useTerminalStore((state) => state.discardLiveOutputChunks);
  const writeTerminal = useTerminalStore((state) => state.writeTerminal);
  const resizeTerminal = useTerminalStore((state) => state.resizeTerminal);
  const initialOutput = useMemo(
    () => (runtimeSessionId ? useTerminalStore.getState().getOutputTail(runtimeSessionId) : ""),
    [runtimeSessionId],
  );

  useEffect(() => {
    if (!runtimeSessionId) return undefined;
    return useTerminalStore.getState().beginLiveOutput(runtimeSessionId);
  }, [runtimeSessionId]);

  return (
    <div className="zt-agent-codex-panel">
      <header className="zt-agent-codex-header">
        <strong className="zt-agent-codex-title">{title}</strong>
        <label className="zt-ai-approval-mode">
          <span>审批模式</span>
          <ZtSelect
            ariaLabel="审批模式"
            className={`zt-ai-approval-select mode-${approvalMode}`}
            value={approvalMode}
            options={approvalOptions}
            onChange={(value) => void onApprovalModeChange(value as McpApprovalMode)}
          />
        </label>
        <span className="zt-agent-codex-target">关联连接：{activeTargetLabel ?? session?.target_label ?? "尚未选择终端"}</span>
      </header>

      {errorState}

      <div className="zt-agent-codex-terminal">
        {session && runtimeSessionId ? (
          <XtermPane
            applicationMode
            autoFocus={active}
            followOutput
            contextMenuEnabled
            contextMenuClearEnabled={false}
            contextMenuSearchEnabled={false}
            data={initialOutput}
            replayKind="raw"
            replayKey={runtimeSessionId}
            streamId={runtimeSessionId}
            liveChunks={outputChunks}
            onLiveChunksQueued={(throughSerial) => discardLiveOutputChunks(runtimeSessionId, throughSerial)}
            onInput={(data, metadata) => void writeTerminal(runtimeSessionId, data, metadata?.encoding)}
            onCloseTerminal={() => void onClose()}
            onResize={(cols, rows) => void resizeTerminal(runtimeSessionId, cols, rows)}
            onRestart={() => void onRestart()}
          />
        ) : startupState ?? emptyState}
      </div>
      <AgentApprovalQueue pendingInvocations={pendingInvocations} onConfirmTool={onConfirmTool} />
    </div>
  );
}

const approvalOptions = [
  { value: "request_approval", label: "每次批准" },
  { value: "safe", label: "高效审批" },
  { value: "full_access", label: "完全自动" },
];
