// Author: Liz
use std::path::Path;

use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};

use crate::{
    error::{AppError, AppResult},
    models::{
        ai::{AiApprovalMode, AiToolDefinition, AiToolSecretInputs, RiskLevel},
        session::{AuthMode, SavedSession, SavedSessionDraft, SessionType},
        sftp::{TransferConflictPolicy, TransferKind, TransferTask},
        terminal::{RuntimeSessionInfo, RuntimeSessionKind},
    },
    security::redaction::redact_sensitive,
};

pub(crate) const TERMINAL_READ_DEFAULT_CHARS: usize = 4000;
pub(crate) const TERMINAL_READ_MAX_CHARS: usize = 24_000;
pub(crate) const AUTH_REUSE_MARKER_KEY: &str = "_ai_auth_reuse";

#[derive(Debug, Clone)]
pub(crate) struct AssessedRisk {
    pub(crate) level: RiskLevel,
    pub(crate) summary: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedSessionUrl {
    pub(crate) session_type: &'static str,
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) username: String,
    pub(crate) password: Option<String>,
}

pub(crate) fn terminal_read_budget(arguments: &Value) -> usize {
    arguments
        .get("max_chars")
        .and_then(Value::as_u64)
        .unwrap_or(TERMINAL_READ_DEFAULT_CHARS as u64)
        .clamp(1, TERMINAL_READ_MAX_CHARS as u64) as usize
}

pub(crate) fn ensure_visible_ssh_runtime_info(runtime: &RuntimeSessionInfo) -> AppResult<()> {
    if !matches!(
        runtime.kind,
        RuntimeSessionKind::Ssh | RuntimeSessionKind::SshContainer
    ) {
        return Err(AppError::validation(
            "zTerm 侧栏只允许操作可见的 SSH 服务器终端",
        ));
    }
    Ok(())
}

