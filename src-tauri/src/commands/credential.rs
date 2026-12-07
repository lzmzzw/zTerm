// Author: Liz
use tauri::State;

use crate::{
    error::{AppError, AppResult},
    models::{
        credential::{CredentialDraft, CredentialRecord, CredentialSecret, CredentialTestResult},
        session::DeleteResult,
    },
    state::AppState,
};

#[tauri::command]
pub async fn credentials_list(state: State<'_, AppState>) -> AppResult<Vec<CredentialRecord>> {
    let credentials = state.credential_service();
    tokio::task::spawn_blocking(move || credentials.list_credentials())
        .await
        .map_err(|error| AppError::credential(format!("读取凭据列表任务失败: {error}")))?
}

#[tauri::command]
pub async fn credentials_save(
    state: State<'_, AppState>,
    draft: CredentialDraft,
) -> AppResult<CredentialRecord> {
    let credentials = state.credential_service();
    let ssh_commands = state.ssh_command_service();
    let sftp = state.sftp_service();
    tokio::task::spawn_blocking(move || {
        let record = credentials.save_credential(draft)?;
        ssh_commands.evict_reusable_connections_for_credential(&record.credential_ref);
        sftp.evict_cached_sessions_for_credential(&record.credential_ref);
        Ok(record)
    })
    .await
    .map_err(|error| AppError::credential(format!("保存凭据任务失败: {error}")))?
}

#[tauri::command]
pub async fn credentials_read_secret(
    state: State<'_, AppState>,
    credential_ref: String,
) -> AppResult<CredentialSecret> {
    let credentials = state.credential_service();
    tokio::task::spawn_blocking(move || {
        credentials
            .read_secret(&credential_ref)
            .map(|secret| CredentialSecret { secret })
    })
    .await
    .map_err(|error| AppError::credential(format!("读取凭据任务失败: {error}")))?
}

#[tauri::command]
pub async fn credentials_delete(state: State<'_, AppState>, id: String) -> AppResult<DeleteResult> {
    let credentials = state.credential_service();
    let ssh_commands = state.ssh_command_service();
    let sftp = state.sftp_service();
    tokio::task::spawn_blocking(move || {
        let credential_ref = credentials
            .list_credentials()?
            .into_iter()
            .find(|record| record.id == id)
            .map(|record| record.credential_ref);
        let result = credentials.delete_credential(&id)?;
        if let Some(credential_ref) = credential_ref {
            ssh_commands.evict_reusable_connections_for_credential(&credential_ref);
            sftp.evict_cached_sessions_for_credential(&credential_ref);
        }
        Ok(result)
    })
    .await
    .map_err(|error| AppError::credential(format!("删除凭据任务失败: {error}")))?
}

#[tauri::command]
pub async fn credentials_test(
    state: State<'_, AppState>,
    id: String,
) -> AppResult<CredentialTestResult> {
    let credentials = state.credential_service();
    tokio::task::spawn_blocking(move || credentials.test_credential(&id))
        .await
        .map_err(|error| AppError::credential(format!("验证凭据任务失败: {error}")))?
}
