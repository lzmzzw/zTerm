// Author: Liz
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use tauri::{Emitter, Manager};
use tokio::sync::Notify;
use uuid::Uuid;

use super::ai_tool_helpers::{
    affected_domains_for_tool, assess_risk, credential_id_from_ref,
    ensure_visible_ssh_runtime_info, nonempty_str_field, normalize_optional, normalized_arguments,
    object_arg, optional_int_arg, optional_string_arg, optional_transfer_conflict_policy_arg,
    optional_transfer_kind_arg, parse_session_url, recover_password_misplaced_in_name,
    reject_secret_argument_values, requires_confirmation, requires_session_password,
    sanitized_session_value, sanitized_transfer_task_value, secret_inputs_password,
    secret_inputs_present_for_tool, session_protocol_label, set_missing_string, string_arg,
    string_arg_preserve, summarize_arguments, take_nonempty_string, target_summary,
    terminal_output_for_response, terminal_read_budget, terminal_read_output_for_response,
    terminal_write_result_summary, validate_arguments, validate_transfer_tool_session,
    AUTH_REUSE_MARKER_KEY,
};
pub(crate) use super::ai_tool_helpers::{TERMINAL_READ_DEFAULT_CHARS, TERMINAL_READ_MAX_CHARS};
use crate::{
    error::{AppError, AppResult},
    models::{
        ai::{
            AiApprovalMode, AiToolAuditListRequest, AiToolAuditRecord, AiToolConfirmRequest,
            AiToolDefinition, AiToolFrontendActionEvent, AiToolInvocationStatus,
            AiToolPendingInvocation, AiToolPrepareRequest, AiToolSecretInputs,
        },
        credential::{CredentialDraft, CredentialKind, CredentialRecord},
        session::{AuthMode, SavedSession, SavedSessionDraft, SessionType},
        sftp::{TransferConflictPolicy, TransferDirection, TransferEndpoint, TransferTaskOrigin},
        terminal::{RuntimeSessionInfo, RuntimeSessionKind},
    },
    security::redaction::redact_sensitive,
    services::{
        ai_tool_catalog::{tool_definition, tool_definitions},
        command_history_service::CommandHistoryService,
        credential_service::CredentialService,
        sftp_service::{local_path_total_bytes, SftpService},
        ssh_command_service::SshCommandService,
        terminal_manager::TerminalManager,
        transfer_queue::{spawn_endpoint_transfer, TransferQueue},
    },
    storage::{
        ai::{
            ai_tool_pending_exists, delete_ai_tool_pending, find_ai_tool_pending_by_request,
            get_ai_tool_audit_by_invocation_id, get_ai_tool_pending_state, insert_ai_tool_audit,
            list_ai_tool_audits, list_ai_tool_pending, prepare_ai_tool_pending_connection_context,
            upsert_ai_tool_pending, AI_TOOL_PENDING_TTL_MS,
        },
        sessions::{get_session, list_sessions, save_session},
        sqlite::SqliteStore,
        transfers::list_transfer_tasks,
    },
    time::now_ms,
    validation::required_text,
};

pub struct AiTerminalOutputSnapshot {
    pub output: Option<String>,
    pub cursor: Option<usize>,
    pub truncated: bool,
}

pub trait AiToolCommandWriter: Send + Sync {
    fn write_terminal(&self, runtime_session_id: &str, data: &str) -> AppResult<()>;

    fn emit_tool_action(&self, _event: AiToolFrontendActionEvent) -> AppResult<()> {
        Ok(())
    }

    fn app_handle(&self) -> Option<tauri::AppHandle> {
        None
    }

    fn notify_pending_tools(&self) -> AppResult<()> {
        Ok(())
    }

    fn list_terminals(&self) -> AppResult<Vec<RuntimeSessionInfo>> {
        Ok(Vec::new())
    }

    fn terminal_output_cursor(&self, _runtime_session_id: &str) -> AppResult<Option<usize>> {
        Ok(None)
    }

    fn read_terminal_output_after(
        &self,
        _runtime_session_id: &str,
        _cursor: usize,
    ) -> AppResult<Option<String>> {
        Ok(None)
    }

    fn read_terminal_output_snapshot(
        &self,
        runtime_session_id: &str,
        cursor: Option<usize>,
        max_chars: usize,
    ) -> AppResult<AiTerminalOutputSnapshot> {
        let output = match cursor {
            Some(cursor) => self.read_terminal_output_after(runtime_session_id, cursor)?,
            None => self.read_terminal_output_tail(runtime_session_id, max_chars)?,
        };
        Ok(AiTerminalOutputSnapshot {
            output,
            cursor: self.terminal_output_cursor(runtime_session_id)?,
            truncated: false,
        })
    }

    fn read_terminal_output_tail(
        &self,
        _runtime_session_id: &str,
        _max_chars: usize,
    ) -> AppResult<Option<String>> {
        Ok(None)
    }
}

#[derive(Debug, Clone)]
pub struct AiToolExecutionOutcome {
    pub pending_invocation: Option<AiToolPendingInvocation>,
    pub audit_record: Option<AiToolAuditRecord>,
    pub structured_content: Option<Value>,
}

#[derive(Debug, Clone)]
struct AiToolExecutionResult {
    summary: String,
    affected_domains: Vec<String>,
    structured_content: Option<Value>,
}

#[derive(Clone)]
pub struct AiToolService {
    writer: Arc<dyn AiToolCommandWriter>,
    credential_service: Option<CredentialService>,
    transfer_queue: Option<TransferQueue>,
    sftp_service: Option<SftpService>,
    ssh_command_service: Option<SshCommandService>,
    completion_broker: Arc<AiToolCompletionBroker>,
    active_terminal: Arc<Mutex<Option<String>>>,
}

const COMPLETION_TTL: Duration = Duration::from_secs(15 * 60);
const COMPLETION_MAX_ENTRIES: usize = 128;

#[derive(Default)]
struct AiToolCompletionBroker {
    completed: Mutex<HashMap<String, (Instant, AiToolExecutionOutcome)>>,
    confirming: Mutex<HashSet<String>>,
    changed: Notify,
}

struct ConfirmationClaim<'a> {
    confirming: &'a Mutex<HashSet<String>>,
    invocation_id: String,
}

impl Drop for ConfirmationClaim<'_> {
    fn drop(&mut self) {
        if let Ok(mut confirming) = self.confirming.lock() {
            confirming.remove(&self.invocation_id);
        }
    }
}

