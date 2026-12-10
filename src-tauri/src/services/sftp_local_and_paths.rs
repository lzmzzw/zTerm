// Author: Liz
use std::{
    fmt,
    path::{Path, PathBuf},
};

use russh_sftp::protocol::{FileAttributes, FileType};
use tokio::fs;

use crate::{
    error::{AppError, AppResult},
    models::{
        session::{AuthMode, SavedSession, SessionType},
        sftp::{FileEntry, FileKind, LocalPathInfo, TransferKind},
    },
    services::credential_service::read_system_secret,
    validation::required_text,
};

const RETRYABLE_CONNECTION_MESSAGES: &[&str] = &[
    "10060",
    "10061",
    "connection refused",
    "actively refused",
    "connection timed out",
    "connect timed out",
    "timed out",
    "积极拒绝",
];

const RETRYABLE_SESSION_CLOSED_MESSAGES: &[&str] = &[
    "session closed",
    "session is closed",
    "channel closed",
    "channel is closed",
    "connection closed",
    "connection is closed",
    "connection reset",
    "connection lost",
    "connection aborted",
    "unexpected eof",
    "broken pipe",
];

pub fn classify_local_paths(paths: Vec<String>) -> AppResult<Vec<LocalPathInfo>> {
    if paths.is_empty() {
        return Err(AppError::validation("请至少选择一个本地路径"));
    }
    paths
        .into_iter()
        .map(|path| {
            let path = required_local_path(&path)?;
            let metadata = std::fs::metadata(&path)?;
            let kind = if metadata.is_file() {
                TransferKind::File
            } else if metadata.is_dir() {
                TransferKind::Directory
            } else {
                return Err(AppError::validation(format!(
                    "暂不支持该本地路径类型: {path}"
                )));
            };
            Ok(LocalPathInfo { path, kind })
        })
        .collect()
}

pub async fn local_path_total_bytes(path: &str) -> AppResult<u64> {
    let path = PathBuf::from(required_local_path(path)?);
    let metadata = fs::metadata(&path).await?;
    if metadata.is_file() {
        return Ok(metadata.len());
    }

    let mut total = 0_u64;
    let mut stack = vec![path];
    while let Some(dir) = stack.pop() {
        let mut entries = fs::read_dir(dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let metadata = entry.metadata().await?;
            if metadata.is_dir() {
                stack.push(entry.path());
            } else {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    Ok(total)
}

pub fn default_local_directory() -> AppResult<String> {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir)
        .to_str()
        .map(str::to_string)
        .ok_or_else(|| AppError::validation("无法解析默认本地目录"))
}

pub fn local_root_directories() -> AppResult<Vec<String>> {
    #[cfg(windows)]
    {
        let roots = (b'A'..=b'Z')
            .map(|byte| format!("{}:\\", char::from(byte)))
            .filter(|root| Path::new(root).is_dir())
            .collect();
        Ok(roots)
    }

    #[cfg(not(windows))]
    {
        Ok(vec!["/".to_string()])
    }
}

pub async fn list_local_directory(path: &str) -> AppResult<Vec<FileEntry>> {
    let path = if path.trim().is_empty() {
        default_local_directory()?
    } else {
        required_local_path(path)?
    };
    let mut entries = fs::read_dir(PathBuf::from(&path)).await?;
    let mut result = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let metadata = entry.metadata().await?;
        let file_type = fs::symlink_metadata(entry.path())
            .await
            .ok()
            .map(|meta| meta.file_type())
            .unwrap_or_else(|| metadata.file_type());
        let modified_at_ms = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|duration| i64::try_from(duration.as_millis()).ok());
        result.push(FileEntry {
            name: entry.file_name().to_string_lossy().to_string(),
            path: entry.path().to_string_lossy().to_string(),
            kind: local_file_kind(file_type),
            size: if metadata.is_file() {
                metadata.len()
            } else {
                0
            },
            modified_at_ms,
            permissions: None,
        });
    }
    result.sort_by(|left, right| {
        left.kind
            .cmp(&right.kind)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    Ok(result)
}

pub async fn rename_local_path(from: &str, to: &str) -> AppResult<()> {
    let from = validate_destructive_local_path(from)?;
    let to = validate_destructive_local_path(to)?;
    if from.parent() != to.parent() {
        return Err(AppError::validation("重命名后的路径必须位于原目录"));
    }
    fs::rename(from, to).await?;
    Ok(())
}

pub async fn delete_local_path(path: &str, recursive: bool) -> AppResult<()> {
    let path = validate_destructive_local_path(path)?;
    let metadata = fs::symlink_metadata(&path).await?;
    if metadata.file_type().is_symlink() || metadata.is_file() {
        fs::remove_file(path).await?;
    } else if recursive {
        fs::remove_dir_all(path).await?;
    } else {
        fs::remove_dir(path).await?;
    }
    Ok(())
}

pub fn validate_destructive_local_path(path: &str) -> AppResult<PathBuf> {
    let raw = required_local_path(path)?;
    if raw.contains('\0') {
        return Err(AppError::validation("本机路径不能包含空字符"));
    }
    let path = PathBuf::from(&raw);
    if !path.is_absolute() {
        return Err(AppError::validation("本机文件操作必须使用绝对路径"));
    }
    let normalized = normalize_local_path_lexically(&path);
    if normalized.parent().is_none() {
        return Err(AppError::validation("不允许对本机根目录执行该操作"));
    }
    Ok(normalized)
}

fn normalize_local_path_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut prefix: Option<std::ffi::OsString> = None;
    let mut has_root = false;
    let mut normals: Vec<std::ffi::OsString> = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(value) => prefix = Some(value.as_os_str().to_os_string()),
            Component::RootDir => has_root = true,
            Component::CurDir => {}
            Component::ParentDir => {
                normals.pop();
            }
            Component::Normal(segment) => normals.push(segment.to_os_string()),
        }
    }
    let mut result = PathBuf::new();
    if let Some(prefix) = prefix {
        result.push(prefix);
    }
    if has_root {
        result.push(Component::RootDir.as_os_str());
    }
    for segment in normals {
        result.push(segment);
    }
    result
}

