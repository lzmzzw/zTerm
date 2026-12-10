// Author: Liz
use std::{
    collections::{hash_map::DefaultHasher, HashMap, HashSet},
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, UNIX_EPOCH},
};

use suppaftp::{list::File, tokio::AsyncFtpStream, types::FileType as FtpTransferType, Mode};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
};

use crate::{
    error::{AppError, AppResult},
    models::{
        session::{SavedSession, SessionType},
        sftp::{FileEntry, FileKind, TransferConflictPolicy, TransferKind},
    },
    services::{
        credential_service::CredentialService,
        sftp_service::{
            local_partial, normalize_remote_posix_path, outcome_unknown, publish_local,
            safe_join_local_entry, TransferProgressUpdate,
        },
        transfer_queue::TransferRunControl,
    },
};

const BUFFER_SIZE: usize = 64 * 1024;
const FTP_POOL_MAX_IDLE_PER_KEY: usize = 2;
const FTP_POOL_IDLE_TTL: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FtpPoolKey {
    host: String,
    port: u16,
    username: String,
    tls_mode: &'static str,
    passive_mode: bool,
    credential_ref: Option<String>,
    updated_at_ms: i64,
    transient_secret_hash: Option<u64>,
}

type FtpPoolMap = HashMap<FtpPoolKey, Vec<(AsyncFtpStream, Instant)>>;

fn ftp_pool() -> &'static Mutex<FtpPoolMap> {
    static POOL: OnceLock<Mutex<FtpPoolMap>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn ftp_pool_key(session: &SavedSession, transient_secret: Option<&str>) -> FtpPoolKey {
    let options = session.ftp_options.as_ref();
    let anonymous = options.map(|o| o.anonymous).unwrap_or(false);
    let passive_mode = options.map(|o| o.passive_mode).unwrap_or(true);
    let username = if anonymous {
        "anonymous".to_string()
    } else {
        session.username.trim().to_string()
    };
    let transient_secret_hash = if anonymous {
        None
    } else {
        transient_secret.map(|secret| {
            let mut hasher = DefaultHasher::new();
            secret.hash(&mut hasher);
            hasher.finish()
        })
    };
    FtpPoolKey {
        host: session.host.trim().to_string(),
        port: session.port,
        username,
        tls_mode: "plain",
        passive_mode,
        credential_ref: if anonymous {
            None
        } else {
            session.credential_ref.clone()
        },
        updated_at_ms: session.updated_at_ms,
        transient_secret_hash,
    }
}

fn pop_idle_connection(key: &FtpPoolKey) -> Option<AsyncFtpStream> {
    let mut pool = ftp_pool().lock().ok()?;
    let now = Instant::now();
    let entries = pool.get_mut(key)?;
    entries.retain(|(_, returned_at)| now.duration_since(*returned_at) <= FTP_POOL_IDLE_TTL);
    let stream = entries.pop().map(|(stream, _)| stream);
    if entries.is_empty() {
        pool.remove(key);
    }
    stream
}

fn return_idle_connection(key: FtpPoolKey, stream: AsyncFtpStream) {
    let Ok(mut pool) = ftp_pool().lock() else {
        return;
    };
    let now = Instant::now();
    pool.retain(|_, entries| {
        entries.retain(|(_, returned_at)| now.duration_since(*returned_at) <= FTP_POOL_IDLE_TTL);
        !entries.is_empty()
    });
    let entries = pool.entry(key).or_default();
    if entries.len() < FTP_POOL_MAX_IDLE_PER_KEY {
        entries.push((stream, now));
    }
}

async fn checkout_connection(
    session: &SavedSession,
    credentials: &CredentialService,
    transient_secret: Option<&str>,
) -> AppResult<(FtpPoolKey, AsyncFtpStream)> {
    if session.session_type != SessionType::Ftp {
        return Err(AppError::unsupported("FTP 服务只支持 FTP 会话"));
    }
    let key = ftp_pool_key(session, transient_secret);
    while let Some(mut stream) = pop_idle_connection(&key) {
        if stream.noop().await.is_ok() {
            return Ok((key, stream));
        }
    }
    let stream = connect(session, credentials, transient_secret).await?;
    Ok((key, stream))
}

pub async fn test_connection(
    session: &SavedSession,
    credentials: &CredentialService,
    transient_secret: Option<&str>,
) -> AppResult<()> {
    let mut ftp = connect(session, credentials, transient_secret).await?;
    ftp.pwd().await.map_err(ftp_error)?;
    let _ = ftp.quit().await;
    Ok(())
}