impl AiToolCompletionBroker {
    fn claim(&self, invocation_id: &str) -> AppResult<ConfirmationClaim<'_>> {
        if !self
            .confirming
            .lock()
            .map_err(|_| AppError::ai("工具确认状态锁已损坏"))?
            .insert(invocation_id.to_string())
        {
            return Err(AppError::validation("该操作正在处理，请等待原审批结果"));
        }
        Ok(ConfirmationClaim {
            confirming: &self.confirming,
            invocation_id: invocation_id.to_string(),
        })
    }

    fn publish(&self, outcome: AiToolExecutionOutcome) -> AppResult<()> {
        let invocation_id = outcome
            .audit_record
            .as_ref()
            .map(|audit| audit.invocation_id.clone())
            .ok_or_else(|| AppError::ai("MCP 审批完成结果缺少审计记录"))?;
        let mut completed = self
            .completed
            .lock()
            .map_err(|_| AppError::ai("MCP 审批完成状态锁已损坏"))?;
        prune_completions(&mut completed);
        completed.insert(invocation_id, (Instant::now(), outcome));
        prune_completions(&mut completed);
        drop(completed);
        self.changed.notify_waiters();
        Ok(())
    }

    fn get(&self, invocation_id: &str) -> AppResult<Option<AiToolExecutionOutcome>> {
        let mut completed = self
            .completed
            .lock()
            .map_err(|_| AppError::ai("MCP 审批完成状态锁已损坏"))?;
        prune_completions(&mut completed);
        Ok(completed
            .get(invocation_id)
            .map(|(_, outcome)| outcome.clone()))
    }
}

fn prune_completions(completed: &mut HashMap<String, (Instant, AiToolExecutionOutcome)>) {
    let now = Instant::now();
    completed.retain(|_, (created_at, _)| now.duration_since(*created_at) <= COMPLETION_TTL);
    if completed.len() <= COMPLETION_MAX_ENTRIES {
        return;
    }
    let mut ranked = completed
        .iter()
        .map(|(invocation_id, (created_at, _))| (invocation_id.clone(), *created_at))
        .collect::<Vec<_>>();
    ranked.sort_by_key(|(_, created_at)| *created_at);
    for (invocation_id, _) in ranked
        .into_iter()
        .take(completed.len() - COMPLETION_MAX_ENTRIES)
    {
        completed.remove(&invocation_id);
    }
}

#[derive(Clone)]
pub struct RuntimeAiToolWriter {
    manager: Arc<TerminalManager>,
    history: Arc<CommandHistoryService>,
    app_handle: Option<tauri::AppHandle>,
}

impl RuntimeAiToolWriter {
    pub fn new(manager: Arc<TerminalManager>, history: Arc<CommandHistoryService>) -> Self {
        Self {
            manager,
            history,
            app_handle: None,
        }
    }

    pub fn with_app_handle(
        manager: Arc<TerminalManager>,
        history: Arc<CommandHistoryService>,
        app_handle: tauri::AppHandle,
    ) -> Self {
        Self {
            manager,
            history,
            app_handle: Some(app_handle),
        }
    }
}

impl AiToolCommandWriter for RuntimeAiToolWriter {
    fn emit_tool_action(&self, event: AiToolFrontendActionEvent) -> AppResult<()> {
        if let Some(app_handle) = &self.app_handle {
            app_handle
                .emit("zterm:tool-action", event)
                .map_err(|error| AppError::ai(format!("分发前端工具动作失败: {error}")))?;
        }
        Ok(())
    }

    fn app_handle(&self) -> Option<tauri::AppHandle> {
        self.app_handle.clone()
    }

    fn notify_pending_tools(&self) -> AppResult<()> {
        if let Some(app_handle) = &self.app_handle {
            app_handle
                .emit("zterm:tool-pending", ())
                .map_err(|error| AppError::ai(format!("通知待确认工具失败: {error}")))?;
            if let Some(window) = app_handle.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }
        Ok(())
    }

    fn list_terminals(&self) -> AppResult<Vec<RuntimeSessionInfo>> {
        self.manager.runtime_infos()
    }

    fn write_terminal(&self, runtime_session_id: &str, data: &str) -> AppResult<()> {
        let awaiting_sensitive = self.manager.is_awaiting_sensitive_input(runtime_session_id);
        self.manager.write(runtime_session_id, data)?;
        if awaiting_sensitive || self.manager.is_awaiting_sensitive_input(runtime_session_id) {
            self.history.clear_input_buffer(runtime_session_id);
            Ok(())
        } else {
            self.history.capture_input(runtime_session_id, data)
        }
    }

    fn terminal_output_cursor(&self, runtime_session_id: &str) -> AppResult<Option<usize>> {
        self.manager.output_cursor(runtime_session_id).map(Some)
    }

    fn read_terminal_output_after(
        &self,
        runtime_session_id: &str,
        cursor: usize,
    ) -> AppResult<Option<String>> {
        self.manager
            .wait_for_output_after(runtime_session_id, cursor, 2500, 250, 4000)
    }

    fn read_terminal_output_snapshot(
        &self,
        runtime_session_id: &str,
        cursor: Option<usize>,
        max_chars: usize,
    ) -> AppResult<AiTerminalOutputSnapshot> {
        let read = match cursor {
            Some(cursor) => self.manager.wait_for_output_read_after(
                runtime_session_id,
                cursor,
                2500,
                250,
                max_chars,
            )?,
            None => Some(self.manager.output_read_after_cursor(
                runtime_session_id,
                0,
                max_chars,
            )?),
        };
        Ok(match read {
            Some(read) => AiTerminalOutputSnapshot {
                output: Some(read.output),
                cursor: Some(read.cursor),
                truncated: read.truncated,
            },
            None => AiTerminalOutputSnapshot {
                output: None,
                cursor,
                truncated: false,
            },
        })
    }

    fn read_terminal_output_tail(
        &self,
        runtime_session_id: &str,
        max_chars: usize,
    ) -> AppResult<Option<String>> {
        self.manager.output_tail(runtime_session_id, max_chars)
    }
}

impl AiToolService {
    pub fn with_writer(writer: Arc<dyn AiToolCommandWriter>) -> Self {
        Self {
            writer,
            credential_service: None,
            transfer_queue: None,
            sftp_service: None,
            ssh_command_service: None,
            completion_broker: Arc::new(AiToolCompletionBroker::default()),
            active_terminal: Arc::new(Mutex::new(None)),
        }
    }

    pub fn with_credential_service(
        writer: Arc<dyn AiToolCommandWriter>,
        credential_service: CredentialService,
    ) -> Self {
        Self {
            credential_service: Some(credential_service),
            ..Self::with_writer(writer)
        }
    }

    pub fn with_runtime_services(
        writer: Arc<dyn AiToolCommandWriter>,
        credential_service: CredentialService,
        transfer_queue: TransferQueue,
        sftp_service: SftpService,
        ssh_command_service: SshCommandService,
    ) -> Self {
        Self {
            credential_service: Some(credential_service),
            transfer_queue: Some(transfer_queue),
            sftp_service: Some(sftp_service),
            ssh_command_service: Some(ssh_command_service),
            ..Self::with_writer(writer)
        }
    }

    /// UI observation only; never changes a bound or pending command target.
    pub fn set_active_terminal(&self, runtime_session_id: Option<String>) -> AppResult<()> {
        let mut active = self
            .active_terminal
            .lock()
            .map_err(|_| AppError::ai("活动终端上下文锁已损坏"))?;
        *active = None;
        if let Some(id) = runtime_session_id {
            self.ensure_visible_ssh_runtime(&id)?;
            *active = Some(id);
        }
        Ok(())
    }