pub(crate) fn validate_arguments(tool_id: &str, arguments: &Value) -> AppResult<()> {
    match tool_id {
        "terminal.write" => {
            let _ = string_arg(arguments, "runtime_session_id")?;
            let _ = string_arg_preserve(arguments, "data")?;
        }
        "terminal.read" => {
            let _ = string_arg(arguments, "runtime_session_id")?;
            if arguments
                .get("max_chars")
                .is_some_and(|value| value.as_u64().is_none_or(|budget| budget == 0))
            {
                return Err(AppError::validation(
                    "max_chars 必须是正整数；可省略以使用默认值",
                ));
            }
        }
        "terminal.open" => {
            let _ = string_arg(arguments, "saved_session_id")?;
        }
        "terminal.close" => {
            let _ = string_arg(arguments, "runtime_session_id")?;
        }
        "ssh.execute" => {
            let _ = string_arg(arguments, "saved_session_id")?;
            if string_arg_preserve(arguments, "script")?.chars().count() > 16_384 {
                return Err(AppError::validation("SSH script 不能超过 16384 个字符"));
            }
        }
        "sessions.save" => {
            let _ = object_arg::<SavedSessionDraft>(arguments, "draft")?;
        }
        "transfer.list" => {
            if optional_int_arg::<u32>(arguments, "limit").is_some_and(|value| value > 1000) {
                return Err(AppError::validation("传输任务 limit 不能超过 1000"));
            }
        }
        "ssh.upload" | "ssh.download" | "sftp.upload" | "sftp.download" | "ftp.upload"
        | "ftp.download" => {
            let _ = string_arg(arguments, "saved_session_id")?;
            if !Path::new(&string_arg(arguments, "local_path")?).is_absolute() {
                return Err(AppError::validation("local_path 必须是绝对路径"));
            }
            let _ = string_arg(arguments, "remote_path")?;
            let _ = optional_transfer_kind_arg(arguments)?;
            let _ = optional_transfer_conflict_policy_arg(arguments)?;
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn requires_session_password(tool_id: &str, arguments: &Value) -> AppResult<bool> {
    if tool_id != "sessions.save" {
        return Ok(false);
    }
    let draft = object_arg::<SavedSessionDraft>(arguments, "draft")?;
    let required = draft.auth_mode == AuthMode::Password && draft.credential_ref.is_none();
    if required && draft.session_type == SessionType::Local {
        return Err(AppError::validation("本机会话不支持保存密码"));
    }
    Ok(required)
}

pub(crate) fn secret_inputs_password(secret_inputs: Option<&AiToolSecretInputs>) -> Option<String> {
    secret_inputs?
        .password
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

pub(crate) fn secret_inputs_present_for_tool(
    tool_id: &str,
    secret_inputs: Option<&AiToolSecretInputs>,
) -> bool {
    tool_id == "sessions.save" && secret_inputs_password(secret_inputs).is_some()
}

pub(crate) fn assess_risk(tool: &AiToolDefinition, arguments: &Value) -> AssessedRisk {
    if tool.id == "sessions.save" {
        if let Some(reuse) = arguments.get(AUTH_REUSE_MARKER_KEY) {
            let get_str = |k, default| reuse.get(k).and_then(Value::as_str).unwrap_or(default);
            let get_port = |k| reuse.get(k).and_then(Value::as_u64).unwrap_or(22);
            let source_name = get_str("source_name", "已有连接");
            let source_host = get_str("source_host", "");
            let source_port = get_port("source_port");
            let target_host = get_str("target_host", "");
            let target_port = get_port("target_port");
            let cross_host = reuse
                .get("cross_host")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let summary = if cross_host {
                format!(
                    "跨主机复用连接「{source_name}」({source_host}:{source_port}) 的认证凭据到 {target_host}:{target_port}；请确认目标主机可信，避免凭据泄露。"
                )
            } else {
                format!(
                    "复用连接「{source_name}」({source_host}:{source_port}) 的认证凭据；请确认操作。"
                )
            };
            return AssessedRisk {
                level: RiskLevel::High,
                summary: Some(summary),
            };
        }
    }
    if tool.id == "terminal.write" || tool.id == "ssh.execute" {
        let key = if tool.id == "ssh.execute" {
            "script"
        } else {
            "data"
        };
        let command = arguments
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_matches(['\r', '\n']);
        let risk = crate::services::ai_risk::classify_command(command);
        return AssessedRisk {
            level: risk.risk_level,
            summary: Some(format!("{}；{}。", risk.reason, risk.expected_effect)),
        };
    }
    AssessedRisk {
        level: tool.risk_level,
        summary: None,
    }
}

pub(crate) fn requires_confirmation(approval_mode: AiApprovalMode, risk_level: RiskLevel) -> bool {
    match approval_mode {
        AiApprovalMode::RequestApproval => true,
        AiApprovalMode::Safe => matches!(risk_level, RiskLevel::High | RiskLevel::Critical),
        AiApprovalMode::FullAccess => false,
    }
}

pub(crate) fn target_summary(arguments: &Value) -> Option<String> {
    let object = arguments.as_object()?;
    let parts = ["pane_id", "runtime_session_id", "saved_session_id"]
        .into_iter()
        .filter_map(|key| {
            nonempty_str_field(object, key)
                .map(|value| format!("{key}={}", redact_sensitive(&truncate(value, 96))))
        })
        .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join(", "))
}

pub(crate) fn normalized_arguments(arguments: Value) -> Value {
    match arguments {
        Value::Object(_) => arguments,
        Value::Null => json!({}),
        other => json!({ "value": other }),
    }
}

pub(crate) fn parse_session_url(value: &str) -> AppResult<ParsedSessionUrl> {
    let url = url::Url::parse(value.trim())
        .map_err(|error| AppError::validation(format!("连接 URL 无效: {error}")))?;
    let session_type = match url.scheme().to_ascii_lowercase().as_str() {
        "ssh" => "ssh",
        "rdp" => "rdp",
        scheme => {
            return Err(AppError::validation(format!(
                "AI 创建连接暂只支持 ssh:// 或 rdp:// URL，当前为 {scheme}://"
            )));
        }
    };
    let host = url
        .host_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AppError::validation("连接 URL 缺少主机"))?
        .to_string();
    let default_port = if session_type == "rdp" { 3389 } else { 22 };
    Ok(ParsedSessionUrl {
        session_type,
        host,
        port: url.port().unwrap_or(default_port),
        username: url.username().trim().to_string(),
        password: url.password().map(ToOwned::to_owned),
    })
}

pub(crate) fn nonempty_str_field<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

pub(crate) fn take_nonempty_string(object: &mut Map<String, Value>, key: &str) -> Option<String> {
    match object.remove(key)? {
        Value::String(value) => {
            let value = value.trim().to_string();
            (!value.is_empty()).then_some(value)
        }
        other => {
            object.insert(key.to_string(), other);
            None
        }
    }
}

pub(crate) fn set_missing_string(object: &mut Map<String, Value>, key: &str, value: &str) {
    let trimmed = value.trim();
    if nonempty_str_field(object, key).is_none() && !trimmed.is_empty() {
        object.insert(key.to_string(), Value::String(trimmed.to_string()));
    }
}

pub(crate) fn recover_password_misplaced_in_name(
    draft_object: &mut Map<String, Value>,
) -> Option<String> {
    let session_type = draft_object.get("type").and_then(Value::as_str)?;
    if !matches!(session_type, "ssh" | "rdp") {
        return None;
    }
    let auth_mode = nonempty_str_field(draft_object, "auth_mode").unwrap_or_default();
    if (!auth_mode.is_empty() && auth_mode != "password")
        || nonempty_str_field(draft_object, "credential_ref").is_some()
    {
        return None;
    }

    let name = nonempty_str_field(draft_object, "name")?;
    let host = nonempty_str_field(draft_object, "host")?;
    let username = nonempty_str_field(draft_object, "username")?;
    if name == host
        || name.contains(host)
        || name.contains(username)
        || !looks_like_misplaced_secret(name)
    {
        return None;
    }

    let password = name.to_string();
    draft_object.insert("name".to_string(), Value::String(host.to_string()));
    Some(password)
}

fn looks_like_misplaced_secret(value: &str) -> bool {
    let value = value.trim();
    value.len() >= 8
        && !value.chars().any(char::is_whitespace)
        && value.chars().any(|ch| {
            matches!(
                ch,
                '@' | '!' | '#' | '$' | '%' | '^' | '&' | '*' | '+' | '='
            )
        })
}

pub(crate) fn credential_id_from_ref(credential_ref: &str) -> Option<String> {
    credential_ref
        .strip_prefix("credential:")
        .map(ToOwned::to_owned)
        .filter(|value| !value.trim().is_empty())
}

pub(crate) fn summarize_arguments(arguments: &Value) -> String {
    let Some(object) = arguments.as_object() else {
        return redact_sensitive(&arguments.to_string());
    };
    if object.is_empty() {
        return "无参数".to_string();
    }
    object
        .iter()
        .map(|(key, value)| format!("{key}={}", summarize_value(key, value)))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn reject_secret_argument_values(arguments: &Value) -> AppResult<()> {
    let mut path = Vec::new();
    if let Some(secret_path) = find_secret_argument_path(arguments, &mut path) {
        return Err(AppError::validation(format!(
            "工具参数包含敏感字段 {secret_path}；请由本地确认弹窗写入 OS keyring"
        )));
    }
    Ok(())
}

fn find_secret_argument_path(value: &Value, path: &mut Vec<String>) -> Option<String> {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                path.push(key.clone());
                if is_plain_secret_key(key) && secret_value_present(child) {
                    return Some(path.join("."));
                }
                if let Some(found) = find_secret_argument_path(child, path) {
                    return Some(found);
                }
                path.pop();
            }
            None
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                path.push(index.to_string());
                if let Some(found) = find_secret_argument_path(child, path) {
                    return Some(found);
                }
                path.pop();
            }
            None
        }
        _ => None,
    }
}

