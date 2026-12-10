// Author: Liz
use tauri::{AppHandle, State};

use crate::{
    error::AppResult,
    models::{
        session::SessionType,
        sftp::{
            FileEntry, FileTransferViewState, LocalPathInfo, SftpDeleteResult, SftpMkdirResult,
            SftpRenameResult, TransferConflict, TransferConflictCheckItem, TransferConflictPolicy,
            TransferDirection, TransferEndpoint, TransferEndpointConflict,
            TransferEndpointConflictCheckItem, TransferEndpointKind, TransferKind, TransferTask,
            TransferTaskOrigin,
        },
    },
    services::{
        external_launch_service::CompositeSshSecretResolver,
        ftp_service,
        sftp_service::{
            default_local_directory, delete_local_path, list_local_directory,
            local_path_total_bytes, local_root_directories, rename_local_path, SftpService,
        },
        transfer_queue::{spawn_managed_transfer, TransferQueue},
    },
    state::AppState,
    storage::{
        file_transfer_view_state::{get_file_transfer_view_state, save_file_transfer_view_state},
        sessions::{get_session, list_sessions},
    },
};

#[tauri::command]
pub async fn sftp_list(
    state: State<'_, AppState>,
    saved_session_id: String,
    path: String,
) -> AppResult<Vec<FileEntry>> {
    let (session, all_sessions) = ssh_session_context(&state, &saved_session_id)?;
    let secrets = state
        .external_launch_service()
        .composite_secret_resolver(state.credential_service());
    let service = state.sftp_service();
    service.list(&session, &all_sessions, &secrets, &path).await
}

#[tauri::command]
pub async fn sftp_mkdir(
    state: State<'_, AppState>,
    saved_session_id: String,
    path: String,
) -> AppResult<SftpMkdirResult> {
    let (session, all_sessions) = ssh_session_context(&state, &saved_session_id)?;
    let secrets = state
        .external_launch_service()
        .composite_secret_resolver(state.credential_service());
    let service = state.sftp_service();
    service
        .create_dir(&session, &all_sessions, &secrets, &path)
        .await?;
    Ok(SftpMkdirResult { created: true })
}

#[tauri::command]
pub async fn sftp_delete(
    state: State<'_, AppState>,
    saved_session_id: String,
    path: String,
    recursive: bool,
) -> AppResult<SftpDeleteResult> {
    let (session, all_sessions) = ssh_session_context(&state, &saved_session_id)?;
    let secrets = state
        .external_launch_service()
        .composite_secret_resolver(state.credential_service());
    let service = state.sftp_service();
    service
        .delete(&session, &all_sessions, &secrets, &path, recursive)
        .await?;
    Ok(SftpDeleteResult { deleted: true })
}