    pub fn definitions(&self) -> Vec<AiToolDefinition> {
        tool_definitions()
    }

    pub fn saved_session_id_for_runtime(
        &self,
        runtime_session_id: &str,
    ) -> AppResult<Option<String>> {
        let runtime_session_id = required_text("运行时会话 ID", runtime_session_id)?;
        Ok(self
            .find_runtime(&runtime_session_id)?
            .and_then(|runtime| runtime.saved_session_id))
    }

    pub fn ensure_visible_ssh_runtime(&self, runtime_session_id: &str) -> AppResult<()> {
        let runtime_session_id = required_text("运行时会话 ID", runtime_session_id)?;
        let runtime = self.find_runtime(&runtime_session_id)?.ok_or_else(|| {
            AppError::not_found(format!("终端运行态不存在: {runtime_session_id}"))
        })?;
        ensure_visible_ssh_runtime_info(&runtime)
    }

    /// Resolves the default runtime for a sidebar agent without expanding its connection scope.
    ///
    /// A still-visible initial runtime is always retained.  A closed regular SSH runtime may
    /// fall back to another visible regular SSH runtime for the same saved connection.  Container
    /// runtimes intentionally never use this fallback: their container identity is not encoded by
    /// `saved_session_id` and selecting another runtime would cross that boundary.
    pub fn resolve_sidebar_default_ssh_runtime(
        &self,
        initial_runtime_session_id: &str,
        saved_session_id: Option<&str>,
        initial_runtime_kind: RuntimeSessionKind,
    ) -> AppResult<String> {
        let initial_runtime_session_id =
            required_text("初始运行时会话 ID", initial_runtime_session_id)?;
        let runtimes = self.writer.list_terminals()?;

        if let Some(runtime) = runtimes
            .iter()
            .find(|runtime| runtime.runtime_session_id == initial_runtime_session_id)
        {
            ensure_visible_ssh_runtime_info(runtime)?;
            return Ok(runtime.runtime_session_id.clone());
        }

        if initial_runtime_kind != RuntimeSessionKind::Ssh {
            return Err(AppError::not_found(format!(
                "初始 SSH 终端已关闭，且该终端不允许按连接回退: {initial_runtime_session_id}"
            )));
        }
        let Some(saved_session_id) = saved_session_id
            .map(str::trim)
            .filter(|saved_session_id| !saved_session_id.is_empty())
        else {
            return Err(AppError::not_found(format!(
                "初始 SSH 终端已关闭，且没有可回退的已保存连接: {initial_runtime_session_id}"
            )));
        };

        let fallback = runtimes
            .iter()
            .filter(|runtime| {
                runtime.kind == RuntimeSessionKind::Ssh
                    && runtime.saved_session_id.as_deref() == Some(saved_session_id)
            })
            .min_by(|left, right| left.runtime_session_id.cmp(&right.runtime_session_id))
            .ok_or_else(|| {
                AppError::not_found(format!(
                    "初始 SSH 终端已关闭，当前没有同一连接的可见 SSH 终端: {saved_session_id}"
                ))
            })?;
        Ok(fallback.runtime_session_id.clone())
    }

    fn find_runtime(&self, runtime_session_id: &str) -> AppResult<Option<RuntimeSessionInfo>> {
        Ok(self
            .writer
            .list_terminals()?
            .into_iter()
            .find(|runtime| runtime.runtime_session_id == runtime_session_id))
    }

    pub fn prepare(
        &self,
        store: &SqliteStore,
        request: AiToolPrepareRequest,
    ) -> AppResult<AiToolPendingInvocation> {
        let (pending, arguments) =
            self.build_pending(store, request, AiApprovalMode::RequestApproval)?;
        upsert_ai_tool_pending(store, &pending, &arguments)?;
        Ok(pending)
    }

    pub fn execute_if_allowed(
        &self,
        store: &SqliteStore,
        request: AiToolPrepareRequest,
        approval_mode: AiApprovalMode,
    ) -> AppResult<AiToolExecutionOutcome> {
        let (pending, arguments) = self.build_pending(store, request, approval_mode)?;
        if pending.requires_confirmation {
            let invocation = if pending.requested_by.as_deref() == Some("mcp") {
                match find_ai_tool_pending_by_request(store, &pending.tool_id, &arguments, "mcp")? {
                    Some(existing) => existing,
                    None => {
                        upsert_ai_tool_pending(store, &pending, &arguments)?;
                        pending
                    }
                }
            } else {
                upsert_ai_tool_pending(store, &pending, &arguments)?;
                pending
            };
            let _ = self.writer.notify_pending_tools();
            return Ok(AiToolExecutionOutcome {
                pending_invocation: Some(invocation),
                audit_record: None,
                structured_content: None,
            });
        }

        let invocation_id = pending.id.clone();
        let (audit, structured_content) = self.audit_execution(
            store,
            invocation_id,
            pending,
            &arguments,
            true,
            None,
            Some(
                json!({ "approval_mode": approval_mode.as_str(), "auto_approved": true })
                    .to_string(),
            ),
        )?;
        Ok(AiToolExecutionOutcome {
            pending_invocation: None,
            audit_record: Some(audit),
            structured_content,
        })
    }

    fn build_pending(
        &self,
        store: &SqliteStore,
        request: AiToolPrepareRequest,
        approval_mode: AiApprovalMode,
    ) -> AppResult<(AiToolPendingInvocation, Value)> {
        let tool = tool_definition(&request.tool_id)?;
        let requested_by = normalize_optional(request.requested_by);
        let mut arguments = self.prepare_arguments_for_tool(
            store,
            &tool.id,
            request.arguments,
            requested_by.as_deref() == Some("mcp"),
        )?;
        reject_secret_argument_values(&arguments)?;
        validate_arguments(&tool.id, &arguments)?;
        let risk = assess_risk(&tool, &arguments);
        let requires_secret_input = requires_session_password(&tool.id, &arguments)?;
        let reuses_saved_auth =
            tool.id == "sessions.save" && arguments.get(AUTH_REUSE_MARKER_KEY).is_some();
        let requires_confirmation = requires_confirmation(approval_mode, risk.level)
            || requires_secret_input
            || reuses_saved_auth;
        let mut pending = AiToolPendingInvocation {
            id: Uuid::new_v4().to_string(),
            tool_id: tool.id,
            tool_title: tool.title,
            risk_level: risk.level,
            arguments_summary: summarize_arguments(&arguments),
            target_summary: target_summary(&arguments),
            connection_context: None,
            risk_summary: risk.summary,
            requires_confirmation,
            requires_secret_input,
            secret_input_label: None,
            status: AiToolInvocationStatus::Pending,
            created_at_ms: now_ms(),
            run_id: normalize_optional(request.run_id),
            step_id: normalize_optional(request.step_id),
            reason: normalize_optional(request.reason),
            requested_by,
        };
        prepare_ai_tool_pending_connection_context(store, &mut pending, &mut arguments)?;
        Ok((pending, arguments))
    }