fn secret_value_present(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(value) => !value.trim().is_empty(),
        Value::Array(items) => items.iter().any(secret_value_present),
        Value::Object(object) => object.values().any(secret_value_present),
        Value::Bool(_) | Value::Number(_) => true,
    }
}

fn is_plain_secret_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase();
    if normalized.ends_with("_ref") || matches!(normalized.as_str(), "credential_ref" | "api_key_ref")
    {
        return false;
    }
    matches!(normalized.as_str(), "api_key" | "token")
        || normalized.ends_with("_token")
        || ["password", "passwd", "secret"]
            .iter()
            .any(|needle| normalized.contains(needle))
}

fn summarize_value(key: &str, value: &Value) -> String {
    if is_sensitive_key(key) {
        return "[已脱敏]".to_string();
    }
    match value {
        Value::String(value) => redact_sensitive(&truncate(value, 96)),
        Value::Number(_) | Value::Bool(_) | Value::Null => value.to_string(),
        Value::Array(value) => format!("[{} 项]", value.len()),
        Value::Object(value) => format!("{{{} 项}}", value.len()),
    }
}

pub(crate) fn string_arg(arguments: &Value, key: &str) -> AppResult<String> {
    optional_string_arg(arguments, key)
        .ok_or_else(|| AppError::validation(format!("缺少工具参数: {key}")))
}

