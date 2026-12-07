// Author: Liz
use tauri::{AppHandle, State};

use crate::{
    error::{AppError, AppResult},
    models::command_completion::{
        CommandCompletionCandidate, CommandCompletionCwdRequest, CommandCompletionRequest,
    },
    state::AppState,
};

#[tauri::command]
pub async fn command_completion_suggest(
    app: AppHandle,
    state: State<'_, AppState>,
    request: CommandCompletionRequest,
) -> AppResult<Vec<CommandCompletionCandidate>> {
    let completion = state.command_completion_service();
    let store = state.storage();
    let ssh_commands = state.ssh_command_service();
    let sftp = state.sftp_service();
    let credentials = state.credential_service();
    let external_launch = state.external_launch_service();
    tokio::task::spawn_blocking(move || {
        completion.suggest_with_refresh(
            store,
            ssh_commands,
            sftp,
            credentials,
            Some(external_launch),
            Some(app),
            request,
        )
    })
    .await
    .map_err(|error| AppError::terminal(format!("命令补全任务失败: {error}")))?
}

#[tauri::command]
pub async fn command_completion_resolve_cwd(
    state: State<'_, AppState>,
    request: CommandCompletionCwdRequest,
) -> AppResult<Option<String>> {
    state
        .command_completion_service()
        .resolve_cwd_with_external(
            state.storage(),
            state.sftp_service(),
            state.credential_service(),
            Some(state.external_launch_service()),
            request,
        )
        .await
}