    pub fn confirm(
        &self,
        store: &SqliteStore,
        request: AiToolConfirmRequest,
    ) -> AppResult<AiToolAuditRecord> {
        let invocation_id = required_text("待确认工具调用 ID", request.invocation_id)?;
        let _claim = self.completion_broker.claim(&invocation_id)?;
        if let Some(audit) = get_ai_tool_audit_by_invocation_id(store, &invocation_id)? {
            // A repeated UI request must never repeat a completed side effect.
            delete_ai_tool_pending(store, &invocation_id)?;
            self.completion_broker.changed.notify_waiters();
            return Ok(audit);
        }
        let (pending, arguments) = get_ai_tool_pending_state(store, &invocation_id)?;
        if now_ms().saturating_sub(pending.created_at_ms) > AI_TOOL_PENDING_TTL_MS {
            self.cleanup_rejected_prepared_secret(&pending.tool_id, &arguments);
            delete_ai_tool_pending(store, &invocation_id)?;
            self.completion_broker.changed.notify_waiters();
            return Err(AppError::validation("审批请求已过期，请重新发起"));
        }
        let requested_by_mcp = pending.requested_by.as_deref() == Some("mcp");
        let (audit, structured_content) = self.audit_execution(
            store,
            invocation_id,
            pending,
            &arguments,
            request.approved,
            request.secret_inputs,
            normalize_optional(request.audit_context_json),
        )?;
        delete_ai_tool_pending(store, &audit.invocation_id)?;
        if requested_by_mcp {
            self.completion_broker.publish(AiToolExecutionOutcome {
                pending_invocation: None,
                audit_record: Some(audit.clone()),
                structured_content,
            })?;
        }
        Ok(audit)
    }