pub(crate) fn string_arg_preserve(arguments: &Value, key: &str) -> AppResult<String> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| AppError::validation(format!("缺少工具参数: {key}")))
}

pub(crate) fn optional_string_arg(arguments: &Value, key: &str) -> Option<String> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

pub(crate) fn optional_int_arg<T: TryFrom<u64>>(arguments: &Value, key: &str) -> Option<T> {
    arguments
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|value| T::try_from(value).ok())
}

pub(crate) fn optional_transfer_kind_arg(arguments: &Value) -> AppResult<Option<TransferKind>> {
    optional_string_arg(arguments, "kind")
        .map(|value| {
            TransferKind::from_db(&value)
                .ok_or_else(|| AppError::validation("传输类型必须是 file 或 directory"))
        })
        .transpose()
}

pub(crate) fn optional_transfer_conflict_policy_arg(
    arguments: &Value,
) -> AppResult<Option<TransferConflictPolicy>> {
    optional_string_arg(arguments, "conflict_policy")
        .map(|value| {
            TransferConflictPolicy::from_db(&value)
                .ok_or_else(|| AppError::validation("冲突策略必须是 overwrite、skip 或 rename"))
        })
        .transpose()
}

pub(crate) fn validate_transfer_tool_session(
    tool_id: &str,
    session_type: SessionType,
) -> AppResult<()> {
    let valid = match tool_id {
        "ftp.upload" | "ftp.download" => session_type == SessionType::Ftp,
        "ssh.upload" | "ssh.download" => session_type == SessionType::Ssh,
        "sftp.upload" | "sftp.download" => {
            matches!(session_type, SessionType::Ssh | SessionType::Sftp)
        }
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(AppError::validation(format!(
            "工具 {tool_id} 与连接类型 {} 不匹配",
            session_type.as_str()
        )))
    }
}

pub(crate) fn session_protocol_label(session_type: SessionType) -> &'static str {
    match session_type {
        SessionType::Ftp => "FTP",
        SessionType::Sftp => "SFTP",
        SessionType::Ssh => "SSH/SFTP",
        SessionType::Local | SessionType::Rdp => "不支持的协议",
    }
}

pub(crate) fn object_arg<T: DeserializeOwned>(arguments: &Value, key: &str) -> AppResult<T> {
    let value = arguments
        .get(key)
        .cloned()
        .ok_or_else(|| AppError::validation(format!("缺少工具参数: {key}")))?;
    serde_json::from_value(value)
        .map_err(|error| AppError::validation(format!("工具参数 {key} 无效: {error}")))
}

pub(crate) fn affected_domains_for_tool(tool_id: &str) -> Vec<String> {
    let domains: &[&str] = match tool_id {
        "terminal.list" | "terminal.read" | "terminal.write" | "terminal.open"
        | "terminal.close" | "ssh.execute" => &["terminal"],
        "sessions.list" | "sessions.save" => &["sessions"],
        "ssh.upload" | "ssh.download" | "sftp.upload" | "sftp.download" | "ftp.upload"
        | "ftp.download" => &["files", "transfer"],
        "transfer.list" => &["transfer"],
        _ => &[],
    };
    domains.iter().map(|value| (*value).to_string()).collect()
}

pub(crate) fn normalize_optional(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn is_sensitive_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase();
    ["key", "token", "secret", "password", "passwd", "credential"]
        .iter()
        .any(|part| normalized.contains(part))
}

fn truncate(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        value.to_string()
    } else {
        format!("{}...", value.chars().take(max_chars).collect::<String>())
    }
}