#[tauri::command]
pub async fn sftp_rename(
    state: State<'_, AppState>,
    saved_session_id: String,
    from: String,
    to: String,
) -> AppResult<SftpRenameResult> {
    let (session, all_sessions) = ssh_session_context(&state, &saved_session_id)?;
    let secrets = state
        .external_launch_service()
        .composite_secret_resolver(state.credential_service());
    let service = state.sftp_service();
    service
        .rename(&session, &all_sessions, &secrets, &from, &to)
        .await?;
    Ok(SftpRenameResult { renamed: true })
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn sftp_upload(
    app: AppHandle,
    state: State<'_, AppState>,
    saved_session_id: String,
    local_path: String,
    remote_path: String,
    kind: Option<TransferKind>,
    conflict_policy: Option<TransferConflictPolicy>,
    group_id: Option<String>,
    group_name: Option<String>,
) -> AppResult<TransferTask> {
    let (session, all_sessions) = ssh_session_context(&state, &saved_session_id)?;
    let queue = state.transfer_queue();
    let total_bytes = local_path_total_bytes(&local_path).await?;
    let conflict_policy = conflict_policy.unwrap_or(TransferConflictPolicy::Overwrite);
    let task = queue.enqueue_grouped(
        &saved_session_id,
        TransferDirection::Upload,
        &local_path,
        &remote_path,
        kind,
        conflict_policy,
        total_bytes,
        group_id.as_deref(),
        group_name.as_deref(),
    )?;
    spawn_transfer(
        app,
        state.sftp_service(),
        queue,
        session,
        all_sessions,
        state
            .external_launch_service()
            .composite_secret_resolver(state.credential_service()),
        task.clone(),
    );
    Ok(task)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn sftp_download(
    app: AppHandle,
    state: State<'_, AppState>,
    saved_session_id: String,
    remote_path: String,
    local_path: String,
    kind: Option<TransferKind>,
    conflict_policy: Option<TransferConflictPolicy>,
    group_id: Option<String>,
    group_name: Option<String>,
) -> AppResult<TransferTask> {
    let (session, all_sessions) = ssh_session_context(&state, &saved_session_id)?;
    let queue = state.transfer_queue();
    let conflict_policy = conflict_policy.unwrap_or(TransferConflictPolicy::Overwrite);
    let task = queue.enqueue_grouped(
        &saved_session_id,
        TransferDirection::Download,
        &local_path,
        &remote_path,
        kind,
        conflict_policy,
        0,
        group_id.as_deref(),
        group_name.as_deref(),
    )?;
    spawn_transfer(
        app,
        state.sftp_service(),
        queue,
        session,
        all_sessions,
        state
            .external_launch_service()
            .composite_secret_resolver(state.credential_service()),
        task.clone(),
    );
    Ok(task)
}

#[tauri::command]
pub fn sftp_classify_local_paths(paths: Vec<String>) -> AppResult<Vec<LocalPathInfo>> {
    crate::services::sftp_service::classify_local_paths(paths)
}

#[tauri::command]
pub async fn sftp_check_transfer_conflicts(
    state: State<'_, AppState>,
    saved_session_id: String,
    items: Vec<TransferConflictCheckItem>,
) -> AppResult<Vec<TransferConflict>> {
    let (session, all_sessions) = ssh_session_context(&state, &saved_session_id)?;
    let secrets = state
        .external_launch_service()
        .composite_secret_resolver(state.credential_service());
    let service = state.sftp_service();
    service
        .check_transfer_conflicts(&session, &all_sessions, &secrets, items)
        .await
}

#[tauri::command]
pub fn file_transfer_default_local_path() -> AppResult<String> {
    default_local_directory()
}

#[tauri::command]
pub fn file_transfer_local_roots() -> AppResult<Vec<String>> {
    local_root_directories()
}

#[tauri::command]
pub fn file_transfer_view_state_get(
    state: State<'_, AppState>,
) -> AppResult<Option<FileTransferViewState>> {
    get_file_transfer_view_state(state.storage().as_ref())
}

#[tauri::command]
pub fn file_transfer_view_state_save(
    state: State<'_, AppState>,
    view_state: FileTransferViewState,
) -> AppResult<FileTransferViewState> {
    save_file_transfer_view_state(state.storage().as_ref(), view_state)
}

#[tauri::command]
pub async fn file_transfer_list_endpoint(
    state: State<'_, AppState>,
    endpoint: TransferEndpoint,
) -> AppResult<Vec<FileEntry>> {
    match endpoint.kind {
        TransferEndpointKind::Local => list_local_directory(&endpoint.path).await,
        TransferEndpointKind::SavedSession => {
            let session = session_for_endpoint(&state, &endpoint)?;
            if session.session_type == SessionType::Ftp {
                let secret = state
                    .external_launch_service()
                    .secret_for_external_session(&session.id)?;
                return ftp_service::list(
                    &session,
                    &state.credential_service(),
                    secret.as_deref(),
                    &endpoint.path,
                )
                .await;
            }
            let storage = state.storage();
            let all_sessions = list_sessions(storage.as_ref())?.sessions;
            let secrets = state
                .external_launch_service()
                .composite_secret_resolver(state.credential_service());
            state
                .sftp_service()
                .list(&session, &all_sessions, &secrets, &endpoint.path)
                .await
        }
    }
}

#[tauri::command]
pub async fn file_transfer_rename_endpoint(
    state: State<'_, AppState>,
    endpoint: TransferEndpoint,
    to: String,
) -> AppResult<SftpRenameResult> {
    match endpoint.kind {
        TransferEndpointKind::Local => rename_local_path(&endpoint.path, &to).await?,
        TransferEndpointKind::SavedSession => {
            let session = session_for_endpoint(&state, &endpoint)?;
            if session.session_type == SessionType::Ftp {
                let secret = state
                    .external_launch_service()
                    .secret_for_external_session(&session.id)?;
                ftp_service::rename(
                    &session,
                    &state.credential_service(),
                    secret.as_deref(),
                    &endpoint.path,
                    &to,
                )
                .await?;
                return Ok(SftpRenameResult { renamed: true });
            }
            let storage = state.storage();
            let all_sessions = list_sessions(storage.as_ref())?.sessions;
            let secrets = state
                .external_launch_service()
                .composite_secret_resolver(state.credential_service());
            state
                .sftp_service()
                .rename(&session, &all_sessions, &secrets, &endpoint.path, &to)
                .await?;
        }
    }
    Ok(SftpRenameResult { renamed: true })
}

#[tauri::command]
pub async fn file_transfer_delete_endpoint(
    state: State<'_, AppState>,
    endpoint: TransferEndpoint,
    recursive: bool,
) -> AppResult<SftpDeleteResult> {
    match endpoint.kind {
        TransferEndpointKind::Local => delete_local_path(&endpoint.path, recursive).await?,
        TransferEndpointKind::SavedSession => {
            let session = session_for_endpoint(&state, &endpoint)?;
            if session.session_type == SessionType::Ftp {
                let secret = state
                    .external_launch_service()
                    .secret_for_external_session(&session.id)?;
                ftp_service::delete(
                    &session,
                    &state.credential_service(),
                    secret.as_deref(),
                    &endpoint.path,
                    recursive,
                )
                .await?;
                return Ok(SftpDeleteResult { deleted: true });
            }
            let storage = state.storage();
            let all_sessions = list_sessions(storage.as_ref())?.sessions;
            let secrets = state
                .external_launch_service()
                .composite_secret_resolver(state.credential_service());
            state
                .sftp_service()
                .delete(&session, &all_sessions, &secrets, &endpoint.path, recursive)
                .await?;
        }
    }
    Ok(SftpDeleteResult { deleted: true })
}

#[tauri::command]
pub async fn file_transfer_check_conflicts(
    state: State<'_, AppState>,
    items: Vec<TransferEndpointConflictCheckItem>,
) -> AppResult<Vec<TransferEndpointConflict>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let has_remote = items
        .iter()
        .any(|item| item.destination.kind == TransferEndpointKind::SavedSession);
    let all_sessions = if has_remote {
        list_sessions(state.storage().as_ref())?.sessions
    } else {
        Vec::new()
    };
    let secrets = has_remote.then(|| {
        state
            .external_launch_service()
            .composite_secret_resolver(state.credential_service())
    });

    let mut resolved_sessions: std::collections::HashMap<
        String,
        crate::models::session::SavedSession,
    > = std::collections::HashMap::new();
    let mut sftp_groups: std::collections::HashMap<String, Vec<(usize, String)>> =
        std::collections::HashMap::new();
    let mut exists_flags = vec![false; items.len()];

    for (index, item) in items.iter().enumerate() {
        match item.destination.kind {
            TransferEndpointKind::Local => {
                let path = std::path::PathBuf::from(item.destination.path.trim());
                exists_flags[index] = path.exists();
            }
            TransferEndpointKind::SavedSession => {
                let session_id = item
                    .destination
                    .saved_session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        crate::error::AppError::validation("远程端点必须选择已保存会话")
                    })?;
                let session = if let Some(cached) = resolved_sessions.get(session_id) {
                    cached.clone()
                } else {
                    let loaded = session_for_endpoint(&state, &item.destination)?;
                    resolved_sessions.insert(session_id.to_string(), loaded.clone());
                    loaded
                };
                if session.session_type == SessionType::Ftp {
                    let secret = state
                        .external_launch_service()
                        .secret_for_external_session(&session.id)?;
                    exists_flags[index] = ftp_service::exists(
                        &session,
                        &state.credential_service(),
                        secret.as_deref(),
                        &item.destination.path,
                    )
                    .await?;
                } else {
                    sftp_groups
                        .entry(session_id.to_string())
                        .or_default()
                        .push((index, item.destination.path.clone()));
                }
            }
        }
    }

    if let Some(secrets) = secrets.as_ref() {
        let sftp_service = state.sftp_service();
        for (session_id, entries) in sftp_groups {
            let Some(session) = resolved_sessions.get(&session_id) else {
                continue;
            };
            let paths = entries
                .iter()
                .map(|(_, path)| path.clone())
                .collect::<Vec<_>>();
            let batch_exists = sftp_service
                .check_paths_exist(session, &all_sessions, secrets, &paths)
                .await?;
            for ((index, _), exists) in entries.into_iter().zip(batch_exists) {
                exists_flags[index] = exists;
            }
        }
    }

    let mut conflicts = Vec::new();
    for (item, exists) in items.into_iter().zip(exists_flags) {
        if exists {
            conflicts.push(TransferEndpointConflict {
                path: item.destination.path,
            });
        }
    }
    Ok(conflicts)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn file_transfer_enqueue(
    app: AppHandle,
    state: State<'_, AppState>,
    source: TransferEndpoint,
    destination: TransferEndpoint,
    kind: Option<TransferKind>,
    conflict_policy: Option<TransferConflictPolicy>,
    group_id: Option<String>,
    group_name: Option<String>,
) -> AppResult<TransferTask> {
    if source.kind == TransferEndpointKind::Local && destination.kind == TransferEndpointKind::Local
    {
        return Err(crate::error::AppError::validation(
            "文件传输栏暂不支持本机到本机复制",
        ));
    }
    let source_session = optional_session_for_endpoint(&state, &source)?;
    let destination_session = optional_session_for_endpoint(&state, &destination)?;
    if source.kind == TransferEndpointKind::SavedSession
        && destination.kind == TransferEndpointKind::SavedSession
        && source_session
            .as_ref()
            .into_iter()
            .chain(destination_session.as_ref())
            .any(|session| session.session_type == SessionType::Ftp)
    {
        return Err(crate::error::AppError::unsupported(
            "FTP 远程端点之间暂不支持直接中转",
        ));
    }
    let storage = state.storage();
    let all_sessions = list_sessions(storage.as_ref())?.sessions;
    let secrets = state
        .external_launch_service()
        .composite_secret_resolver(state.credential_service());
    let saved_session_id = source
        .saved_session_id
        .as_deref()
        .or(destination.saved_session_id.as_deref())
        .ok_or_else(|| crate::error::AppError::validation("文件传输任务必须包含远程会话端点"))?;
    let direction = if destination.kind == TransferEndpointKind::SavedSession {
        TransferDirection::Upload
    } else {
        TransferDirection::Download
    };
    let local_path = if source.kind == TransferEndpointKind::Local {
        source.path.as_str()
    } else if destination.kind == TransferEndpointKind::Local {
        destination.path.as_str()
    } else {
        source.path.as_str()
    };
    let remote_path = if destination.kind == TransferEndpointKind::SavedSession {
        destination.path.as_str()
    } else {
        source.path.as_str()
    };
    let total_bytes = if source.kind == TransferEndpointKind::Local {
        local_path_total_bytes(&source.path).await?
    } else {
        0
    };
    let conflict_policy = conflict_policy.unwrap_or(TransferConflictPolicy::Overwrite);
    let queue = state.transfer_queue();
    let task = queue.enqueue_with_endpoints_grouped(
        saved_session_id,
        direction,
        local_path,
        remote_path,
        kind,
        conflict_policy,
        total_bytes,
        TransferTaskOrigin::FileTransfer,
        &source,
        &destination,
        group_id.as_deref(),
        group_name.as_deref(),
    )?;
    let ftp_secret = transient_ftp_secret(
        &state,
        source_session.as_ref(),
        destination_session.as_ref(),
    )?;
    spawn_file_transfer(
        app,
        state.sftp_service(),
        queue,
        source_session,
        destination_session,
        all_sessions,
        secrets,
        ftp_secret,
        state.credential_service(),
        task.clone(),
    );
    Ok(task)
}

