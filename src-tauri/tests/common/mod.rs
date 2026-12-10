// Author: Liz
#![allow(dead_code)]

use std::{
    io::Read,
    sync::{mpsc, Arc},
};

use russh::keys::{self, PublicKey};
use serde_json::{json, Value};
use zterm_lib::{
    models::{
        ai::{AiToolConfirmRequest, AiToolSecretInputs},
        history::{
            CommandHistoryDraft, HistoryScopeKind, HistorySearchOptions, SessionCommandGroupDraft,
        },
        session::{
            AuthMode, FtpOptions, LocalOptions, RdpOptions, SavedSession, SavedSessionDraft,
            SessionGroupDraft, SessionType, SshOptions,
        },
        terminal::{RuntimeSessionInfo, RuntimeSessionKind},
    },
    services::{
        credential_service::MemorySecretStore,
        mcp_service::{AgentMcpBinding, AgentMcpToolNaming, McpService},
    },
    storage::sqlite::SqliteStore,
};

pub fn open_memory_store() -> Arc<SqliteStore> {
    Arc::new(SqliteStore::open_in_memory().expect("sqlite store should open"))
}

pub fn session_draft(
    session_type: SessionType,
    name: &str,
    host: &str,
    port: u16,
    username: &str,
    auth_mode: AuthMode,
) -> SavedSessionDraft {
    SavedSessionDraft {
        id: None,
        name: name.to_string(),
        session_type,
        group_id: None,
        host: host.to_string(),
        port,
        username: username.to_string(),
        auth_mode,
        credential_ref: None,
        description: None,
        tags: Vec::new(),
        sort_order: 0,
        ssh_options: None,
        rdp_options: None,
        local_options: None,
        ftp_options: None,
    }
}

pub fn ssh_session_draft(
    id: Option<&str>,
    name: &str,
    host: &str,
    username: &str,
    auth_mode: AuthMode,
    credential_ref: Option<String>,
) -> SavedSessionDraft {
    SavedSessionDraft {
        id: id.map(str::to_string),
        credential_ref,
        ..session_draft(SessionType::Ssh, name, host, 22, username, auth_mode)
    }
}

pub fn local_session_draft(name: &str, local_options: Option<LocalOptions>) -> SavedSessionDraft {
    SavedSessionDraft {
        local_options,
        ..session_draft(SessionType::Local, name, "localhost", 1, "", AuthMode::None)
    }
}

pub fn rdp_session_draft(
    name: &str,
    host: &str,
    username: &str,
    rdp_options: Option<RdpOptions>,
) -> SavedSessionDraft {
    SavedSessionDraft {
        rdp_options,
        ..session_draft(
            SessionType::Rdp,
            name,
            host,
            3389,
            username,
            AuthMode::Password,
        )
    }
}

pub fn ftp_session_draft(
    name: &str,
    host: &str,
    username: &str,
    ftp_options: Option<FtpOptions>,
) -> SavedSessionDraft {
    SavedSessionDraft {
        ftp_options,
        ..session_draft(
            SessionType::Ftp,
            name,
            host,
            21,
            username,
            AuthMode::Password,
        )
    }
}

pub fn sftp_session_draft(name: &str, host: &str, username: &str) -> SavedSessionDraft {
    session_draft(
        SessionType::Sftp,
        name,
        host,
        22,
        username,
        AuthMode::Password,
    )
}

pub fn group_draft(id: Option<&str>, name: &str) -> SessionGroupDraft {
    SessionGroupDraft {
        id: id.map(str::to_string),
        parent_id: None,
        name: name.to_string(),
        expanded: true,
        sort_order: 0,
    }
}

pub fn ssh_saved_session(id: &str, name: &str, host: &str, username: &str) -> SavedSession {
    SavedSession {
        id: id.to_string(),
        name: name.to_string(),
        session_type: SessionType::Ssh,
        group_id: None,
        host: host.to_string(),
        port: 22,
        username: username.to_string(),
        auth_mode: AuthMode::Password,
        credential_ref: None,
        description: None,
        tags: Vec::new(),
        sort_order: 0,
        created_at_ms: 1,
        updated_at_ms: 1,
        last_used_at_ms: None,
        ssh_options: None,
        rdp_options: None,
        local_options: None,
        ftp_options: None,
    }
}

pub fn rdp_saved_session(
    host: &str,
    port: u16,
    username: &str,
    domain: Option<String>,
) -> SavedSession {
    SavedSession {
        id: "rdp-pbt".to_string(),
        name: "RDP".to_string(),
        session_type: SessionType::Rdp,
        port,
        credential_ref: Some("credential:rdp".to_string()),
        rdp_options: Some(RdpOptions {
            domain,
            width: 1280,
            height: 720,
            color_depth: 32,
            redirect_clipboard: true,
            fullscreen: false,
        }),
        ..ssh_saved_session("rdp-pbt", "RDP", host, username)
    }
}

pub fn test_ed25519_key(seed: u8) -> PublicKey {
    keys::PrivateKey::new(
        keys::ssh_key::private::Ed25519Keypair::from_seed(&[seed; 32]).into(),
        "proptest",
    )
    .expect("test ed25519 key should generate")
    .public_key()
    .clone()
}

