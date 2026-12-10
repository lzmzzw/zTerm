// Author: Liz
#![allow(dead_code)]

use std::sync::Arc;

use zterm_lib::{
    models::session::{AuthMode, SavedSession, SavedSessionDraft, SessionType},
    storage::sqlite::SqliteStore,
};

pub fn open_memory_store() -> Arc<SqliteStore> {
    Arc::new(SqliteStore::open_in_memory().expect("sqlite store should open"))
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
        name: name.to_string(),
        session_type: SessionType::Ssh,
        group_id: None,
        host: host.to_string(),
        port: 22,
        username: username.to_string(),
        auth_mode,
        credential_ref,
        description: None,
        tags: Vec::new(),
        sort_order: 0,
        ssh_options: None,
        rdp_options: None,
        local_options: None,
        ftp_options: None,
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