#[tauri::command]
pub fn transfer_list(
    state: State<'_, AppState>,
    saved_session_id: Option<String>,
    limit: Option<u32>,
) -> AppResult<Vec<TransferTask>> {
    state
        .transfer_queue()
        .list(saved_session_id.as_deref(), limit.unwrap_or(200))
}

#[tauri::command]
pub fn file_transfer_list(
    state: State<'_, AppState>,
    limit: Option<u32>,
) -> AppResult<Vec<TransferTask>> {
    state.transfer_queue().list(None, limit.unwrap_or(200))
}

#[tauri::command]
pub fn transfer_retry(
    app: AppHandle,
    state: State<'_, AppState>,
    task_id: String,
) -> AppResult<TransferTask> {
    let queue = state.transfer_queue();
    let task = queue.retry_failed(&task_id)?;
    if task.task_origin == TransferTaskOrigin::FileTransfer {
        let source_session = optional_session_for_endpoint(&state, &task.source_endpoint)?;
        let destination_session =
            optional_session_for_endpoint(&state, &task.destination_endpoint)?;
        let storage = state.storage();
        let all_sessions = list_sessions(storage.as_ref())?.sessions;
        let secrets = state
            .external_launch_service()
            .composite_secret_resolver(state.credential_service());
        let ftp_secret = transient_ftp_secret(
            &state,
            source_session.as_ref(),
            destination_session.as_ref(),
        )?;
        spawn_file_transfer(
            app,
            state.sftp_service(),
            queue,
            source_session,
            destination_session,
            all_sessions,
            secrets,
            ftp_secret,
            state.credential_service(),
            task.clone(),
        );
    } else {
        let (session, all_sessions) = ssh_session_context(&state, &task.saved_session_id)?;
        let secrets = state
            .external_launch_service()
            .composite_secret_resolver(state.credential_service());
        spawn_transfer(
            app,
            state.sftp_service(),
            queue,
            session,
            all_sessions,
            secrets,
            task.clone(),
        );
    }
    Ok(task)
}

