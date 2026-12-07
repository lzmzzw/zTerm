// Author: Liz
import { ChevronLeft, ChevronRight, Eye, EyeOff, LoaderCircle } from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState } from "react";

import { ZtInlineError } from "../../components/ZtUi";
import { unknownErrorMessage } from "../../lib/unknownErrorMessage";
import type { McpToolPendingInvocation, McpToolSecretInputs } from "./mcpStore";

type ConfirmTool = (invocationId: string, approved: boolean, secretInputs?: McpToolSecretInputs) => Promise<unknown> | unknown;

export function AgentApprovalQueue({ pendingInvocations, onConfirmTool }: {
  pendingInvocations: McpToolPendingInvocation[];
  onConfirmTool: ConfirmTool;
}) {
  const pending = useMemo(() => pendingInvocations.filter((item) => item.status === "pending"), [pendingInvocations]);
  const [selection, setSelection] = useState<{ id: string | null; index: number }>({ id: null, index: 0 });
  const foundIndex = pending.findIndex((item) => item.id === selection.id);
  const index = foundIndex >= 0 ? foundIndex : Math.min(selection.index, Math.max(0, pending.length - 1));
  const selectedId = pending[index]?.id ?? null;

  useEffect(() => {
    setSelection((current) => current.id === selectedId && current.index === index ? current : { id: selectedId, index });
  }, [selectedId, index]);

  if (pending.length === 0) return null;

  function select(nextIndex: number) {
    setSelection({ id: pending[nextIndex].id, index: nextIndex });
  }

  return (
    <div className="zt-agent-codex-approvals" aria-label="待审批操作">
      {pending.length > 1 ? (
        <details className="zt-ai-pending-list">
          <summary>待处理（{pending.length}）</summary>
          <nav aria-label="待处理连接与操作">
            {pending.map((item, itemIndex) => (
              <button key={item.id} type="button" aria-current={item.id === selectedId ? "true" : undefined} onClick={() => select(itemIndex)}>
                <strong title={item.connection_context?.session_name || item.target_summary || item.tool_title}>{item.connection_context?.session_name || item.target_summary || item.tool_title}</strong>
                <span title={item.connection_context ? connectionAddress(item) : item.tool_id}>{item.connection_context ? connectionAddress(item) : item.tool_id}</span>
              </button>
            ))}
          </nav>
        </details>
      ) : null}
      {pending.map((item, itemIndex) => (
        <ApprovalCard
          key={requestBinding(item)}
          invocation={item}
          selected={item.id === selectedId}
          index={itemIndex}
          count={pending.length}
          onSelect={select}
          onConfirmTool={onConfirmTool}
        />
      ))}
    </div>
  );
}

