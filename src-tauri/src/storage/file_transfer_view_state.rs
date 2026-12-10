// Author: Liz
use crate::{
    error::{AppError, AppResult},
    models::sftp::{FileTransferViewState, TransferEndpoint, TransferEndpointKind},
    storage::{kv::JsonKvRepo, sqlite::SqliteStore},
};

const FILE_TRANSFER_VIEW_STATE_REPO: JsonKvRepo = JsonKvRepo {
    table: "file_transfer_view_state",
    json_column: "state_json",
    has_created_at: true,
};

pub fn get_file_transfer_view_state(
    store: &SqliteStore,
) -> AppResult<Option<FileTransferViewState>> {
    FILE_TRANSFER_VIEW_STATE_REPO.load_singleton(store)
}

pub fn save_file_transfer_view_state(
    store: &SqliteStore,
    state: FileTransferViewState,
) -> AppResult<FileTransferViewState> {
    validate_endpoint(&state.left)?;
    validate_endpoint(&state.right)?;
    FILE_TRANSFER_VIEW_STATE_REPO.save_singleton(store, &state)?;
    Ok(state)
}

fn validate_endpoint(endpoint: &TransferEndpoint) -> AppResult<()> {
    if endpoint.path.trim().is_empty() {
        return Err(AppError::validation("文件传输端点路径不能为空"));
    }
    match endpoint.kind {
        TransferEndpointKind::Local if endpoint.saved_session_id.is_some() => {
            Err(AppError::validation("本机文件传输端点不能引用远程连接"))
        }
        TransferEndpointKind::SavedSession
            if endpoint
                .saved_session_id
                .as_deref()
                .is_none_or(|session_id| session_id.trim().is_empty()) =>
        {
            Err(AppError::validation("远程文件传输端点必须引用已保存连接"))
        }
        _ => Ok(()),
    }
}