fn local_file_kind(file_type: std::fs::FileType) -> FileKind {
    if file_type.is_dir() {
        FileKind::Directory
    } else if file_type.is_file() {
        FileKind::File
    } else if file_type.is_symlink() {
        FileKind::Symlink
    } else {
        FileKind::Other
    }
}

fn required_local_path(value: &str) -> AppResult<String> {
    required_text("路径", value)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SftpOperationKind {
    CreateDir,
    Delete,
    Download,
    List,
    Rename,
    Upload,
}

pub fn sftp_uses_cached_session_for(operation: SftpOperationKind) -> bool {
    matches!(
        operation,
        SftpOperationKind::CreateDir
            | SftpOperationKind::Delete
            | SftpOperationKind::Download
            | SftpOperationKind::List
            | SftpOperationKind::Rename
            | SftpOperationKind::Upload
    )
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SftpCacheKey(pub(crate) String);

impl SftpCacheKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SftpCacheKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("SftpCacheKey")
            .field(&self.0)
            .finish()
    }
}

pub fn build_sftp_cache_key(session: &SavedSession) -> AppResult<SftpCacheKey> {
    if !matches!(session.session_type, SessionType::Ssh | SessionType::Sftp) {
        return Err(AppError::unsupported("SFTP 只支持 SSH/SFTP 会话"));
    }
    let host = required_path(&session.host)?;
    let username = required_path(&session.username)?;
    let ssh_options = session.ssh_options.as_ref();
    let opt_u64 = |f: fn(&crate::models::session::SshOptions) -> Option<u64>| {
        ssh_options
            .and_then(f)
            .map(|value| value.to_string())
            .unwrap_or_default()
    };
    let mut fields = vec![
        sftp_cache_field("session_id", &session.id),
        sftp_cache_field("updated_at_ms", &session.updated_at_ms.to_string()),
        sftp_cache_field("host", &host),
        sftp_cache_field("port", &session.port.to_string()),
        sftp_cache_field("username", &username),
        sftp_cache_field("auth_mode", session.auth_mode.as_str()),
        sftp_cache_field(
            "credential_ref",
            session.credential_ref.as_deref().unwrap_or(""),
        ),
        sftp_cache_field(
            "identity_file",
            ssh_options
                .and_then(|options| options.identity_file.as_deref())
                .unwrap_or(""),
        ),
        sftp_cache_field("connect_timeout_ms", &opt_u64(|o| o.connect_timeout_ms)),
        sftp_cache_field(
            "keepalive_interval_ms",
            &opt_u64(|o| o.keepalive_interval_ms),
        ),
    ];
    if let Some(options) = ssh_options {
        for (index, jump_host) in options.jump_hosts.iter().enumerate() {
            fields.push(sftp_cache_field(&format!("jump_{index}"), jump_host));
        }
        fields.push(sftp_cache_field(
            "proxy_command",
            options.proxy_command.as_deref().unwrap_or(""),
        ));
    }
    Ok(SftpCacheKey(fields.join("\u{1f}")))
}