#[tauri::command]
pub fn transfer_pause(state: State<'_, AppState>, task_id: String) -> AppResult<TransferTask> {
    state.transfer_queue().pause(&task_id)
}

#[tauri::command]
pub fn transfer_resume(state: State<'_, AppState>, task_id: String) -> AppResult<TransferTask> {
    state.transfer_queue().resume(&task_id)
}

#[tauri::command]
pub fn transfer_cancel(state: State<'_, AppState>, task_id: String) -> AppResult<TransferTask> {
    state.transfer_queue().cancel(&task_id)
}

#[tauri::command]
pub fn transfer_delete(state: State<'_, AppState>, task_id: String) -> AppResult<SftpDeleteResult> {
    state.transfer_queue().delete(&task_id)?;
    Ok(SftpDeleteResult { deleted: true })
}

#[tauri::command]
pub fn transfer_clear_all(state: State<'_, AppState>) -> AppResult<usize> {
    state.transfer_queue().clear_all()
}

fn spawn_transfer(
    app: AppHandle,
    service: SftpService,
    queue: TransferQueue,
    session: crate::models::session::SavedSession,
    all_sessions: Vec<crate::models::session::SavedSession>,
    credential_service: CompositeSshSecretResolver,
    task: TransferTask,
) {
    let task_for_run = task.clone();
    let session_for_run = session.clone();
    let _ = spawn_managed_transfer(
        Some(app),
        queue,
        task,
        vec![session],
        move |control, mut progress| async move {
            match task_for_run.direction {
                TransferDirection::Upload => {
                    service
                        .upload_path(
                            &session_for_run,
                            &all_sessions,
                            &credential_service,
                            &task_for_run.local_path,
                            &task_for_run.remote_path,
                            task_for_run.kind,
                            task_for_run.conflict_policy,
                            Some(control),
                            &mut progress,
                        )
                        .await
                }
                TransferDirection::Download => {
                    service
                        .download_path(
                            &session_for_run,
                            &all_sessions,
                            &credential_service,
                            &task_for_run.remote_path,
                            &task_for_run.local_path,
                            task_for_run.kind,
                            task_for_run.conflict_policy,
                            Some(control),
                            &mut progress,
                        )
                        .await
                }
            }
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn spawn_file_transfer(
    app: AppHandle,
    service: SftpService,
    queue: TransferQueue,
    source_session: Option<crate::models::session::SavedSession>,
    destination_session: Option<crate::models::session::SavedSession>,
    all_sessions: Vec<crate::models::session::SavedSession>,
    credential_service: CompositeSshSecretResolver,
    ftp_secret: Option<String>,
    ftp_credentials: crate::services::credential_service::CredentialService,
    task: TransferTask,
) {
    let endpoint_sessions = source_session
        .iter()
        .chain(destination_session.iter())
        .cloned()
        .collect::<Vec<_>>();
    let task_for_run = task.clone();
    let _ = spawn_managed_transfer(
        Some(app),
        queue,
        task,
        endpoint_sessions,
        move |control, mut progress| async move {
            match (
                task_for_run.source_endpoint.kind,
                task_for_run.destination_endpoint.kind,
            ) {
                (TransferEndpointKind::Local, TransferEndpointKind::SavedSession) => {
                    let Some(destination_session) = destination_session.as_ref() else {
                        return Err(crate::error::AppError::sftp("目标远程会话不存在"));
                    };
                    if destination_session.session_type == SessionType::Ftp {
                        ftp_service::upload_path(
                            destination_session,
                            &ftp_credentials,
                            ftp_secret.as_deref(),
                            &task_for_run.source_endpoint.path,
                            &task_for_run.destination_endpoint.path,
                            task_for_run.kind,
                            task_for_run.conflict_policy,
                            Some(control),
                            &mut progress,
                        )
                        .await
                    } else {
                        service
                            .upload_path(
                                destination_session,
                                &all_sessions,
                                &credential_service,
                                &task_for_run.source_endpoint.path,
                                &task_for_run.destination_endpoint.path,
                                task_for_run.kind,
                                task_for_run.conflict_policy,
                                Some(control),
                                &mut progress,
                            )
                            .await
                    }
                }
                (TransferEndpointKind::SavedSession, TransferEndpointKind::Local) => {
                    let Some(source_session) = source_session.as_ref() else {
                        return Err(crate::error::AppError::sftp("来源远程会话不存在"));
                    };
                    if source_session.session_type == SessionType::Ftp {
                        ftp_service::download_path(
                            source_session,
                            &ftp_credentials,
                            ftp_secret.as_deref(),
                            &task_for_run.source_endpoint.path,
                            &task_for_run.destination_endpoint.path,
                            task_for_run.kind,
                            task_for_run.conflict_policy,
                            Some(control),
                            &mut progress,
                        )
                        .await
                    } else {
                        service
                            .download_path(
                                source_session,
                                &all_sessions,
                                &credential_service,
                                &task_for_run.source_endpoint.path,
                                &task_for_run.destination_endpoint.path,
                                task_for_run.kind,
                                task_for_run.conflict_policy,
                                Some(control),
                                &mut progress,
                            )
                            .await
                    }
                }
                (TransferEndpointKind::SavedSession, TransferEndpointKind::SavedSession) => {
                    let Some(source_session) = source_session.as_ref() else {
                        return Err(crate::error::AppError::sftp("来源远程会话不存在"));
                    };
                    let Some(destination_session) = destination_session.as_ref() else {
                        return Err(crate::error::AppError::sftp("目标远程会话不存在"));
                    };
                    if source_session.session_type == SessionType::Ftp
                        || destination_session.session_type == SessionType::Ftp
                    {
                        Err(crate::error::AppError::unsupported(
                            "FTP 远程端点之间暂不支持直接中转",
                        ))
                    } else {
                        service
                            .copy_remote_to_remote_path(
                                source_session,
                                &all_sessions,
                                &task_for_run.source_endpoint.path,
                                destination_session,
                                &all_sessions,
                                &credential_service,
                                &task_for_run.destination_endpoint.path,
                                task_for_run.kind,
                                task_for_run.conflict_policy,
                                Some(control),
                                &mut progress,
                            )
                            .await
                    }
                }
                (TransferEndpointKind::Local, TransferEndpointKind::Local) => Err(
                    crate::error::AppError::validation("文件传输栏暂不支持本机到本机复制"),
                ),
            }
        },
    );
}

fn transient_ftp_secret(
    state: &State<'_, AppState>,
    source: Option<&crate::models::session::SavedSession>,
    destination: Option<&crate::models::session::SavedSession>,
) -> AppResult<Option<String>> {
    let Some(session) = source
        .into_iter()
        .chain(destination)
        .find(|session| session.session_type == SessionType::Ftp)
    else {
        return Ok(None);
    };
    state
        .external_launch_service()
        .secret_for_external_session(&session.id)
}

fn session_for_endpoint(
    state: &State<'_, AppState>,
    endpoint: &TransferEndpoint,
) -> AppResult<crate::models::session::SavedSession> {
    optional_session_for_endpoint(state, endpoint)?
        .ok_or_else(|| crate::error::AppError::validation("远程端点必须选择已保存会话"))
}

fn optional_session_for_endpoint(
    state: &State<'_, AppState>,
    endpoint: &TransferEndpoint,
) -> AppResult<Option<crate::models::session::SavedSession>> {
    match endpoint.kind {
        TransferEndpointKind::Local => Ok(None),
        TransferEndpointKind::SavedSession => {
            let Some(saved_session_id) = endpoint.saved_session_id.as_deref() else {
                return Err(crate::error::AppError::validation(
                    "远程端点必须选择已保存会话",
                ));
            };
            ssh_session_context(state, saved_session_id).map(|(session, _)| Some(session))
        }
    }
}

fn ssh_session_context(
    state: &State<'_, AppState>,
    saved_session_id: &str,
) -> AppResult<(
    crate::models::session::SavedSession,
    Vec<crate::models::session::SavedSession>,
)> {
    let storage = state.storage();
    let all_sessions = list_sessions(storage.as_ref())?.sessions;
    if let Some(session) = state
        .external_launch_service()
        .get_session(saved_session_id)?
    {
        return Ok((session, all_sessions));
    }
    let session = get_session(storage.as_ref(), saved_session_id)?;
    Ok((session, all_sessions))
}

#[cfg(test)]
mod tests {
    use crate::services::sftp_service::TransferProgressUpdate;
    use crate::services::transfer_queue::{
        TransferControlRegistration, TransferProgressGate, TransferQueue,
        TRANSFER_PROGRESS_EMIT_INTERVAL,
    };
    use crate::storage::sqlite::SqliteStore;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn progress_gate_limits_persistence_and_events_to_ten_hz() {
        let start = Instant::now();
        let mut gate = TransferProgressGate::new();

        assert!(gate.should_emit_at(progress(64 * 1024, None), start));
        assert!(!gate.should_emit_at(
            progress(128 * 1024, None),
            start + Duration::from_millis(99)
        ));
        assert!(gate.should_emit_at(
            progress(192 * 1024, None),
            start + TRANSFER_PROGRESS_EMIT_INTERVAL
        ));
    }

    #[test]
    fn progress_gate_immediately_emits_total_discovery_and_final_repeat() {
        let start = Instant::now();
        let mut gate = TransferProgressGate::new();

        assert!(gate.should_emit_at(progress(0, None), start));
        assert!(gate.should_emit_at(progress(0, Some(1024)), start + Duration::from_millis(1)));
        assert!(!gate.should_emit_at(progress(512, None), start + Duration::from_millis(2)));
        assert!(gate.should_emit_at(progress(512, None), start + Duration::from_millis(3)));
    }

    #[test]
    fn transfer_control_registration_unregisters_on_every_exit_path() {
        let store = Arc::new(SqliteStore::open_in_memory().expect("sqlite store should open"));
        let queue = TransferQueue::from_storage(store);
        queue
            .register_control("task-1")
            .expect("control should register");

        {
            let _registration =
                TransferControlRegistration::new(queue.clone(), "task-1".to_string());
        }

        assert_eq!(
            queue
                .cancel_all_controls()
                .expect("control lookup should remain usable"),
            0
        );
    }

    fn progress(transferred_bytes: u64, total_bytes: Option<u64>) -> TransferProgressUpdate {
        TransferProgressUpdate {
            total_bytes,
            transferred_bytes,
        }
    }
}