pub async fn list(
    session: &SavedSession,
    credentials: &CredentialService,
    transient_secret: Option<&str>,
    path: &str,
) -> AppResult<Vec<FileEntry>> {
    let remote_path = required_remote_path(path)?;
    let (key, mut ftp) = checkout_connection(session, credentials, transient_secret).await?;
    let lines = ftp.list(Some(remote_path)).await.map_err(ftp_error)?;
    let mut entries = lines
        .into_iter()
        .filter_map(|line| File::try_from(line.as_str()).ok())
        .filter(|file| safe_entry_name(file.name()).is_some())
        .map(|file| {
            let kind = if file.is_directory() {
                FileKind::Directory
            } else if file.is_symlink() {
                FileKind::Symlink
            } else {
                FileKind::File
            };
            let modified_at_ms = file
                .modified()
                .duration_since(UNIX_EPOCH)
                .ok()
                .and_then(|value| i64::try_from(value.as_millis()).ok());
            FileEntry {
                name: file.name().to_string(),
                path: join_remote_path(path, file.name()),
                kind,
                size: file.size() as u64,
                modified_at_ms,
                permissions: None,
            }
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| {
        left.kind
            .cmp(&right.kind)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    return_idle_connection(key, ftp);
    Ok(entries)
}

pub async fn exists(
    session: &SavedSession,
    credentials: &CredentialService,
    transient_secret: Option<&str>,
    path: &str,
) -> AppResult<bool> {
    let (key, mut ftp) = checkout_connection(session, credentials, transient_secret).await?;
    let exists = remote_exists(&mut ftp, path).await;
    return_idle_connection(key, ftp);
    Ok(exists)
}

pub async fn rename(
    session: &SavedSession,
    credentials: &CredentialService,
    transient_secret: Option<&str>,
    from: &str,
    to: &str,
) -> AppResult<()> {
    let from = required_remote_path(from)?;
    let to = required_remote_path(to)?;
    let (key, mut ftp) = checkout_connection(session, credentials, transient_secret).await?;
    ftp.rename(from, to).await.map_err(ftp_error)?;
    return_idle_connection(key, ftp);
    Ok(())
}

pub async fn delete(
    session: &SavedSession,
    credentials: &CredentialService,
    transient_secret: Option<&str>,
    path: &str,
    recursive: bool,
) -> AppResult<()> {
    let path = required_destructive_path(path)?;
    let (key, mut ftp) = checkout_connection(session, credentials, transient_secret).await?;
    if is_directory(&mut ftp, &path).await {
        if recursive {
            remove_directory_recursive(&mut ftp, &path).await?;
        } else {
            ftp.rmdir(&path).await.map_err(ftp_error)?;
        }
    } else {
        ftp.rm(&path).await.map_err(ftp_error)?;
    }
    return_idle_connection(key, ftp);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn upload_path<F>(
    session: &SavedSession,
    credentials: &CredentialService,
    transient_secret: Option<&str>,
    local_path: &str,
    remote_path: &str,
    kind: Option<TransferKind>,
    conflict_policy: TransferConflictPolicy,
    control: Option<TransferRunControl>,
    mut on_progress: F,
) -> AppResult<()>
where
    F: FnMut(TransferProgressUpdate) -> AppResult<()>,
{
    let local_path = PathBuf::from(local_path);
    let metadata = fs::metadata(&local_path).await?;
    let (key, mut ftp) = checkout_connection(session, credentials, transient_secret).await?;
    let mut created_dirs = HashSet::new();
    let mut transferred = 0_u64;
    checkpoint(control.as_ref()).await?;
    if metadata.is_dir() || kind == Some(TransferKind::Directory) {
        let Some(remote_root) =
            remote_directory_conflict_path(&mut ftp, remote_path, conflict_policy).await?
        else {
            return_idle_connection(key, ftp);
            return Ok(());
        };
        ensure_directory(&mut ftp, &remote_root, &mut created_dirs).await?;
        let mut stack = vec![(local_path, remote_root)];
        while let Some((local_dir, remote_dir)) = stack.pop() {
            let mut children = fs::read_dir(local_dir).await?;
            while let Some(child) = children.next_entry().await? {
                checkpoint(control.as_ref()).await?;
                let remote_child =
                    join_remote_path(&remote_dir, &child.file_name().to_string_lossy());
                if child.file_type().await?.is_dir() {
                    ensure_directory(&mut ftp, &remote_child, &mut created_dirs).await?;
                    stack.push((child.path(), remote_child));
                } else {
                    transferred = upload_file(
                        &mut ftp,
                        &child.path(),
                        &remote_child,
                        conflict_policy,
                        transferred,
                        control.as_ref(),
                        &mut created_dirs,
                        &mut on_progress,
                    )
                    .await?;
                }
            }
        }
    } else {
        transferred = upload_file(
            &mut ftp,
            &local_path,
            remote_path,
            conflict_policy,
            transferred,
            control.as_ref(),
            &mut created_dirs,
            &mut on_progress,
        )
        .await?;
    }
    on_progress(TransferProgressUpdate {
        transferred_bytes: transferred,
        total_bytes: None,
    })?;
    return_idle_connection(key, ftp);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn download_path<F>(
    session: &SavedSession,
    credentials: &CredentialService,
    transient_secret: Option<&str>,
    remote_path: &str,
    local_path: &str,
    kind: Option<TransferKind>,
    conflict_policy: TransferConflictPolicy,
    control: Option<TransferRunControl>,
    mut on_progress: F,
) -> AppResult<()>
where
    F: FnMut(TransferProgressUpdate) -> AppResult<()>,
{
    let (key, mut ftp) = checkout_connection(session, credentials, transient_secret).await?;
    let local_path = PathBuf::from(local_path);
    let directory =
        kind == Some(TransferKind::Directory) || is_directory(&mut ftp, remote_path).await;
    let mut transferred = 0_u64;
    if directory {
        let Some(local_root) = local_directory_conflict_path(&local_path, conflict_policy)? else {
            return_idle_connection(key, ftp);
            return Ok(());
        };
        fs::create_dir_all(&local_root).await?;
        let mut stack = vec![(remote_path.to_string(), local_root)];
        while let Some((remote_dir, local_dir)) = stack.pop() {
            fs::create_dir_all(&local_dir).await?;
            for entry in ftp.list(Some(&remote_dir)).await.map_err(ftp_error)? {
                let Ok(file) = File::try_from(entry.as_str()) else {
                    continue;
                };
                let Some(entry_name) = safe_entry_name(file.name()) else {
                    continue;
                };
                let remote_child = join_remote_path(&remote_dir, entry_name);
                let local_child = safe_join_local_entry(&local_dir, entry_name)?;
                if file.is_directory() {
                    stack.push((remote_child, local_child));
                } else {
                    transferred = download_file(
                        &mut ftp,
                        &remote_child,
                        &local_child,
                        conflict_policy,
                        transferred,
                        control.as_ref(),
                        &mut on_progress,
                    )
                    .await?;
                }
            }
        }
    } else {
        transferred = download_file(
            &mut ftp,
            remote_path,
            &local_path,
            conflict_policy,
            transferred,
            control.as_ref(),
            &mut on_progress,
        )
        .await?;
    }
    on_progress(TransferProgressUpdate {
        transferred_bytes: transferred,
        total_bytes: None,
    })?;
    return_idle_connection(key, ftp);
    Ok(())
}

async fn connect(
    session: &SavedSession,
    credentials: &CredentialService,
    transient_secret: Option<&str>,
) -> AppResult<AsyncFtpStream> {
    if session.session_type != SessionType::Ftp {
        return Err(AppError::unsupported("FTP 服务只支持 FTP 会话"));
    }
    let address = format!("{}:{}", session.host.trim(), session.port);
    let timeout = Duration::from_millis(
        session
            .ftp_options
            .as_ref()
            .and_then(|options| options.connect_timeout_ms)
            .unwrap_or(30_000),
    );
    let mut ftp = tokio::time::timeout(timeout, AsyncFtpStream::connect(address))
        .await
        .map_err(|_| AppError::ftp("FTP 连接超时"))?
        .map_err(ftp_error)?;
    if !session
        .ftp_options
        .as_ref()
        .map(|options| options.passive_mode)
        .unwrap_or(true)
    {
        ftp.set_mode(Mode::Active);
    }
    let anonymous = session
        .ftp_options
        .as_ref()
        .map(|options| options.anonymous)
        .unwrap_or(false);
    let username = if anonymous {
        "anonymous"
    } else {
        session.username.trim()
    };
    let password = if anonymous {
        "anonymous@".to_string()
    } else if let Some(secret) = transient_secret {
        secret.to_string()
    } else {
        let reference = session
            .credential_ref
            .as_deref()
            .ok_or_else(|| AppError::credential("FTP 密码凭据引用不能为空"))?;
        credentials.read_secret(reference)?
    };
    ftp.login(username, &password).await.map_err(ftp_error)?;
    ftp.transfer_type(FtpTransferType::Binary)
        .await
        .map_err(ftp_error)?;
    Ok(ftp)
}

#[allow(clippy::too_many_arguments)]
async fn upload_file<F>(
    ftp: &mut AsyncFtpStream,
    local: &Path,
    remote: &str,
    policy: TransferConflictPolicy,
    mut transferred: u64,
    control: Option<&TransferRunControl>,
    created_dirs: &mut HashSet<String>,
    on_progress: &mut F,
) -> AppResult<u64>
where
    F: FnMut(TransferProgressUpdate) -> AppResult<()>,
{
    if let Some((parent, _)) = remote.rsplit_once('/') {
        if !parent.is_empty() {
            ensure_directory(ftp, parent, created_dirs).await?;
        }
    }
    let Some(remote) = conflict_path(ftp, remote, policy).await? else {
        return Ok(transferred);
    };
    let mut source = fs::File::open(local).await?;
    let mut destination = ftp.put_with_stream(&remote).await.map_err(ftp_error)?;
    let mut buffer = vec![0_u8; BUFFER_SIZE];
    loop {
        checkpoint(control).await?;
        let read = source.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        destination
            .write_all(&buffer[..read])
            .await
            .map_err(|error| AppError::ftp(error.to_string()))?;
        transferred += read as u64;
        on_progress(TransferProgressUpdate {
            transferred_bytes: transferred,
            total_bytes: None,
        })?;
    }
    ftp.finalize_put_stream(destination)
        .await
        .map_err(ftp_error)?;
    Ok(transferred)
}

async fn download_file<F>(
    ftp: &mut AsyncFtpStream,
    remote: &str,
    local: &Path,
    policy: TransferConflictPolicy,
    mut transferred: u64,
    control: Option<&TransferRunControl>,
    on_progress: &mut F,
) -> AppResult<u64>
where
    F: FnMut(TransferProgressUpdate) -> AppResult<()>,
{
    checkpoint(control).await?;
    if matches!(policy, TransferConflictPolicy::Skip) && fs::try_exists(local).await? {
        return Ok(transferred);
    }
    if let Some(parent) = local.parent() {
        fs::create_dir_all(parent).await?;
    }
    let mut source = ftp.retr_as_stream(remote).await.map_err(ftp_error)?;
    let (partial, mut destination) = local_partial(local).await?;
    let stream_result = async {
        let mut buffer = vec![0_u8; BUFFER_SIZE];
        loop {
            checkpoint(control).await?;
            let read = source
                .read(&mut buffer)
                .await
                .map_err(|error| AppError::ftp(error.to_string()))?;
            if read == 0 {
                break;
            }
            destination.write_all(&buffer[..read]).await?;
            transferred += read as u64;
            on_progress(TransferProgressUpdate {
                transferred_bytes: transferred,
                total_bytes: None,
            })?;
        }
        destination.flush().await?;
        destination.sync_all().await?;
        Ok::<u64, AppError>(transferred)
    }
    .await;
    drop(destination);
    let result = match stream_result {
        Ok(transferred) => {
            async {
                ftp.finalize_retr_stream(source).await.map_err(ftp_error)?;
                checkpoint(control).await?;
                let _publish_guard = control.map(TransferRunControl::begin_publish).transpose()?;
                publish_local(&partial, local, policy).await?;
                Ok(transferred)
            }
            .await
        }
        Err(error) => {
            drop(source);
            Err(error)
        }
    };
    if result.as_ref().is_err_and(|error| !outcome_unknown(error)) {
        let _ = fs::remove_file(&partial).await;
    }
    result
}

async fn conflict_path(
    ftp: &mut AsyncFtpStream,
    path: &str,
    policy: TransferConflictPolicy,
) -> AppResult<Option<String>> {
    if ftp.size(path).await.is_err() {
        return Ok(Some(path.to_string()));
    }
    match policy {
        TransferConflictPolicy::Overwrite => Ok(Some(path.to_string())),
        TransferConflictPolicy::Skip => Ok(None),
        TransferConflictPolicy::Rename => {
            for index in 1..1000 {
                let candidate = suffixed_remote_path(path, index);
                if ftp.size(&candidate).await.is_err() {
                    return Ok(Some(candidate));
                }
            }
            Err(AppError::ftp("无法为 FTP 目标生成可用名称"))
        }
    }
}

async fn ensure_directory(
    ftp: &mut AsyncFtpStream,
    path: &str,
    created_dirs: &mut HashSet<String>,
) -> AppResult<()> {
    let normalized = normalize_remote_posix_path(path);
    if created_dirs.contains(&normalized) {
        return Ok(());
    }
    let mut current = String::new();
    for segment in normalized.split('/').filter(|value| !value.is_empty()) {
        current.push('/');
        current.push_str(segment);
        if created_dirs.contains(&current) {
            continue;
        }
        if !is_directory(ftp, &current).await {
            if let Err(error) = ftp.mkdir(&current).await {
                if !is_directory(ftp, &current).await {
                    return Err(ftp_error(error));
                }
            }
        }
        created_dirs.insert(current.clone());
    }
    Ok(())
}

async fn remote_directory_conflict_path(
    ftp: &mut AsyncFtpStream,
    path: &str,
    policy: TransferConflictPolicy,
) -> AppResult<Option<String>> {
    if !remote_exists(ftp, path).await {
        return Ok(Some(path.to_string()));
    }
    match policy {
        TransferConflictPolicy::Overwrite => Ok(Some(path.to_string())),
        TransferConflictPolicy::Skip => Ok(None),
        TransferConflictPolicy::Rename => {
            for index in 1..1000 {
                let candidate = format!("{} ({index})", path.trim_end_matches('/'));
                if !remote_exists(ftp, &candidate).await {
                    return Ok(Some(candidate));
                }
            }
            Err(AppError::ftp("无法为 FTP 目录生成可用名称"))
        }
    }
}

fn local_directory_conflict_path(
    path: &Path,
    policy: TransferConflictPolicy,
) -> AppResult<Option<PathBuf>> {
    if !path.exists() {
        return Ok(Some(path.to_path_buf()));
    }
    match policy {
        TransferConflictPolicy::Overwrite => Ok(Some(path.to_path_buf())),
        TransferConflictPolicy::Skip => Ok(None),
        TransferConflictPolicy::Rename => {
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("directory");
            for index in 1..1000 {
                let candidate = path.with_file_name(format!("{name} ({index})"));
                if !candidate.exists() {
                    return Ok(Some(candidate));
                }
            }
            Err(AppError::ftp("无法为本地目录生成可用名称"))
        }
    }
}

async fn remote_exists(ftp: &mut AsyncFtpStream, path: &str) -> bool {
    ftp.size(path).await.is_ok() || is_directory(ftp, path).await
}

async fn remove_directory_recursive(ftp: &mut AsyncFtpStream, root: &str) -> AppResult<()> {
    let mut stack = vec![(root.to_string(), false)];
    while let Some((path, visited)) = stack.pop() {
        if visited {
            ftp.rmdir(&path).await.map_err(ftp_error)?;
            continue;
        }
        stack.push((path.clone(), true));
        for line in ftp.list(Some(&path)).await.map_err(ftp_error)? {
            let Ok(file) = File::try_from(line.as_str()) else {
                continue;
            };
            let Some(entry_name) = safe_entry_name(file.name()) else {
                continue;
            };
            let child = join_remote_path(&path, entry_name);
            if file.is_directory() {
                stack.push((child, false));
            } else {
                ftp.rm(&child).await.map_err(ftp_error)?;
            }
        }
    }
    Ok(())
}

async fn is_directory(ftp: &mut AsyncFtpStream, path: &str) -> bool {
    let original = ftp.pwd().await.ok();
    let result = ftp.cwd(path).await.is_ok();
    if let Some(original) = original {
        let _ = ftp.cwd(original).await;
    }
    result
}
async fn checkpoint(control: Option<&TransferRunControl>) -> AppResult<()> {
    if let Some(control) = control {
        control.checkpoint().await?;
    }
    Ok(())
}
fn required_remote_path(path: &str) -> AppResult<&str> {
    let path = path.trim();
    if path.is_empty() {
        Err(AppError::validation("FTP 路径不能为空"))
    } else {
        Ok(path)
    }
}
pub fn required_destructive_path(path: &str) -> AppResult<String> {
    let path = required_remote_path(path)?;
    if path.contains('\0') {
        return Err(AppError::validation("FTP 路径不能包含空字符"));
    }
    let normalized = normalize_remote_posix_path(path);
    if matches!(normalized.as_str(), "/" | "" | "." | "..") {
        Err(AppError::validation("不允许修改 FTP 根目录"))
    } else {
        Ok(normalized)
    }
}
fn join_remote_path(parent: &str, name: &str) -> String {
    if parent == "/" {
        format!("/{name}")
    } else {
        format!("{}/{}", parent.trim_end_matches('/'), name)
    }
}
fn safe_entry_name(name: &str) -> Option<&str> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0', ':']) {
        None
    } else {
        Some(name)
    }
}
fn suffixed_remote_path(path: &str, index: usize) -> String {
    let (stem, extension) = split_name(path);
    format!("{stem} ({index}){extension}")
}
fn split_name(path: &str) -> (&str, &str) {
    match path
        .rfind('.')
        .filter(|index| *index > path.rfind('/').unwrap_or(0))
    {
        Some(index) => path.split_at(index),
        None => (path, ""),
    }
}
fn ftp_error(error: impl std::fmt::Display) -> AppError {
    AppError::ftp(error.to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    use super::*;
    use crate::{models::session::FtpOptions, storage::sqlite::SqliteStore};

    #[tokio::test]
    async fn anonymous_connection_test_completes_the_ftp_control_flow() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let port = listener.local_addr().expect("listener address").port();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("client should connect");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            writer
                .write_all(b"220 Test FTP ready\r\n")
                .await
                .expect("welcome should write");
            let mut commands = Vec::new();
            while let Some(line) = lines.next_line().await.expect("command should read") {
                commands.push(line.clone());
                let response = if line.starts_with("USER ") {
                    "331 Password required\r\n"
                } else if line.starts_with("PASS ") {
                    "230 Logged in\r\n"
                } else if line == "TYPE I" {
                    "200 Binary mode\r\n"
                } else if line == "PWD" {
                    "257 \"/\" is current directory\r\n"
                } else if line == "QUIT" {
                    "221 Bye\r\n"
                } else {
                    "500 Unexpected command\r\n"
                };
                writer
                    .write_all(response.as_bytes())
                    .await
                    .expect("response should write");
                if line == "QUIT" {
                    break;
                }
            }
            commands
        });
        let credentials = CredentialService::new(Arc::new(
            SqliteStore::open_in_memory().expect("store should open"),
        ));
        let session = SavedSession {
            id: "ftp-test".to_string(),
            name: "FTP Test".to_string(),
            session_type: SessionType::Ftp,
            group_id: None,
            host: "127.0.0.1".to_string(),
            port,
            username: "".to_string(),
            auth_mode: crate::models::session::AuthMode::None,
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
            ftp_options: Some(FtpOptions {
                connect_timeout_ms: Some(2_000),
                initial_directory: Some("/".to_string()),
                passive_mode: true,
                anonymous: true,
            }),
        };

        test_connection(&session, &credentials, None)
            .await
            .expect("FTP connection should pass");
        let commands = server.await.expect("server should finish");
        assert_eq!(
            commands,
            ["USER anonymous", "PASS anonymous@", "TYPE I", "PWD", "QUIT"]
        );
    }

    #[test]
    fn destructive_paths_and_rename_suffixes_are_bounded() {
        assert!(required_destructive_path("/").is_err());
        assert_eq!(safe_entry_name("release.txt"), Some("release.txt"));
        assert_eq!(safe_entry_name(".."), None);
        assert_eq!(safe_entry_name("../outside.txt"), None);
        assert_eq!(safe_entry_name("..\\outside.txt"), None);
        assert_eq!(
            suffixed_remote_path("/release/app.tar.gz", 2),
            "/release/app.tar (2).gz"
        );
        let directory =
            std::env::temp_dir().join(format!("zterm-ftp-directory-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).expect("source directory should exist");
        let renamed = local_directory_conflict_path(&directory, TransferConflictPolicy::Rename)
            .expect("rename policy should resolve")
            .expect("rename policy should keep transfer");
        let expected_name = format!(
            "{} (1)",
            directory
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap()
        );
        assert_eq!(
            renamed.file_name().and_then(|value| value.to_str()),
            Some(expected_name.as_str())
        );
        std::fs::remove_dir_all(directory).expect("source directory should clean up");
    }

    #[tokio::test]
    async fn ftp_download_stages_via_partial_and_preserves_existing_file_on_mid_stream_error() {
        let control_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("control listener should bind");
        let control_port = control_listener
            .local_addr()
            .expect("control address")
            .port();
        let data_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("data listener should bind");
        let data_port = data_listener.local_addr().expect("data address").port();

        let server = tokio::spawn(async move {
            let (stream, _) = control_listener
                .accept()
                .await
                .expect("control client should connect");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            writer
                .write_all(b"220 Test FTP ready\r\n")
                .await
                .expect("welcome");
            while let Some(line) = lines.next_line().await.expect("command") {
                if line.starts_with("USER ") {
                    writer
                        .write_all(b"331 Password required\r\n")
                        .await
                        .unwrap();
                } else if line.starts_with("PASS ") {
                    writer.write_all(b"230 Logged in\r\n").await.unwrap();
                } else if line == "TYPE I" {
                    writer.write_all(b"200 Binary mode\r\n").await.unwrap();
                } else if line == "PASV" {
                    let p1 = data_port / 256;
                    let p2 = data_port % 256;
                    writer
                        .write_all(
                            format!("227 Entering Passive Mode (127,0,0,1,{p1},{p2})\r\n")
                                .as_bytes(),
                        )
                        .await
                        .unwrap();
                } else if line.starts_with("RETR ") {
                    writer
                        .write_all(b"150 Opening data connection\r\n")
                        .await
                        .unwrap();
                    let (mut data_stream, _) = data_listener.accept().await.unwrap();
                    data_stream.write_all(b"partial-corrupted").await.unwrap();
                    drop(data_stream);
                    // Simulate mid-transfer server error instead of 226 Transfer complete.
                    writer
                        .write_all(b"426 Connection closed; transfer aborted\r\n")
                        .await
                        .unwrap();
                } else if line == "QUIT" {
                    writer.write_all(b"221 Bye\r\n").await.unwrap();
                    break;
                } else {
                    writer.write_all(b"500 Unexpected\r\n").await.unwrap();
                }
            }
        });

        let dir = std::env::temp_dir().join(format!("zterm-ftp-atomic-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).await.unwrap();
        let target = dir.join("important.bin");
        fs::write(&target, b"original-intact-content")
            .await
            .unwrap();

        let credentials = CredentialService::new(Arc::new(
            SqliteStore::open_in_memory().expect("store should open"),
        ));
        let session = SavedSession {
            id: "ftp-atomic".to_string(),
            name: "FTP Atomic".to_string(),
            session_type: SessionType::Ftp,
            group_id: None,
            host: "127.0.0.1".to_string(),
            port: control_port,
            username: "".to_string(),
            auth_mode: crate::models::session::AuthMode::None,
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
            ftp_options: Some(FtpOptions {
                connect_timeout_ms: Some(2_000),
                initial_directory: Some("/".to_string()),
                passive_mode: true,
                anonymous: true,
            }),
        };

        let result = download_path(
            &session,
            &credentials,
            None,
            "/remote.bin",
            &target.to_string_lossy(),
            Some(TransferKind::File),
            TransferConflictPolicy::Overwrite,
            None,
            |_| Ok(()),
        )
        .await;
        assert!(result.is_err(), "aborted FTP download must fail");
        assert_eq!(
            fs::read(&target).await.unwrap(),
            b"original-intact-content",
            "existing local file must not be truncated on FTP mid-stream failure"
        );
        let remaining_entries = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(
            remaining_entries, 1,
            "partial temp file must be cleaned up after FTP download failure"
        );

        server.abort();
        let _ = fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn ftp_pool_reuses_idle_connections_and_caches_uploaded_directories() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let control_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("control listener should bind");
        let control_port = control_listener
            .local_addr()
            .expect("control address")
            .port();
        let data_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("data listener should bind");
        let data_port = data_listener.local_addr().expect("data address").port();

        let accepted_connections = Arc::new(AtomicUsize::new(0));
        let noop_count = Arc::new(AtomicUsize::new(0));
        let mkd_commands = Arc::new(Mutex::new(Vec::<String>::new()));
        let cwd_commands = Arc::new(Mutex::new(Vec::<String>::new()));
        let stored_files = Arc::new(Mutex::new(Vec::<String>::new()));

        let server_accepted = Arc::clone(&accepted_connections);
        let server_noop = Arc::clone(&noop_count);
        let server_mkd = Arc::clone(&mkd_commands);
        let server_cwd = Arc::clone(&cwd_commands);
        let server_stored = Arc::clone(&stored_files);

        let server = tokio::spawn(async move {
            let mut created = HashSet::<String>::from(["/".to_string()]);
            loop {
                let Ok((stream, _)) = control_listener.accept().await else {
                    break;
                };
                server_accepted.fetch_add(1, Ordering::SeqCst);
                let (reader, mut writer) = stream.into_split();
                let mut lines = BufReader::new(reader).lines();
                if writer.write_all(b"220 Pool FTP ready\r\n").await.is_err() {
                    continue;
                }
                while let Ok(Some(line)) = lines.next_line().await {
                    if line.starts_with("USER ") {
                        let _ = writer.write_all(b"331 Password required\r\n").await;
                    } else if line.starts_with("PASS ") {
                        let _ = writer.write_all(b"230 Logged in\r\n").await;
                    } else if line == "TYPE I" {
                        let _ = writer.write_all(b"200 Binary mode\r\n").await;
                    } else if line == "NOOP" {
                        server_noop.fetch_add(1, Ordering::SeqCst);
                        let _ = writer.write_all(b"200 OK\r\n").await;
                    } else if line == "PWD" {
                        let _ = writer
                            .write_all(b"257 \"/\" is current directory\r\n")
                            .await;
                    } else if let Some(dir) = line.strip_prefix("CWD ") {
                        server_cwd.lock().unwrap().push(dir.to_string());
                        if created.contains(dir) {
                            let _ = writer.write_all(b"250 Directory changed\r\n").await;
                        } else {
                            let _ = writer.write_all(b"550 No such directory\r\n").await;
                        }
                    } else if let Some(dir) = line.strip_prefix("MKD ") {
                        server_mkd.lock().unwrap().push(dir.to_string());
                        created.insert(dir.to_string());
                        let _ = writer
                            .write_all(format!("257 \"{dir}\" created\r\n").as_bytes())
                            .await;
                    } else if line.starts_with("SIZE ") {
                        let _ = writer.write_all(b"550 Not found\r\n").await;
                    } else if line == "PASV" {
                        let p1 = data_port / 256;
                        let p2 = data_port % 256;
                        let _ = writer
                            .write_all(
                                format!("227 Entering Passive Mode (127,0,0,1,{p1},{p2})\r\n")
                                    .as_bytes(),
                            )
                            .await;
                    } else if let Some(path) = line.strip_prefix("STOR ") {
                        server_stored.lock().unwrap().push(path.to_string());
                        let _ = writer.write_all(b"150 Opening data connection\r\n").await;
                        if let Ok((mut data_stream, _)) = data_listener.accept().await {
                            let mut sink = Vec::new();
                            let _ = data_stream.read_to_end(&mut sink).await;
                        }
                        let _ = writer.write_all(b"226 Transfer complete\r\n").await;
                    } else if line == "QUIT" {
                        let _ = writer.write_all(b"221 Bye\r\n").await;
                        break;
                    } else {
                        let _ = writer.write_all(b"500 Unexpected\r\n").await;
                    }
                }
            }
        });

        let local_root =
            std::env::temp_dir().join(format!("zterm-ftp-pool-{}", uuid::Uuid::new_v4()));
        let nested = local_root.join("sub");
        fs::create_dir_all(&nested).await.unwrap();
        fs::write(nested.join("a.txt"), b"alpha").await.unwrap();
        fs::write(nested.join("b.txt"), b"beta").await.unwrap();
        fs::write(nested.join("c.txt"), b"gamma").await.unwrap();

        let credentials = CredentialService::new(Arc::new(
            SqliteStore::open_in_memory().expect("store should open"),
        ));
        let session = SavedSession {
            id: "ftp-pool-test".to_string(),
            name: "FTP Pool Test".to_string(),
            session_type: SessionType::Ftp,
            group_id: None,
            host: "127.0.0.1".to_string(),
            port: control_port,
            username: "".to_string(),
            auth_mode: crate::models::session::AuthMode::None,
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
            ftp_options: Some(FtpOptions {
                connect_timeout_ms: Some(2_000),
                initial_directory: Some("/".to_string()),
                passive_mode: true,
                anonymous: true,
            }),
        };

        // First call opens and pools the FTP connection.
        assert!(!exists(&session, &credentials, None, "/missing")
            .await
            .expect("exists should succeed"));
        assert_eq!(accepted_connections.load(Ordering::SeqCst), 1);
        assert_eq!(noop_count.load(Ordering::SeqCst), 0);

        // Second call (directory upload) must reuse the pooled connection via NOOP.
        upload_path(
            &session,
            &credentials,
            None,
            &local_root.to_string_lossy(),
            "/deploy/release",
            Some(TransferKind::Directory),
            TransferConflictPolicy::Overwrite,
            None,
            |_| Ok(()),
        )
        .await
        .expect("directory upload should succeed");

        assert_eq!(
            accepted_connections.load(Ordering::SeqCst),
            1,
            "second FTP operation must reuse pooled connection"
        );
        assert_eq!(
            noop_count.load(Ordering::SeqCst),
            1,
            "pooled checkout must validate with NOOP"
        );
        assert_eq!(stored_files.lock().unwrap().len(), 3);
        // Each ancestor segment (/deploy, /deploy/release, /deploy/release/sub) created once.
        let mkds = mkd_commands.lock().unwrap().clone();
        assert_eq!(
            mkds,
            vec!["/deploy", "/deploy/release", "/deploy/release/sub"]
        );
        // Ensure per-file upload_file did NOT re-probe /deploy/release/sub 3 extra times!
        let sub_cwds = cwd_commands
            .lock()
            .unwrap()
            .iter()
            .filter(|dir| dir.as_str() == "/deploy/release/sub")
            .count();
        assert_eq!(
            sub_cwds, 1,
            "directory creation cache must avoid repeated CWD probes per uploaded file"
        );

        // Clean up pooled connection for this ephemeral port.
        let _ = pop_idle_connection(&ftp_pool_key(&session, None));
        server.abort();
        let _ = fs::remove_dir_all(&local_root).await;
    }
}