    pub async fn wait_for_mcp_completion(
        &self,
        store: &SqliteStore,
        invocation_id: &str,
        timeout: Duration,
    ) -> AppResult<Option<AiToolExecutionOutcome>> {
        let invocation_id = required_text("MCP 工具调用 ID", invocation_id)?;
        let wait = async {
            loop {
                let changed = self.completion_broker.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if let Some(outcome) = self.completion_broker.get(&invocation_id)? {
                    return Ok(Some(outcome));
                }
                if let Some(audit) = get_ai_tool_audit_by_invocation_id(store, &invocation_id)? {
                    return Ok(Some(AiToolExecutionOutcome {
                        pending_invocation: None,
                        audit_record: Some(audit),
                        structured_content: None,
                    }));
                }
                if !ai_tool_pending_exists(store, &invocation_id)? {
                    return Err(AppError::not_found(format!(
                        "MCP tool invocation not found: {invocation_id}"
                    )));
                }
                changed.as_mut().await;
            }
        };
        match tokio::time::timeout(timeout, wait).await {
            Ok(result) => result,
            Err(_) => Ok(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn audit_execution(
        &self,
        store: &SqliteStore,
        invocation_id: String,
        pending: AiToolPendingInvocation,
        arguments: &Value,
        approved: bool,
        secret_inputs: Option<AiToolSecretInputs>,
        audit_context_json: Option<String>,
    ) -> AppResult<(AiToolAuditRecord, Option<Value>)> {
        let execution = if approved {
            if pending.requires_secret_input
                && !secret_inputs_present_for_tool(&pending.tool_id, secret_inputs.as_ref())
            {
                Err(AppError::validation("确认该工具需要在本地输入认证信息"))
            } else {
                self.execute(store, &pending.tool_id, arguments, secret_inputs.as_ref())
            }
        } else {
            self.cleanup_rejected_prepared_secret(&pending.tool_id, arguments);
            Ok(AiToolExecutionResult {
                summary: "用户已拒绝执行。".to_string(),
                affected_domains: Vec::new(),
                structured_content: None,
            })
        };
        let completed_at_ms = now_ms();
        let (status, result_summary, error, affected_domains, structured_content) = match execution
        {
            Ok(result) => (
                if approved {
                    AiToolInvocationStatus::Succeeded
                } else {
                    AiToolInvocationStatus::Rejected
                },
                Some(result.summary),
                None,
                result.affected_domains,
                result.structured_content,
            ),
            Err(error) => (
                AiToolInvocationStatus::Failed,
                None,
                Some(error.to_string()),
                affected_domains_for_tool(&pending.tool_id),
                None,
            ),
        };
        let audit = AiToolAuditRecord {
            id: Uuid::new_v4().to_string(),
            invocation_id,
            tool_id: pending.tool_id,
            tool_title: pending.tool_title,
            risk_level: pending.risk_level,
            arguments_summary: pending.arguments_summary,
            risk_summary: pending.risk_summary,
            status,
            result_summary,
            error,
            audit_context_json,
            affected_domains,
            created_at_ms: pending.created_at_ms,
            completed_at_ms,
        };
        insert_ai_tool_audit(store, &audit)?;
        Ok((audit, structured_content))
    }

    pub fn list_pending(&self, store: &SqliteStore) -> AppResult<Vec<AiToolPendingInvocation>> {
        list_ai_tool_pending(store)
    }

    pub fn list_audit(
        &self,
        store: &SqliteStore,
        limit: Option<usize>,
    ) -> AppResult<Vec<AiToolAuditRecord>> {
        list_ai_tool_audits(store, limit.unwrap_or(100))
    }

    pub fn list_audit_with_request(
        &self,
        store: &SqliteStore,
        request: Option<AiToolAuditListRequest>,
    ) -> AppResult<Vec<AiToolAuditRecord>> {
        self.list_audit(store, request.and_then(|value| value.limit))
    }

    fn execute(
        &self,
        store: &SqliteStore,
        tool_id: &str,
        arguments: &Value,
        secret_inputs: Option<&AiToolSecretInputs>,
    ) -> AppResult<AiToolExecutionResult> {
        match tool_id {
            "terminal.write" => {
                let runtime_session_id = string_arg(arguments, "runtime_session_id")?;
                let data = string_arg_preserve(arguments, "data")?;
                let cursor = self.writer.terminal_output_cursor(&runtime_session_id)?;
                self.writer.write_terminal(&runtime_session_id, &data)?;
                let snapshot =
                    self.writer
                        .read_terminal_output_snapshot(&runtime_session_id, cursor, 4000)?;
                let readable_output =
                    terminal_output_for_response(&data, snapshot.output.as_deref(), 4000);
                Ok(structured_execution_result(
                    terminal_write_result_summary(&data, snapshot.output.as_deref()),
                    ["terminal", "history"],
                    json!({
                        "runtime_session_id": runtime_session_id,
                        "output": readable_output,
                        "cursor": snapshot.cursor,
                        "truncated": snapshot.truncated
                    }),
                ))
            }
            "terminal.list" => {
                let saved_session_id = optional_string_arg(arguments, "saved_session_id");
                let ssh_only = arguments
                    .get("ssh_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let terminals = self
                    .writer
                    .list_terminals()?
                    .into_iter()
                    .filter(|terminal| {
                        saved_session_id
                            .as_deref()
                            .is_none_or(|id| terminal.saved_session_id.as_deref() == Some(id))
                            && (!ssh_only
                                || matches!(
                                    terminal.kind,
                                    RuntimeSessionKind::Ssh | RuntimeSessionKind::SshContainer
                                ))
                    })
                    .collect::<Vec<_>>();
                let active_id = self
                    .active_terminal
                    .lock()
                    .map_err(|_| AppError::ai("活动终端上下文锁已损坏"))?
                    .as_ref()
                    .filter(|id| {
                        terminals.iter().any(|terminal| {
                            terminal.runtime_session_id == **id
                                && matches!(
                                    terminal.kind,
                                    RuntimeSessionKind::Ssh | RuntimeSessionKind::SshContainer
                                )
                        })
                    })
                    .cloned();
                Ok(structured_execution_result(
                    format!("终端运行态已读取：{} 个。", terminals.len()),
                    ["terminal"],
                    json!({ "active_runtime_session_id": active_id, "terminals": terminals }),
                ))
            }
            "terminal.read" => {
                let runtime_session_id = string_arg(arguments, "runtime_session_id")?;
                let max_chars = terminal_read_budget(arguments);
                let cursor = optional_int_arg::<usize>(arguments, "cursor");
                let snapshot = self.writer.read_terminal_output_snapshot(
                    &runtime_session_id,
                    cursor,
                    max_chars,
                )?;
                let output = snapshot
                    .output
                    .map(|value| terminal_read_output_for_response(&value, max_chars))
                    .unwrap_or_default();
                let summary = if output.is_empty() {
                    "终端输出：未读取到内容。".to_string()
                } else {
                    format!("终端输出：\n{output}")
                };
                Ok(structured_execution_result(
                    summary,
                    ["terminal"],
                    json!({
                        "runtime_session_id": runtime_session_id,
                        "output": output,
                        "cursor": snapshot.cursor,
                        "truncated": snapshot.truncated,
                        "effective_max_chars": max_chars
                    }),
                ))
            }
            "terminal.open" | "terminal.close" => {
                self.emit_frontend_action(tool_id, arguments, affected_domains_for_tool(tool_id))
            }
            "sessions.list" => {
                let sessions = list_sessions(store)?;
                let query =
                    optional_string_arg(arguments, "query").map(|value| value.to_ascii_lowercase());
                let session_type = optional_string_arg(arguments, "session_type");
                let sanitized_sessions = sessions
                    .sessions
                    .iter()
                    .filter(|session| {
                        query.as_deref().is_none_or(|query| {
                            session.name.to_ascii_lowercase().contains(query)
                                || session.host.to_ascii_lowercase().contains(query)
                                || session.username.to_ascii_lowercase().contains(query)
                        }) && session_type
                            .as_deref()
                            .is_none_or(|st| session.session_type.as_str() == st)
                    })
                    .map(sanitized_session_value)
                    .collect::<Vec<_>>();
                Ok(structured_execution_result(
                    format!(
                        "会话树已读取：{} 个分组，{} 个会话。",
                        sessions.groups.len(),
                        sessions.sessions.len()
                    ),
                    ["sessions"],
                    json!({ "groups": sessions.groups, "sessions": sanitized_sessions }),
                ))
            }
            "sessions.save" => {
                let draft = object_arg::<SavedSessionDraft>(arguments, "draft")?;
                let session =
                    self.save_session_with_confirmed_password(store, draft, secret_inputs)?;
                Ok(structured_execution_result(
                    format!("会话已保存：{}。", session.name),
                    ["sessions"],
                    json!({ "session": sanitized_session_value(&session) }),
                ))
            }
            "transfer.list" => {
                let saved_session_id = optional_string_arg(arguments, "saved_session_id");
                let limit = optional_int_arg::<u32>(arguments, "limit").unwrap_or(200);
                let tasks = list_transfer_tasks(store, saved_session_id.as_deref(), limit)?;
                let sanitized_tasks = tasks
                    .iter()
                    .map(sanitized_transfer_task_value)
                    .collect::<Vec<_>>();
                Ok(structured_execution_result(
                    format!("传输任务已读取：{} 个。", tasks.len()),
                    ["transfer"],
                    json!({ "tasks": sanitized_tasks }),
                ))
            }
            "ssh.execute" => {
                let saved_session_id = string_arg(arguments, "saved_session_id")?;
                let script = string_arg_preserve(arguments, "script")?;
                let session = get_session(store, &saved_session_id)?;
                if session.session_type != SessionType::Ssh {
                    return Err(AppError::validation("ssh.execute 只支持 SSH 连接"));
                }
                let all_sessions = list_sessions(store)?.sessions;
                let output = block_on_tool(self.ssh_command_service()?.execute_headless(
                    &session,
                    &all_sessions,
                    script,
                    &self.credential_service()?,
                ))?;
                Ok(structured_execution_result(
                    format!(
                        "SSH 命令执行完成：exit_code={}，耗时 {} ms。",
                        output
                            .exit_code
                            .map(|value| value.to_string())
                            .unwrap_or_else(|| "-".to_string()),
                        output.duration_ms
                    ),
                    ["terminal", "history"],
                    json!({
                        "saved_session_id": saved_session_id,
                        "stdout": redact_sensitive(&output.stdout),
                        "stderr": redact_sensitive(&output.stderr),
                        "exit_code": output.exit_code,
                        "success": output.success,
                        "stdout_truncated": output.stdout_truncated,
                        "stderr_truncated": output.stderr_truncated,
                        "duration_ms": output.duration_ms
                    }),
                ))
            }
            "ssh.upload" | "sftp.upload" | "ftp.upload" => self.enqueue_saved_connection_transfer(
                store,
                tool_id,
                arguments,
                TransferDirection::Upload,
            ),
            "ssh.download" | "sftp.download" | "ftp.download" => self
                .enqueue_saved_connection_transfer(
                    store,
                    tool_id,
                    arguments,
                    TransferDirection::Download,
                ),
            _ => Err(AppError::validation(format!("不支持的 AI 工具: {tool_id}"))),
        }
    }

    fn prepare_arguments_for_tool(
        &self,
        store: &SqliteStore,
        tool_id: &str,
        arguments: Value,
        requested_by_mcp: bool,
    ) -> AppResult<Value> {
        let arguments = normalized_arguments(arguments);
        if tool_id == "sessions.save" {
            return self.prepare_session_save_arguments(store, arguments, requested_by_mcp);
        }
        Ok(arguments)
    }

    fn prepare_session_save_arguments(
        &self,
        store: &SqliteStore,
        mut arguments: Value,
        requested_by_mcp: bool,
    ) -> AppResult<Value> {
        let Some(root) = arguments.as_object_mut() else {
            return Ok(arguments);
        };
        let top_url = take_nonempty_string(root, "url");
        let top_username = take_nonempty_string(root, "username")
            .or_else(|| take_nonempty_string(root, "account"));
        let top_password = take_nonempty_string(root, "password");
        let top_group_name = take_nonempty_string(root, "group_name");
        let reuse_auth_from_session_id = take_nonempty_string(root, "reuse_auth_from_session_id");
        let Some(draft_object) = root.get_mut("draft").and_then(Value::as_object_mut) else {
            return Ok(arguments);
        };

        let mut auth_reuse_source = None;
        if let Some(source_session_id) = reuse_auth_from_session_id {
            let source = get_session(store, &source_session_id)?;
            auth_reuse_source = Some((
                source.id.clone(),
                source.name.clone(),
                source.host.clone(),
                source.port,
            ));
            draft_object.insert(
                "auth_mode".to_string(),
                Value::String(source.auth_mode.as_str().to_string()),
            );
            match source.credential_ref {
                Some(credential_ref) => {
                    draft_object
                        .insert("credential_ref".to_string(), Value::String(credential_ref));
                }
                None => {
                    draft_object.remove("credential_ref");
                }
            }
            if source.auth_mode == AuthMode::Key && !draft_object.contains_key("ssh_options") {
                if let Some(options) = source.ssh_options {
                    draft_object.insert(
                        "ssh_options".to_string(),
                        json!({
                            "connect_timeout_ms": options.connect_timeout_ms,
                            "keepalive_interval_ms": options.keepalive_interval_ms,
                            "proxy_command": null,
                            "identity_file": options.identity_file,
                            "jump_hosts": [],
                            "tunnels": [],
                            "container": null
                        }),
                    );
                }
            }
        }

        let draft_url = take_nonempty_string(draft_object, "url").or(top_url);
        let explicit_password = take_nonempty_string(draft_object, "password").or(top_password);
        let parsed_url = draft_url.as_deref().map(parse_session_url).transpose()?;
        let mut password = explicit_password.or_else(|| {
            parsed_url
                .as_ref()
                .and_then(|url| url.password.clone())
                .filter(|value| !value.trim().is_empty())
        });

        if let Some(url) = parsed_url.as_ref() {
            set_missing_string(draft_object, "type", url.session_type);
            set_missing_string(draft_object, "host", &url.host);
            draft_object
                .entry("port".to_string())
                .or_insert_with(|| Value::from(url.port));
            set_missing_string(draft_object, "username", &url.username);
            set_missing_string(draft_object, "name", &url.host);
        }
        if let Some(username) = top_username {
            set_missing_string(draft_object, "username", &username);
        }
        if password.is_none() && !requested_by_mcp {
            password = recover_password_misplaced_in_name(draft_object);
        }
        let group_name = take_nonempty_string(draft_object, "group_name").or(top_group_name);
        if nonempty_str_field(draft_object, "group_id").is_none() {
            if let Some(group_name) = group_name {
                if let Some(group_id) = resolve_session_group_id_by_name(store, &group_name)? {
                    draft_object.insert("group_id".to_string(), Value::String(group_id));
                }
            }
        }
        if password.is_some() {
            set_missing_string(draft_object, "auth_mode", "password");
        }
        set_missing_string(draft_object, "host", "localhost");
        set_missing_string(draft_object, "username", "");
        set_missing_string(draft_object, "auth_mode", "none");
        draft_object
            .entry("port".to_string())
            .or_insert_with(|| Value::from(22));
        draft_object
            .entry("tags".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        draft_object
            .entry("sort_order".to_string())
            .or_insert_with(|| Value::from(0));
        if draft_object.get("type").and_then(Value::as_str) == Some("rdp") {
            draft_object
                .entry("rdp_options".to_string())
                .or_insert_with(|| {
                    json!({
                        "domain": null,
                        "width": 1280,
                        "height": 720,
                        "color_depth": 32,
                        "redirect_clipboard": true,
                        "fullscreen": false
                    })
                });
        }

        let draft =
            serde_json::from_value::<SavedSessionDraft>(Value::Object(draft_object.clone()))
                .map_err(|error| AppError::validation(format!("工具参数 draft 无效: {error}")))?;
        if let Some(password) = password {
            let credential_ref = self
                .save_session_password_credential(&draft, password)?
                .credential_ref;
            draft_object.insert(
                "_ai_created_credential_ref".to_string(),
                Value::String(credential_ref.clone()),
            );
            draft_object.insert("credential_ref".to_string(), Value::String(credential_ref));
        }
        if let Some((source_id, source_name, source_host, source_port)) = auth_reuse_source {
            let target_host = draft.host.trim().to_string();
            let target_port = draft.port;
            let cross_host = !source_host.trim().eq_ignore_ascii_case(&target_host)
                || source_port != target_port;
            root.insert(
                AUTH_REUSE_MARKER_KEY.to_string(),
                json!({
                    "source_session_id": source_id,
                    "source_name": source_name,
                    "source_host": source_host,
                    "source_port": source_port,
                    "target_host": target_host,
                    "target_port": target_port,
                    "cross_host": cross_host,
                }),
            );
        }
        Ok(arguments)
    }

    fn cleanup_rejected_prepared_secret(&self, tool_id: &str, arguments: &Value) {
        if tool_id != "sessions.save" {
            return;
        }
        let Some(credential_id) = arguments
            .get("draft")
            .and_then(Value::as_object)
            .and_then(|draft| draft.get("_ai_created_credential_ref"))
            .and_then(Value::as_str)
            .and_then(credential_id_from_ref)
        else {
            return;
        };
        if let Some(service) = self.credential_service.as_ref() {
            let _ = service.delete_credential(&credential_id);
        }
    }

    fn save_session_password_credential(
        &self,
        draft: &SavedSessionDraft,
        password: String,
    ) -> AppResult<CredentialRecord> {
        if draft.auth_mode != AuthMode::Password {
            return Err(AppError::validation(
                "AI 提供的会话密码只支持 SSH/RDP 密码认证",
            ));
        }
        let kind = match draft.session_type {
            SessionType::Ssh | SessionType::Sftp | SessionType::Ftp => CredentialKind::SshPassword,
            SessionType::Rdp => CredentialKind::RdpPassword,
            SessionType::Local => return Err(AppError::validation("本机会话不支持保存密码")),
        };
        // Existing connections may share an older credential through explicit auth reuse.
        let credential_id = format!("ai-session-{}-password", Uuid::new_v4());
        self.credential_service()?.save_credential(CredentialDraft {
            id: Some(credential_id),
            name: format!("{} 密码", draft.name),
            kind,
            secret: password,
        })
    }

    fn save_session_with_confirmed_password(
        &self,
        store: &SqliteStore,
        mut draft: SavedSessionDraft,
        secret_inputs: Option<&AiToolSecretInputs>,
    ) -> AppResult<SavedSession> {
        if draft.auth_mode != AuthMode::Password || draft.credential_ref.is_some() {
            return save_session(store, draft);
        }
        let password = secret_inputs_password(secret_inputs)
            .ok_or_else(|| AppError::validation("保存密码连接需要在 zTerm 本地输入密码"))?;
        let credential = self.save_session_password_credential(&draft, password)?;
        draft.credential_ref = Some(credential.credential_ref);
        let result = save_session(store, draft);
        if let Err(save_error) = &result {
            self.credential_service()?
                .delete_credential(&credential.id)
                .map_err(|cleanup_error| {
                    AppError::credential(format!("{save_error}。新建凭据清理失败：{cleanup_error}"))
                })?;
        }
        result
    }

    fn emit_frontend_action(
        &self,
        action: &str,
        arguments: &Value,
        affected_domains: Vec<String>,
    ) -> AppResult<AiToolExecutionResult> {
        self.writer.emit_tool_action(AiToolFrontendActionEvent {
            action: action.to_string(),
            arguments: arguments.clone(),
            affected_domains: affected_domains.clone(),
        })?;
        Ok(AiToolExecutionResult {
            summary: format!("已分发前端动作：{action}。"),
            affected_domains,
            structured_content: None,
        })
    }

    fn credential_service(&self) -> AppResult<CredentialService> {
        self.credential_service
            .clone()
            .ok_or_else(|| AppError::ai("AI 工具执行器未装配凭据服务"))
    }

    fn transfer_queue(&self) -> AppResult<TransferQueue> {
        self.transfer_queue
            .clone()
            .ok_or_else(|| AppError::ai("AI 工具执行器未装配传输队列服务"))
    }

    fn sftp_service(&self) -> AppResult<SftpService> {
        self.sftp_service
            .clone()
            .ok_or_else(|| AppError::ai("AI 工具执行器未装配 SFTP 服务"))
    }

    fn ssh_command_service(&self) -> AppResult<SshCommandService> {
        self.ssh_command_service
            .clone()
            .ok_or_else(|| AppError::ai("AI 工具执行器未装配 SSH 命令服务"))
    }

    fn enqueue_saved_connection_transfer(
        &self,
        store: &SqliteStore,
        tool_id: &str,
        arguments: &Value,
        direction: TransferDirection,
    ) -> AppResult<AiToolExecutionResult> {
        let saved_session_id = string_arg(arguments, "saved_session_id")?;
        let local_path = string_arg(arguments, "local_path")?;
        let remote_path = string_arg(arguments, "remote_path")?;
        let kind = optional_transfer_kind_arg(arguments)?;
        let conflict_policy = optional_transfer_conflict_policy_arg(arguments)?
            .unwrap_or(TransferConflictPolicy::Overwrite);
        let session = get_session(store, &saved_session_id)?;
        validate_transfer_tool_session(tool_id, session.session_type)?;
        let protocol_label = session_protocol_label(session.session_type);
        let all_sessions = list_sessions(store)?.sessions;
        let total_bytes = if direction == TransferDirection::Upload {
            block_on_tool(local_path_total_bytes(&local_path))?
        } else {
            0
        };
        let (source_endpoint, destination_endpoint) = TransferEndpoint::pair_for_direction(
            direction,
            &saved_session_id,
            &local_path,
            &remote_path,
        );
        let queue = self.transfer_queue()?;
        let task = queue.enqueue_with_endpoints(
            &saved_session_id,
            direction,
            &local_path,
            &remote_path,
            kind,
            conflict_policy,
            total_bytes,
            TransferTaskOrigin::FileTransfer,
            &source_endpoint,
            &destination_endpoint,
        )?;
        let (source_session, destination_session) = match direction {
            TransferDirection::Upload => (None, Some(session)),
            TransferDirection::Download => (Some(session), None),
        };
        let credentials = self.credential_service()?;
        spawn_endpoint_transfer(
            self.writer.app_handle(),
            self.sftp_service()?,
            queue,
            source_session,
            destination_session,
            all_sessions,
            credentials.clone(),
            None,
            credentials,
            task.clone(),
        )
        .map_err(|error| AppError::ai(error.to_string()))?;
        Ok(structured_execution_result(
            format!("{} 文件传输已入队：{}。", protocol_label, task.id),
            ["files", "transfer"],
            json!({ "task": task }),
        ))
    }
}

fn resolve_session_group_id_by_name(
    store: &SqliteStore,
    group_name: &str,
) -> AppResult<Option<String>> {
    let group_name = required_text("分组名称", group_name)?;
    let sessions = list_sessions(store)?;
    sessions
        .groups
        .iter()
        .find(|group| group.name.trim() == group_name)
        .or_else(|| {
            sessions
                .groups
                .iter()
                .find(|group| group.name.trim().eq_ignore_ascii_case(&group_name))
        })
        .map(|group| Some(group.id.clone()))
        .ok_or_else(|| {
            AppError::validation(format!(
                "未找到会话分组：{group_name}，请先创建分组或提供 group_id"
            ))
        })
}

fn block_on_tool<T>(future: impl std::future::Future<Output = AppResult<T>>) -> AppResult<T> {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => tokio::task::block_in_place(|| handle.block_on(future)),
        Err(_) => tokio::runtime::Runtime::new()
            .map_err(|error| AppError::ai(error.to_string()))?
            .block_on(future),
    }
}

fn structured_execution_result(
    summary: impl Into<String>,
    affected_domains: impl IntoIterator<Item = impl AsRef<str>>,
    structured_content: Value,
) -> AiToolExecutionResult {
    AiToolExecutionResult {
        summary: summary.into(),
        affected_domains: affected_domains
            .into_iter()
            .map(|value| value.as_ref().to_string())
            .collect(),
        structured_content: Some(structured_content),
    }
}

#[cfg(test)]
mod output_snapshot_tests {
    use super::*;

    fn test_runtime_writer() -> (Arc<TerminalManager>, RuntimeAiToolWriter) {
        let manager = Arc::new(TerminalManager::default());
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        let writer =
            RuntimeAiToolWriter::new(manager.clone(), Arc::new(CommandHistoryService::new(store)));
        (manager, writer)
    }

    #[test]
    fn terminal_read_budget_is_bounded_and_preserves_unicode_snapshot() {
        assert_eq!(terminal_read_budget(&json!({})), 4000);
        let (manager, writer) = test_runtime_writer();
        manager.record_output("test", &"中".repeat(24_000)).unwrap();
        for (requested, expected) in [
            (1, 1),
            (4000, 4000),
            (5000, 5000),
            (24_000, 24_000),
            (100_000, 24_000),
            (u64::MAX, 24_000),
        ] {
            let budget = terminal_read_budget(&json!({"max_chars": requested}));
            assert_eq!(budget, expected);
            let snapshot = writer
                .read_terminal_output_snapshot("test", Some(0), budget)
                .unwrap();
            assert_eq!(snapshot.output.unwrap().chars().count(), expected);
            assert_eq!(snapshot.cursor, Some(72_000));
            assert_eq!(snapshot.truncated, expected < 24_000);
        }
    }

    #[test]
    fn terminal_read_accepts_large_budgets_but_rejects_invalid_types() {
        for budget in [1, 4000, 5000, 24_000, 100_000, u64::MAX] {
            assert!(
                validate_arguments(
                    "terminal.read",
                    &json!({ "runtime_session_id": "test", "max_chars": budget })
                )
                .is_ok(),
                "budget {budget}"
            );
        }
        for budget in [json!(0), json!(-1), json!(1.5), json!("5000"), Value::Null] {
            assert!(
                validate_arguments(
                    "terminal.read",
                    &json!({ "runtime_session_id": "test", "max_chars": budget })
                )
                .is_err(),
                "invalid budget {budget}"
            );
        }
    }

    #[test]
    fn runtime_writer_preserves_cursor_and_reports_lost_history() {
        let (manager, writer) = test_runtime_writer();
        manager.record_output("test", &"x".repeat(30_000)).unwrap();
        let snapshot = writer
            .read_terminal_output_snapshot("test", Some(0), 4000)
            .unwrap();
        assert_eq!(snapshot.cursor, Some(30_000));
        assert!(snapshot.truncated);
        assert_eq!(snapshot.output.unwrap().len(), 4000);
        manager.record_output("test", "新输出").unwrap();
        let next = writer
            .read_terminal_output_snapshot("test", snapshot.cursor, 4000)
            .unwrap();
        assert_eq!(next.cursor, Some(30_009));
        assert_eq!(next.output.as_deref(), Some("新输出"));
        assert!(!next.truncated);
    }
}

#[cfg(test)]
mod approval_regression_tests {
    use super::*;
    use crate::models::ai::RiskLevel;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };

    #[derive(Default)]
    struct CountingWriter(AtomicUsize);
    impl AiToolCommandWriter for CountingWriter {
        fn write_terminal(&self, _: &str, _: &str) -> AppResult<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
    fn request(script: &str) -> AiToolPrepareRequest {
        AiToolPrepareRequest {
            tool_id: "terminal.write".into(),
            arguments: json!({ "runtime_session_id": "test", "data": script }),
            reason: None,
            requested_by: Some("mcp".into()),
            run_id: None,
            step_id: None,
        }
    }
    fn confirmation(id: &str, approved: bool) -> AiToolConfirmRequest {
        AiToolConfirmRequest {
            invocation_id: id.into(),
            approved,
            audit_context_json: None,
            secret_inputs: None,
        }
    }

    #[test]
    fn approval_modes_enforce_actual_command_risk_and_full_access_delegates_all_risks() {
        let store = SqliteStore::open_in_memory().unwrap();
        let writer = Arc::new(CountingWriter::default());
        let service = AiToolService::with_writer(writer.clone());
        for (script, needs_confirmation) in [
            ("pwd", false),
            ("grep 'reboot|rm -rf /' /var/log/audit.log", false),
            ("systemctl stop nginx", true),
            ("rm -rf /", true),
        ] {
            let every = service
                .execute_if_allowed(&store, request(script), AiApprovalMode::RequestApproval)
                .unwrap();
            assert!(every.pending_invocation.is_some(), "{script}");
            let safe = service
                .execute_if_allowed(&store, request(script), AiApprovalMode::Safe)
                .unwrap();
            assert_eq!(
                safe.pending_invocation.is_some(),
                needs_confirmation,
                "{script}"
            );
            let full = service
                .execute_if_allowed(&store, request(script), AiApprovalMode::FullAccess)
                .unwrap();
            assert!(full.pending_invocation.is_none(), "{script}");
            assert_eq!(
                full.audit_record.unwrap().status,
                AiToolInvocationStatus::Succeeded
            );
        }
        assert_eq!(writer.0.load(Ordering::SeqCst), 6);
        for tool in ["sftp.upload", "sftp.download"] {
            let definition = tool_definition(tool).unwrap();
            assert!(!requires_confirmation(
                AiApprovalMode::Safe,
                definition.risk_level
            ));
        }
        assert!(requires_confirmation(AiApprovalMode::Safe, RiskLevel::High));
        let (secret, _) = service.build_pending(&store, AiToolPrepareRequest {
            tool_id: "sessions.save".into(),
            arguments: json!({"draft": {"name":"Local auth", "type":"ssh", "host":"example.test", "username":"ops", "auth_mode":"password"}}),
            reason: None, requested_by: Some("mcp".into()), run_id: None, step_id: None,
        }, AiApprovalMode::FullAccess).unwrap();
        assert!(secret.requires_secret_input && secret.requires_confirmation);
    }

    struct BlockingWriter {
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
        writes: AtomicUsize,
    }
    impl AiToolCommandWriter for BlockingWriter {
        fn write_terminal(&self, _: &str, _: &str) -> AppResult<()> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            self.entered.send(()).unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            Ok(())
        }
    }

    #[test]
    fn concurrent_confirmation_does_not_replay_or_block_unrelated_rejection() {
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let writer = Arc::new(BlockingWriter {
            entered: entered_tx,
            release: Mutex::new(release_rx),
            writes: AtomicUsize::new(0),
        });
        let service = AiToolService::with_writer(writer.clone());
        let first = service.prepare(&store, request("reboot")).unwrap();
        let other = service
            .prepare(&store, request("systemctl stop nginx"))
            .unwrap();
        let worker_service = service.clone();
        let worker_store = store.clone();
        let id = first.id.clone();
        let worker = std::thread::spawn(move || {
            worker_service.confirm(&worker_store, confirmation(&id, true))
        });
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let duplicate = service.confirm(&store, confirmation(&first.id, true));
        let rejected = service.confirm(&store, confirmation(&other.id, false));
        release_tx.send(()).unwrap();
        let completed = worker.join().unwrap().unwrap();
        assert!(duplicate.is_err());
        assert_eq!(rejected.unwrap().status, AiToolInvocationStatus::Rejected);
        assert_eq!(
            service
                .confirm(&store, confirmation(&first.id, true))
                .unwrap()
                .id,
            completed.id
        );
        assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
        assert!(service.list_pending(&store).unwrap().is_empty());
        assert_eq!(service.list_audit(&store, None).unwrap().len(), 2);
        // Simulate audit committed but pending cleanup interrupted.
        upsert_ai_tool_pending(&store, &first, &request("reboot").arguments).unwrap();
        assert_eq!(
            service
                .confirm(&store, confirmation(&first.id, true))
                .unwrap()
                .id,
            completed.id
        );
        assert!(service.list_pending(&store).unwrap().is_empty());
        assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn completed_audit_recovery_cleans_pending_and_wakes_original_mcp_waiter() {
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        let service = AiToolService::with_writer(Arc::new(CountingWriter::default()));
        let pending = service.prepare(&store, request("reboot")).unwrap();
        let waiter_service = service.clone();
        let waiter_store = store.clone();
        let id = pending.id.clone();
        let waiter = tokio::spawn(async move {
            waiter_service
                .wait_for_mcp_completion(&waiter_store, &id, Duration::from_secs(10))
                .await
        });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());
        // Emulate a committed audit followed by an interrupted pending cleanup.
        let (audit, _) = service
            .audit_execution(
                &store,
                pending.id.clone(),
                pending.clone(),
                &request("reboot").arguments,
                false,
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            service
                .confirm(&store, confirmation(&pending.id, false))
                .unwrap()
                .id,
            audit.id
        );
        let outcome = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(outcome.audit_record.unwrap().id, audit.id);
        assert!(service.list_pending(&store).unwrap().is_empty());
    }
}