// Each pending request owns its local secret. Removing or changing its immutable target
// unmounts this card; switching cards preserves only that request's in-memory input.
function ApprovalCard({ invocation, selected, index, count, onSelect, onConfirmTool }: {
  invocation: McpToolPendingInvocation;
  selected: boolean;
  index: number;
  count: number;
  onSelect: (index: number) => void;
  onConfirmTool: ConfirmTool;
}) {
  const [password, setPassword] = useState("");
  const [showPassword, setShowPassword] = useState(false);
  const [confirmationState, setConfirmationState] = useState<"approving" | "rejecting" | null>(null);
  const [confirmationError, setConfirmationError] = useState<string | null>(null);
  const confirming = useRef(false);
  const inputId = useId();
  const context = invocation.connection_context;
  const requiresPassword = Boolean(invocation.requires_secret_input);
  // An older/malformed backend response must not invite an unidentified session password.
  const missingIdentity = requiresPassword && invocation.tool_id === "sessions.save" && !context;

  useEffect(() => {
    if (!selected) setShowPassword(false);
  }, [selected]);

  async function confirm(approved: boolean) {
    if (confirming.current || (approved && (missingIdentity || (requiresPassword && !password.trim())))) return;
    confirming.current = true;
    setConfirmationState(approved ? "approving" : "rejecting");
    setConfirmationError(null);
    const submittedPassword = password;
    setPassword("");
    setShowPassword(false);
    try {
      await onConfirmTool(invocation.id, approved, approved && requiresPassword ? { password: submittedPassword } : undefined);
    } catch (error) {
      setConfirmationError(!approved ? "拒绝未完成，请重试。" : requiresPassword ? "操作未完成，请重新输入密码后重试。" : unknownErrorMessage(error, "操作未完成，请重试。"));
    } finally {
      confirming.current = false;
      setConfirmationState(null);
    }
  }

  if (!selected) return null;

  const secretLabel = invocation.secret_input_label || "本次操作所需密码";
  return (
    <section className={`zt-ai-tool-card risk-${invocation.risk_level}`} aria-busy={Boolean(confirmationState)} aria-label={operationTitle(invocation)}>
      <header>
        <strong title={context?.session_name || operationTitle(invocation)}>{context?.session_name || operationTitle(invocation)}</strong>
        {count > 1 ? (
          <nav className="zt-ai-tool-queue" aria-label="切换待审批操作">
            <button type="button" aria-label="上一项待审批操作" disabled={index === 0} onClick={() => onSelect(index - 1)}><ChevronLeft size={14} /></button>
            <span>{index + 1} / {count}</span>
            <button type="button" aria-label="下一项待审批操作" disabled={index === count - 1} onClick={() => onSelect(index + 1)}><ChevronRight size={14} /></button>
          </nav>
        ) : null}
      </header>
      <div className="zt-ai-tool-details" tabIndex={0} role="region" aria-label="审批操作详情">
        {context ? (
          <div className="zt-ai-connection-identity">
            <dl>
              <div><dt>协议</dt><dd>{context.protocol.toUpperCase()}</dd></div>
              <div><dt>地址</dt><dd>{hostAndPort(context.host, context.port)}</dd></div>
              <div><dt>账号</dt><dd>{context.username}</dd></div>
              {context.group_name ? <div><dt>分组</dt><dd>{context.group_name}</dd></div> : null}
            </dl>
          </div>
        ) : invocation.target_summary ? <div className="zt-ai-tool-summary"><p><span>目标</span><strong>{invocation.target_summary}</strong></p></div> : null}
        {missingIdentity ? <ZtInlineError>缺少连接身份，请拒绝此项并重新发起创建或修改。</ZtInlineError> : null}
        {invocation.risk_summary ? <p className="zt-ai-tool-risk-note">{invocation.risk_summary}</p> : null}
        <details className="zt-ai-operation-details" open={!context}>
          <summary>操作详情</summary>
          <div className="zt-ai-tool-summary">
            <p><span>工具</span><code>{invocation.tool_id}</code></p>
            <p><span>参数</span><code>{invocation.arguments_summary}</code></p>
            {invocation.reason ? <p><span>原因</span><strong>{invocation.reason}</strong></p> : null}
          </div>
        </details>
      </div>
      <footer>
        {confirmationError ? <ZtInlineError>{confirmationError}</ZtInlineError> : null}
        {requiresPassword ? (
          <div className="zt-ai-tool-secret">
            <label htmlFor={inputId}>{secretLabel}</label>
            <div className="zt-ai-secret-input">
              <input
                id={inputId}
                type={showPassword ? "text" : "password"}
                autoComplete="off"
                spellCheck={false}
                autoCapitalize="none"
                aria-required="true"
                disabled={Boolean(confirmationState) || missingIdentity}
                value={password}
                onChange={(event) => setPassword(event.currentTarget.value)}
              />
              <button type="button" className="zt-ai-secret-visibility" aria-label={showPassword ? "隐藏密码" : "显示密码"} aria-pressed={showPassword} disabled={Boolean(confirmationState) || missingIdentity} onClick={() => setShowPassword((current) => !current)}>
                {showPassword ? <EyeOff size={15} /> : <Eye size={15} />}
              </button>
            </div>
          </div>
        ) : null}
        <div className="zt-ai-tool-actions">
          <button type="button" disabled={Boolean(confirmationState) || missingIdentity || (requiresPassword && !password.trim())} onClick={() => void confirm(true)}>
            {confirmationState === "approving" ? <><LoaderCircle className="zt-spin" size={14} />执行中...</> : context ? context.operation === "create" ? "保存连接" : "保存修改" : "批准"}
          </button>
          <button type="button" disabled={Boolean(confirmationState)} onClick={() => void confirm(false)}>
            {confirmationState === "rejecting" ? <><LoaderCircle className="zt-spin" size={14} />拒绝中...</> : context ? context.operation === "create" ? "拒绝创建" : "拒绝修改" : "拒绝"}
          </button>
        </div>
      </footer>
    </section>
  );
}

function operationTitle(invocation: McpToolPendingInvocation) {
  if (invocation.connection_context) return invocation.connection_context.operation === "create" ? "创建连接" : "修改连接";
  return invocation.tool_title || invocation.tool_id;
}

function hostAndPort(host: string, port: number) {
  return `${host.includes(":") && !host.startsWith("[") ? `[${host}]` : host}:${port}`;
}

function connectionAddress(invocation: McpToolPendingInvocation) {
  const context = invocation.connection_context!;
  return `${context.protocol.toUpperCase()}  ${context.username}@${hostAndPort(context.host, context.port)}`;
}

function requestBinding(invocation: McpToolPendingInvocation) {
  return JSON.stringify([
    invocation.id, invocation.tool_id, invocation.created_at_ms, invocation.connection_context,
    invocation.target_summary, invocation.arguments_summary, invocation.requires_secret_input,
    invocation.secret_input_label,
  ]);
}