fn sftp_cache_field(label: &str, value: &str) -> String {
    format!("{label}:{}:{value}", value.len())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SftpAuthMaterial {
    Agent,
    None,
    Password(String),
    PrivateKey {
        identity_file: PathBuf,
        passphrase: Option<String>,
    },
}

pub fn build_sftp_auth_material(session: &SavedSession) -> AppResult<SftpAuthMaterial> {
    match session.auth_mode {
        AuthMode::Password => {
            let credential_ref = session
                .credential_ref
                .as_deref()
                .ok_or_else(|| AppError::credential("SSH 密码凭据引用不能为空"))?;
            Ok(SftpAuthMaterial::Password(read_system_secret(
                credential_ref,
            )?))
        }
        AuthMode::None => Ok(SftpAuthMaterial::None),
        AuthMode::Key => {
            let identity_file = session
                .ssh_options
                .as_ref()
                .and_then(|options| options.identity_file.as_deref())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| AppError::validation("密钥认证需要 ssh_options.identity_file"))?;
            if identity_file.contains(['\n', '\r', '\0']) {
                return Err(AppError::validation("identity_file 不能包含控制字符"));
            }
            let passphrase = session
                .credential_ref
                .as_deref()
                .map(read_system_secret)
                .transpose()?;
            Ok(SftpAuthMaterial::PrivateKey {
                identity_file: PathBuf::from(identity_file),
                passphrase,
            })
        }
        AuthMode::Agent => Ok(SftpAuthMaterial::Agent),
    }
}

pub(crate) fn should_retry_sftp_list_error(error: &AppError) -> bool {
    should_retry_cached_transfer_session_error(error)
}

pub(crate) fn should_retry_transfer_connect_error(error: &AppError) -> bool {
    matches!(error, AppError::Ssh(message) if is_retryable_connection_message(message))
}

pub(crate) fn should_retry_cached_transfer_session_error(error: &AppError) -> bool {
    let message = match error {
        AppError::Ssh(message) | AppError::Sftp(message) => message,
        _ => return false,
    };
    let normalized = message.to_ascii_lowercase();
    is_retryable_connection_message(message)
        || RETRYABLE_SESSION_CLOSED_MESSAGES
            .iter()
            .any(|needle| normalized.contains(needle))
}

fn is_retryable_connection_message(message: &str) -> bool {
    let normalized = message.to_ascii_lowercase();
    RETRYABLE_CONNECTION_MESSAGES
        .iter()
        .any(|needle| normalized.contains(needle))
}

pub fn safe_join_local_entry(local_dir: &Path, file_name: &str) -> AppResult<PathBuf> {
    if file_name.is_empty()
        || matches!(file_name, "." | "..")
        || file_name.contains(['/', '\\', '\0', ':'])
    {
        return Err(AppError::validation(format!(
            "非法的目录项名称: {file_name}"
        )));
    }
    let mut components = Path::new(file_name).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(_)), None) => {}
        _ => {
            return Err(AppError::validation(format!(
                "非法的目录项名称: {file_name}"
            )));
        }
    }
    let resolved = local_dir.join(file_name);
    if !resolved.starts_with(local_dir) || resolved.parent() != Some(local_dir) {
        return Err(AppError::validation(format!(
            "目录项路径越界: {file_name}"
        )));
    }
    Ok(resolved)
}

pub(crate) fn validate_remote_entry_name(file_name: &str) -> AppResult<()> {
    if file_name.is_empty()
        || matches!(file_name, "." | "..")
        || file_name.contains(['/', '\\', '\0'])
    {
        return Err(AppError::validation(format!(
            "非法的远程目录项名称: {file_name}"
        )));
    }
    Ok(())
}