pub(crate) fn terminal_write_result_summary(command: &str, output: Option<&str>) -> String {
    let readable_command = readable_terminal_command(command);
    let command = redact_sensitive(&truncate(&readable_command, 240));
    match output
        .and_then(|value| readable_terminal_output(value, &readable_command))
        .map(|value| redact_sensitive(&truncate(&value, 1600)))
    {
        Some(output) => format!("命令已写入活动终端。\n命令：{command}\n终端输出：\n{output}"),
        None => format!("命令已写入活动终端。\n命令：{command}\n终端输出：未读取到额外输出。"),
    }
}

pub(crate) fn terminal_output_for_response(
    command: &str,
    output: Option<&str>,
    max_chars: usize,
) -> String {
    output
        .and_then(|value| readable_terminal_output(value, &readable_terminal_command(command)))
        .map(|value| redact_sensitive(&truncate(&value, max_chars)))
        .unwrap_or_default()
}

pub(crate) fn terminal_read_output_for_response(output: &str, max_chars: usize) -> String {
    redact_sensitive(&truncate(&clean_terminal_lines(output), max_chars))
}

pub(crate) fn sanitized_session_value(session: &SavedSession) -> Value {
    json!({
        "id": session.id,
        "name": session.name,
        "type": session.session_type.as_str(),
        "group_id": session.group_id,
        "host": session.host,
        "port": session.port,
        "username": session.username,
        "auth_mode": session.auth_mode.as_str(),
        "has_saved_auth": session.credential_ref.is_some(),
        "description": session.description,
        "tags": session.tags,
        "sort_order": session.sort_order,
        "last_used_at_ms": session.last_used_at_ms
    })
}

pub(crate) fn sanitized_transfer_task_value(task: &TransferTask) -> Value {
    json!({
        "id": task.id,
        "saved_session_id": task.saved_session_id,
        "direction": task.direction,
        "local_path": task.local_path,
        "remote_path": task.remote_path,
        "kind": task.kind,
        "conflict_policy": task.conflict_policy,
        "total_bytes": task.total_bytes,
        "transferred_bytes": task.transferred_bytes,
        "status": task.status,
        "error_message": task.error_message.as_deref().map(redact_sensitive),
        "created_at_ms": task.created_at_ms,
        "updated_at_ms": task.updated_at_ms,
        "task_origin": task.task_origin,
        "source_endpoint": task.source_endpoint,
        "destination_endpoint": task.destination_endpoint
    })
}

fn clean_terminal_lines(input: &str) -> String {
    strip_terminal_controls(input)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

fn readable_terminal_command(command: &str) -> String {
    clean_terminal_lines(command)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn readable_terminal_output(output: &str, command: &str) -> Option<String> {
    let command_lines = command
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    let normalized = clean_terminal_lines(output);
    let text = normalized
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !command_lines.contains(line)
                && !looks_like_shell_prompt(line)
        })
        .collect::<Vec<_>>()
        .join("\n");
    (!text.trim().is_empty()).then_some(text)
}

fn looks_like_shell_prompt(line: &str) -> bool {
    let value = line.trim();
    ((value.ends_with('$') || value.ends_with('#')) && value.contains('@') && value.contains(':'))
        || (value.starts_with("PS ") && value.ends_with('>'))
        || (value.ends_with('>') && value.contains(":\\"))
}

fn consume_string_terminator(chars: &mut impl Iterator<Item = char>, allow_bel: bool) {
    let mut escaped = false;
    for next in chars {
        if escaped {
            if next == '\\' {
                break;
            }
            escaped = false;
        } else if next == '\u{1b}' {
            escaped = true;
        } else if allow_bel && next == '\u{7}' {
            break;
        }
    }
}

fn strip_terminal_controls(input: &str) -> String {
    let mut output = String::new();
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            match chars.next() {
                Some('[') => {
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => consume_string_terminator(&mut chars, true),
                Some('P' | '_' | '^' | 'X') => consume_string_terminator(&mut chars, false),
                Some('O') => {
                    chars.next();
                }
                Some(_) | None => {}
            }
            continue;
        }
        if !ch.is_control() || matches!(ch, '\r' | '\n' | '\t') {
            output.push(ch);
        }
    }
    output
}