pub fn ssh_options_with_jumps(jump_hosts: Vec<String>) -> SshOptions {
    SshOptions {
        connect_timeout_ms: Some(15_000),
        keepalive_interval_ms: Some(30_000),
        proxy_command: None,
        identity_file: None,
        jump_hosts,
        tunnels: Vec::new(),
        container: None,
    }
}

pub fn history_draft(
    scope_kind: HistoryScopeKind,
    scope_id: impl Into<String>,
    runtime_session_id: impl Into<String>,
    command: impl Into<String>,
    started_at_ms: i64,
) -> CommandHistoryDraft {
    CommandHistoryDraft {
        scope_kind: Some(scope_kind),
        scope_id: Some(scope_id.into()),
        runtime_session_id: runtime_session_id.into(),
        command: command.into(),
        cwd: None,
        exit_code: None,
        started_at_ms,
        finished_at_ms: None,
    }
}

pub fn history_search(
    scope_kind: HistoryScopeKind,
    scope_id: impl Into<String>,
) -> HistorySearchOptions {
    HistorySearchOptions {
        query: None,
        scope_kind: Some(scope_kind),
        scope_id: Some(scope_id.into()),
        limit: None,
        deduplicate: None,
    }
}

pub fn command_group_draft(
    id: Option<String>,
    scope_id: impl Into<String>,
    name: impl Into<String>,
    commands: Vec<String>,
) -> SessionCommandGroupDraft {
    let scope_id = scope_id.into();
    SessionCommandGroupDraft {
        id,
        saved_session_id: Some(scope_id.clone()),
        scope_kind: HistoryScopeKind::SavedSession,
        scope_id,
        name: name.into(),
        commands,
    }
}

pub fn confirm_request(invocation_id: impl Into<String>, approved: bool) -> AiToolConfirmRequest {
    AiToolConfirmRequest {
        invocation_id: invocation_id.into(),
        approved,
        audit_context_json: None,
        secret_inputs: None,
    }
}

pub fn secret_confirm_request(
    invocation_id: impl Into<String>,
    approved: bool,
    password: &str,
) -> AiToolConfirmRequest {
    AiToolConfirmRequest {
        secret_inputs: Some(AiToolSecretInputs {
            password: Some(password.to_string()),
        }),
        ..confirm_request(invocation_id, approved)
    }
}

pub fn runtime_session_info(
    runtime_session_id: &str,
    saved_session_id: Option<&str>,
    kind: RuntimeSessionKind,
    pane_id: &str,
    title: &str,
) -> RuntimeSessionInfo {
    RuntimeSessionInfo {
        runtime_session_id: runtime_session_id.to_string(),
        saved_session_id: saved_session_id.map(str::to_string),
        history_scope_kind: None,
        history_scope_id: None,
        pane_id: pane_id.to_string(),
        title: title.to_string(),
        kind,
        initial_cwd: None,
        cols: 120,
        rows: 32,
    }
}

pub fn agent_binding(
    agent_session_id: &str,
    runtime_session_id: &str,
    saved_session_id: Option<&str>,
    target_runtime_kind: RuntimeSessionKind,
    target_label: &str,
) -> AgentMcpBinding {
    AgentMcpBinding {
        agent_session_id: agent_session_id.to_string(),
        runtime_session_id: runtime_session_id.to_string(),
        saved_session_id: saved_session_id.map(str::to_string),
        target_runtime_kind,
        target_label: target_label.to_string(),
        tool_naming: AgentMcpToolNaming::Dotted,
    }
}

pub fn new_memory_mcp_service() -> McpService {
    McpService::with_secret_store(Arc::new(MemorySecretStore::default()))
}

pub fn rpc_tool_call(id: u64, name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments }
    })
}

pub fn read_terminal(mut reader: Box<dyn Read + Send>, sender: mpsc::Sender<Option<String>>) {
    let mut buffer = [0_u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) | Err(_) => {
                let _ = sender.send(None);
                return;
            }
            Ok(read) => {
                let chunk = String::from_utf8_lossy(&buffer[..read]).to_string();
                let _ = sender.send(Some(chunk));
            }
        }
    }
}

pub fn should_answer_auth_prompt(data: &str) -> bool {
    let normalized = data.to_ascii_lowercase();
    normalized.contains("password:") || normalized.contains("passphrase for key")
}

pub fn shell_prompt_is_visible(output: &str) -> bool {
    let plain = strip_terminal_controls(output);
    plain.ends_with("$ ") || plain.ends_with("# ") || plain.contains("\r\n$ ")
}

pub fn terminal_tail(output: &str) -> String {
    let mut chars: Vec<char> = output.chars().rev().take(600).collect();
    chars.reverse();
    chars.into_iter().collect()
}

pub fn strip_terminal_controls(input: &str) -> String {
    let mut output = String::new();
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            output.push(ch);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                for next in chars.by_ref() {
                    if next == '\u{7}' {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    output
}