pub(crate) fn normalize_remote_posix_path(path: &str) -> String {
    let trimmed = path.trim();
    let is_absolute = trimmed.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for segment in trimmed.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if stack.last().is_some_and(|last| *last != "..") {
                    stack.pop();
                } else if !is_absolute {
                    stack.push("..");
                }
            }
            other => stack.push(other),
        }
    }
    if is_absolute {
        if stack.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", stack.join("/"))
        }
    } else if stack.is_empty() {
        ".".to_string()
    } else {
        stack.join("/")
    }
}

pub fn validate_delete_request(path: &str, is_directory: bool, recursive: bool) -> AppResult<()> {
    let _ = validate_destructive_remote_path(path)?;
    if is_directory && !recursive {
        return Err(AppError::validation(
            "删除文件夹必须显式传入 recursive=true",
        ));
    }
    Ok(())
}

pub fn validate_destructive_remote_path(path: &str) -> AppResult<String> {
    let path = required_remote_path(path)?;
    if path.contains('\0') {
        return Err(AppError::validation("远程路径不能包含空字符"));
    }
    let normalized = normalize_remote_posix_path(&path);
    if matches!(normalized.as_str(), "/" | "" | "." | "..") {
        return Err(AppError::validation("不允许对远程根目录执行该操作"));
    }
    Ok(normalized)
}

pub(crate) fn remote_conflict_candidates(remote_path: &str) -> impl Iterator<Item = String> + '_ {
    std::iter::once(remote_path.to_string()).chain((1..).map(move |index| {
        let parent = remote_parent_path(remote_path).unwrap_or_else(|| "/".to_string());
        let name = remote_path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|value| !value.is_empty())
            .unwrap_or("file");
        join_remote_path(&parent, &numbered_conflict_candidate_name(name, index))
    }))
}

pub(crate) fn local_conflict_candidates(local_path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    std::iter::once(local_path.to_path_buf()).chain((1..).map(move |index| {
        let name = local_path
            .file_name()
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
            .unwrap_or("file");
        let candidate = numbered_conflict_candidate_name(name, index);
        local_path
            .parent()
            .map(|parent| parent.join(&candidate))
            .unwrap_or_else(|| PathBuf::from(candidate))
    }))
}

pub fn numbered_conflict_candidate_name(name: &str, index: usize) -> String {
    let name = if name.trim().is_empty() {
        "file"
    } else {
        name.trim()
    };
    match name.rfind('.') {
        Some(dot_index) if dot_index > 0 => {
            let (stem, extension) = name.split_at(dot_index);
            format!("{stem} ({index}){extension}")
        }
        _ => format!("{name} ({index})"),
    }
}

pub(crate) fn file_entry(name: String, path: String, metadata: FileAttributes) -> FileEntry {
    FileEntry {
        name,
        path,
        kind: file_kind(metadata.file_type()),
        size: metadata.size.unwrap_or(0),
        modified_at_ms: metadata.mtime.map(|mtime| i64::from(mtime) * 1000),
        permissions: metadata
            .permissions
            .map(|mode| format!("{:03o}", mode & 0o777)),
    }
}

fn file_kind(file_type: FileType) -> FileKind {
    if file_type.is_dir() {
        FileKind::Directory
    } else if file_type.is_file() {
        FileKind::File
    } else if file_type.is_symlink() {
        FileKind::Symlink
    } else {
        FileKind::Other
    }
}

pub(crate) fn join_remote_path(parent: &str, name: &str) -> String {
    if parent.ends_with('/') {
        format!("{parent}{name}")
    } else {
        format!("{parent}/{name}")
    }
}

pub(crate) fn remote_parent_path(path: &str) -> Option<String> {
    let normalized = path.trim_end_matches('/');
    let index = normalized.rfind('/')?;
    if index == 0 {
        Some("/".to_string())
    } else {
        Some(normalized[..index].to_string())
    }
}

pub(crate) fn is_already_exists_error(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("already exists")
        || message.contains("file exists")
        || message.contains("exists")
}

pub(crate) fn required_remote_path(value: &str) -> AppResult<String> {
    let mut value = required_path(value)?;
    while value.len() > 1 && value.ends_with('/') {
        value.pop();
    }
    if value.is_empty() {
        return Err(AppError::validation("路径不能为空"));
    }
    Ok(value)
}

pub(crate) fn required_path(value: &str) -> AppResult<String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(AppError::validation("路径不能为空"));
    }
    Ok(value.replace('\\', "/"))
}
