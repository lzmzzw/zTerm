// Author: Liz
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use russh_sftp::{
    client::fs::File as SftpFile,
    client::Config as SftpClientConfig,
    client::SftpSession as RusshSftpSession,
    protocol::{FileAttributes, OpenFlags},
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::Mutex as AsyncMutex,
};

#[path = "sftp_session_cache.rs"]
mod session_cache;
#[path = "transfer_publish.rs"]
pub mod transfer_publish;
#[path = "transfer_resume_io.rs"]
mod transfer_resume_io;
use session_cache::{
    close_copy_connections, close_sftp_channels, collect_sftp_refs, connect_sftp_execution,
    connect_sftp_for_transfer, connect_transfer_publisher, open_parallel_sftp_channels_if_needed,
    should_skip_sftp_liveness_probe, sleep_transfer_retry_delay, CachedSftpLease,
    CachedSftpSession, SftpCacheLane, SftpSessionCache, SftpSessionMetadata,
};
#[cfg(test)]
use session_cache::{publisher_with_channel_fallback, retry_transfer_connection};
pub use transfer_publish::SFTP_PUBLISH_OUTCOME_UNKNOWN;
pub(crate) use transfer_publish::{local_partial, outcome_unknown, publish_local};
use transfer_publish::{
    preserve_remote_overwrite_metadata, remote_partial, sftp_error, validate_local_source,
    validate_remote_source, RemotePublisher,
};

pub(crate) use super::sftp_local_and_paths::normalize_remote_posix_path;
pub use super::sftp_local_and_paths::{
    build_sftp_auth_material, build_sftp_cache_key, classify_local_paths, default_local_directory,
    delete_local_path, list_local_directory, local_path_total_bytes, local_root_directories,
    numbered_conflict_candidate_name, rename_local_path, safe_join_local_entry,
    sftp_uses_cached_session_for, validate_delete_request, validate_destructive_local_path,
    validate_destructive_remote_path, SftpAuthMaterial, SftpCacheKey, SftpOperationKind,
};
use super::sftp_local_and_paths::{
    file_entry, is_already_exists_error, join_remote_path, local_conflict_candidates,
    remote_conflict_candidates, remote_parent_path, required_path, required_remote_path,
    should_retry_cached_transfer_session_error, should_retry_sftp_list_error,
    should_retry_transfer_connect_error, validate_remote_entry_name,
};

use crate::{
    error::{AppError, AppResult},
    models::{
        session::SavedSession,
        sftp::{
            FileEntry, TransferConflict, TransferConflictCheckItem, TransferConflictPolicy,
            TransferDirection, TransferKind,
        },
    },
    services::{
        ssh_command_service::{
            build_ssh_command_execution, SshCommandSecretResolver, SshConnectionChain,
        },
        transfer_queue::TransferRunControl,
    },
};

const TRANSFER_BUFFER_SIZE: usize = 128 * 1024;
const SFTP_MAX_INFLIGHT_REQUESTS: usize = 64;
const SFTP_DIR_PARALLEL_MIN_FILES: usize = 4;
const SFTP_DIR_MAX_PARALLEL_CHANNELS: usize = 4;
const SFTP_LIST_MAX_ATTEMPTS: usize = 3;
const SFTP_COMPLETION_LIST_MAX_ENTRIES: usize = 5_000;
const SFTP_LIST_RETRY_DELAY: Duration = Duration::from_millis(150);
const SFTP_TRANSFER_CONNECT_MAX_ATTEMPTS: usize = 5;
const SFTP_TRANSFER_CONNECT_RETRY_DELAY: Duration = Duration::from_millis(400);
const SFTP_TRANSFER_STALL_TIMEOUT: Duration = Duration::from_secs(60);
const SFTP_TRANSFER_WATCHDOG_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferProgressUpdate {
    pub total_bytes: Option<u64>,
    pub transferred_bytes: u64,
}

fn progress_update(transferred_bytes: u64, total_bytes: Option<u64>) -> TransferProgressUpdate {
    TransferProgressUpdate {
        total_bytes,
        transferred_bytes,
    }
}

fn bulk_transfer_sftp_config() -> SftpClientConfig {
    SftpClientConfig {
        max_concurrent_writes: SFTP_MAX_INFLIGHT_REQUESTS,
        ..Default::default()
    }
}

async fn transfer_checkpoint(control: Option<&TransferRunControl>) -> AppResult<()> {
    if let Some(control) = control {
        control.checkpoint().await?;
    }
    Ok(())
}

struct TransferProgressWriter<'a, W, F> {
    inner: &'a mut W,
    control: Option<&'a TransferRunControl>,
    on_progress: &'a mut F,
    pause_wait: Option<Pin<Box<dyn Future<Output = ()> + Send + 'static>>>,
    transferred_bytes: u64,
    last_activity: Arc<Mutex<Instant>>,
}

impl<'a, W, F> TransferProgressWriter<'a, W, F> {
    fn new(
        inner: &'a mut W,
        transferred_bytes: u64,
        control: Option<&'a TransferRunControl>,
        on_progress: &'a mut F,
        last_activity: Arc<Mutex<Instant>>,
    ) -> Self {
        Self {
            inner,
            control,
            on_progress,
            pause_wait: None,
            transferred_bytes,
            last_activity,
        }
    }

    fn transferred_bytes(&self) -> u64 {
        self.transferred_bytes
    }

    fn poll_control(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Some(control) = self.control else {
            return Poll::Ready(Ok(()));
        };
        loop {
            if control.is_cancelled() {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "传输已取消",
                )));
            }
            if !control.is_paused() {
                self.pause_wait = None;
                return Poll::Ready(Ok(()));
            }
            let wait = self
                .pause_wait
                .get_or_insert_with(|| control.wait_for_state_change());
            match wait.as_mut().poll(cx) {
                Poll::Ready(()) => self.pause_wait = None,
                Poll::Pending if !control.is_paused() => self.pause_wait = None,
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

impl<W, F> AsyncWrite for TransferProgressWriter<'_, W, F>
where
    W: AsyncWrite + Unpin,
    F: FnMut(TransferProgressUpdate) -> AppResult<()>,
{
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.poll_control(cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => return Poll::Pending,
        }

        match Pin::new(&mut *self.inner).poll_write(cx, buffer) {
            Poll::Ready(Ok(written)) => {
                self.transferred_bytes = self.transferred_bytes.saturating_add(written as u64);
                if written > 0 {
                    touch_transfer_activity(&self.last_activity);
                }
                let update = progress_update(self.transferred_bytes, None);
                if let Err(error) = (self.on_progress)(update) {
                    return Poll::Ready(Err(io::Error::other(error.to_string())));
                }
                Poll::Ready(Ok(written))
            }
            other => other,
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.inner).poll_shutdown(cx)
    }
}

fn touch_transfer_activity(last_activity: &Mutex<Instant>) {
    if let Ok(mut activity) = last_activity.lock() {
        *activity = Instant::now();
    }
}

async fn await_transfer_io<T, F>(
    operation: F,
    control: Option<&TransferRunControl>,
    last_activity: Arc<Mutex<Instant>>,
    stall_timeout: Duration,
) -> AppResult<T>
where
    F: Future<Output = AppResult<T>>,
{
    tokio::pin!(operation);
    loop {
        let state_change: Pin<Box<dyn Future<Output = ()> + Send>> = match control {
            Some(control) => control.wait_for_state_change(),
            None => Box::pin(std::future::pending()),
        };
        tokio::select! {
            result = &mut operation => return result,
            _ = state_change => {
                transfer_checkpoint(control).await?;
                touch_transfer_activity(&last_activity);
            }
            _ = tokio::time::sleep(SFTP_TRANSFER_WATCHDOG_INTERVAL.min(stall_timeout)) => {
                let stalled = last_activity
                    .lock()
                    .map(|activity| activity.elapsed() >= stall_timeout)
                    .unwrap_or(true);
                if stalled {
                    return Err(AppError::sftp("远端文件传输长时间无响应，已停止任务"));
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct SftpService {
    cache: Arc<SftpSessionCache>,
}

impl Default for SftpService {
    fn default() -> Self {
        Self::new()
    }
}

impl SftpService {
    pub fn new() -> Self {
        Self {
            cache: Arc::new(SftpSessionCache::new()),
        }
    }

    pub fn evict_cached_sessions_for_session(&self, session_id: &str) {
        self.cache
            .remove_matching(|metadata| metadata.matches_session_id(session_id));
    }

    pub fn evict_cached_sessions_for_credential(&self, credential_ref: &str) {
        self.cache
            .remove_matching(|metadata| metadata.matches_credential_ref(credential_ref));
    }

    pub async fn list(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        path: &str,
    ) -> AppResult<Vec<FileEntry>> {
        let path = required_remote_path(path)?;
        retry_sftp_list(|| self.list_once(session, all_sessions, secrets, &path, None)).await
    }

    pub async fn list_for_completion(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        path: &str,
    ) -> AppResult<Vec<FileEntry>> {
        let path = required_remote_path(path)?;
        retry_sftp_list(|| {
            self.list_once(
                session,
                all_sessions,
                secrets,
                &path,
                Some(SFTP_COMPLETION_LIST_MAX_ENTRIES),
            )
        })
        .await
    }

    /// Resolve a remote path through the same reusable SFTP connection used by directory listing.
    pub async fn canonicalize(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        path: &str,
    ) -> AppResult<String> {
        let path = required_remote_path(path)?;
        let lease = self
            .cached_sftp_session(session, all_sessions, secrets)
            .await?;
        let sftp = lease.entry.sftp.lock().await;
        sftp.canonicalize(path).await.map_err(|error| {
            self.cache.remove_key_if_entry(&lease.key, &lease.entry);
            AppError::sftp(error.to_string())
        })
    }

    async fn list_once(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        path: &str,
        limit: Option<usize>,
    ) -> AppResult<Vec<FileEntry>> {
        let lease = self
            .cached_sftp_session(session, all_sessions, secrets)
            .await?;
        let sftp = lease.entry.sftp.lock().await;
        let mut entries = sftp
            .read_dir(path)
            .await
            .map_err(|error| {
                self.cache.remove_key_if_entry(&lease.key, &lease.entry);
                AppError::sftp(error.to_string())
            })?
            .take(limit.unwrap_or(usize::MAX))
            .map(|entry| file_entry(entry.file_name(), entry.path(), entry.metadata()))
            .collect::<Vec<_>>();
        entries.sort_by(|left, right| {
            left.kind
                .cmp(&right.kind)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });
        Ok(entries)
    }

    pub async fn create_dir(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        path: &str,
    ) -> AppResult<()> {
        let path = validate_destructive_remote_path(path)?;
        let lease = self
            .cached_sftp_session(session, all_sessions, secrets)
            .await?;
        let sftp = lease.entry.sftp.lock().await;
        create_remote_dir_all(&sftp, &path).await.inspect_err(|_| {
            self.cache.remove_key_if_entry(&lease.key, &lease.entry);
        })
    }

    pub async fn exists(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        path: &str,
    ) -> AppResult<bool> {
        let path = required_remote_path(path)?;
        retry_sftp_list(|| self.exists_once(session, all_sessions, secrets, &path)).await
    }

    async fn exists_once(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        path: &str,
    ) -> AppResult<bool> {
        let lease = self
            .cached_sftp_session(session, all_sessions, secrets)
            .await?;
        let sftp = lease.entry.sftp.lock().await;
        sftp.try_exists(path).await.map_err(|error| {
            self.cache.remove_key_if_entry(&lease.key, &lease.entry);
            AppError::sftp(error.to_string())
        })
    }

    pub async fn rename(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        from: &str,
        to: &str,
    ) -> AppResult<()> {
        let from = validate_destructive_remote_path(from)?;
        let to = validate_destructive_remote_path(to)?;
        let lease = self
            .cached_sftp_session(session, all_sessions, secrets)
            .await?;
        let sftp = lease.entry.sftp.lock().await;
        sftp.rename(from, to).await.map_err(|error| {
            self.cache.remove_key_if_entry(&lease.key, &lease.entry);
            AppError::sftp(error.to_string())
        })
    }

    pub async fn delete(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        path: &str,
        recursive: bool,
    ) -> AppResult<()> {
        let path = validate_destructive_remote_path(path)?;
        let lease = self
            .cached_sftp_session(session, all_sessions, secrets)
            .await?;
        let sftp = lease.entry.sftp.lock().await;
        let metadata = sftp.symlink_metadata(path.clone()).await.map_err(|error| {
            self.cache.remove_key_if_entry(&lease.key, &lease.entry);
            AppError::sftp(error.to_string())
        })?;
        let is_directory = metadata.file_type().is_dir();
        validate_delete_request(&path, is_directory, recursive)?;
        let result = if is_directory {
            if recursive {
                remove_remote_dir_recursive(&sftp, &path).await
            } else {
                sftp.remove_dir(path)
                    .await
                    .map_err(|error| AppError::sftp(error.to_string()))
            }
        } else {
            sftp.remove_file(path)
                .await
                .map_err(|error| AppError::sftp(error.to_string()))
        };
        result.inspect_err(|_| {
            self.cache.remove_key_if_entry(&lease.key, &lease.entry);
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn upload_path<F>(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        local_path: &str,
        remote_path: &str,
        _kind: Option<TransferKind>,
        conflict_policy: TransferConflictPolicy,
        control: Option<TransferRunControl>,
        mut on_progress: F,
    ) -> AppResult<()>
    where
        F: FnMut(TransferProgressUpdate) -> AppResult<()>,
    {
        let local_path = PathBuf::from(required_path(local_path)?);
        let remote_path = validate_destructive_remote_path(remote_path)?;
        let metadata = fs::metadata(&local_path).await?;
        let resumable_source = fs::symlink_metadata(&local_path)
            .await?
            .file_type()
            .is_file();
        let lease = self
            .cached_sftp_session_for_transfer(session, all_sessions, secrets, control.as_ref())
            .await?;
        let sftp = lease.entry.sftp.lock().await;
        let mut pooled_publisher = lease.entry.publisher.lock().await;
        let result = async {
            let mut transferred = 0_u64;
            transfer_checkpoint(control.as_ref()).await?;
            if pooled_publisher.is_none() {
                *pooled_publisher = Some(
                    connect_transfer_publisher(
                        &lease.entry._connection,
                        session,
                        all_sessions,
                        secrets,
                    )
                    .await?,
                );
            }
            let (publisher, _publisher_connection) = pooled_publisher
                .as_ref()
                .expect("pooled SFTP publisher must be initialized");

            if metadata.is_dir() {
                let total_bytes =
                    local_path_total_bytes(local_path.to_string_lossy().as_ref()).await?;
                let Some(remote_root) =
                    prepare_remote_directory_root(&sftp, &remote_path, conflict_policy).await?
                else {
                    transferred = transferred.saturating_add(total_bytes);
                    on_progress(progress_update(transferred, None))?;
                    return Ok(());
                };
                let mut created_dirs = HashSet::new();
                record_remote_dir_ancestors(&mut created_dirs, &remote_root);
                let mut files = Vec::new();
                let mut stack = vec![(local_path, remote_root)];
                while let Some((local_dir, remote_dir)) = stack.pop() {
                    transfer_checkpoint(control.as_ref()).await?;
                    let mut entries = fs::read_dir(&local_dir).await?;
                    while let Some(entry) = entries.next_entry().await? {
                        transfer_checkpoint(control.as_ref()).await?;
                        let entry_path = entry.path();
                        let entry_name = entry.file_name().to_string_lossy().to_string();
                        let remote_entry = join_remote_path(&remote_dir, &entry_name);
                        if entry.metadata().await?.is_dir() {
                            ensure_remote_directory(&sftp, &remote_entry).await?;
                            created_dirs.insert(remote_entry.clone());
                            stack.push((entry_path, remote_entry));
                        } else {
                            files.push((entry_path, remote_entry));
                        }
                    }
                }
                let extra_channels =
                    open_parallel_sftp_channels_if_needed(&lease.entry._connection, files.len())
                        .await;
                if !extra_channels.is_empty() {
                    let sftps = collect_sftp_refs(&sftp, &extra_channels);
                    let parallel_result = upload_directory_files_parallel(
                        &sftps,
                        publisher,
                        &files,
                        conflict_policy,
                        transferred,
                        control.as_ref(),
                        &created_dirs,
                        &mut on_progress,
                    )
                    .await;
                    close_sftp_channels(extra_channels).await;
                    transferred = parallel_result?;
                } else {
                    for (entry_path, remote_entry) in &files {
                        transferred = upload_file_with_dir_cache(
                            &sftp,
                            publisher,
                            entry_path,
                            remote_entry,
                            conflict_policy,
                            transferred,
                            control.as_ref(),
                            Some(&mut created_dirs),
                            None,
                            &mut on_progress,
                        )
                        .await?;
                    }
                }
            } else if let Some(context) = control
                .as_ref()
                .and_then(TransferRunControl::resume_context)
                .filter(|_| resumable_source)
            {
                transferred = transfer_resume_io::upload(
                    &sftp,
                    publisher,
                    &context,
                    lease.key.as_str(),
                    &local_path,
                    &remote_path,
                    conflict_policy,
                    control.as_ref(),
                    &mut on_progress,
                )
                .await?;
            } else {
                transferred = upload_file(
                    &sftp,
                    publisher,
                    &local_path,
                    &remote_path,
                    conflict_policy,
                    transferred,
                    control.as_ref(),
                    &mut on_progress,
                )
                .await?;
            }

            // File publication has already committed; a final UI/storage
            // notification error must not make it a retryable transfer failure.
            let _ = on_progress(progress_update(transferred, None));
            Ok(())
        }
        .await;
        drop(pooled_publisher);
        drop(sftp);
        if result.is_ok() {
            lease.entry.touch();
            self.cache
                .return_idle_bulk(lease.key, lease.entry, lease.eviction_epoch);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download_path<F>(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        remote_path: &str,
        local_path: &str,
        _kind: Option<TransferKind>,
        conflict_policy: TransferConflictPolicy,
        control: Option<TransferRunControl>,
        mut on_progress: F,
    ) -> AppResult<()>
    where
        F: FnMut(TransferProgressUpdate) -> AppResult<()>,
    {
        let remote_path = required_remote_path(remote_path)?;
        let local_path = PathBuf::from(required_path(local_path)?);
        let lease = self
            .cached_sftp_session_for_transfer(session, all_sessions, secrets, control.as_ref())
            .await?;
        let sftp = lease.entry.sftp.lock().await;
        let result = async {
            transfer_checkpoint(control.as_ref()).await?;
            let metadata = sftp
                .symlink_metadata(remote_path.clone())
                .await
                .map_err(|error| AppError::sftp(error.to_string()))?;
            let mut transferred = 0_u64;

            if metadata.file_type().is_dir() {
                let Some(local_root) =
                    prepare_local_directory_root(&local_path, conflict_policy).await?
                else {
                    return Ok(());
                };
                let mut files = Vec::new();
                let mut known_total = Some(0_u64);
                let mut stack = vec![(remote_path, local_root)];
                while let Some((remote_dir, local_dir)) = stack.pop() {
                    transfer_checkpoint(control.as_ref()).await?;
                    fs::create_dir_all(&local_dir).await?;
                    let entries = sftp
                        .read_dir(remote_dir.clone())
                        .await
                        .map_err(|error| AppError::sftp(error.to_string()))?;
                    for entry in entries {
                        transfer_checkpoint(control.as_ref()).await?;
                        let remote_entry = entry.path();
                        let local_entry = safe_join_local_entry(&local_dir, &entry.file_name())?;
                        let entry_meta = entry.metadata();
                        if entry_meta.file_type().is_dir() {
                            stack.push((remote_entry, local_entry));
                        } else {
                            known_total = known_total
                                .and_then(|acc| entry_meta.size.map(|sz| acc.saturating_add(sz)));
                            files.push((remote_entry, local_entry));
                        }
                    }
                }
                let extra_channels =
                    open_parallel_sftp_channels_if_needed(&lease.entry._connection, files.len())
                        .await;
                if !extra_channels.is_empty() {
                    let sftps = collect_sftp_refs(&sftp, &extra_channels);
                    let parallel_result = download_directory_files_parallel(
                        &sftps,
                        &files,
                        known_total,
                        conflict_policy,
                        transferred,
                        control.as_ref(),
                        &mut on_progress,
                    )
                    .await;
                    close_sftp_channels(extra_channels).await;
                    transferred = parallel_result?;
                } else {
                    for (remote_entry, local_entry) in &files {
                        transferred = download_file(
                            &sftp,
                            remote_entry,
                            local_entry,
                            conflict_policy,
                            transferred,
                            control.as_ref(),
                            &mut on_progress,
                        )
                        .await?;
                    }
                }
            } else if let Some(context) = control
                .as_ref()
                .and_then(TransferRunControl::resume_context)
                .filter(|_| metadata.file_type().is_file())
            {
                transferred = transfer_resume_io::download(
                    &sftp,
                    &context,
                    lease.key.as_str(),
                    &remote_path,
                    &local_path,
                    conflict_policy,
                    control.as_ref(),
                    &mut on_progress,
                )
                .await?;
            } else {
                transferred = download_file(
                    &sftp,
                    &remote_path,
                    &local_path,
                    conflict_policy,
                    transferred,
                    control.as_ref(),
                    &mut on_progress,
                )
                .await?;
            }

            let _ = on_progress(progress_update(transferred, None));
            Ok(())
        }
        .await;
        drop(sftp);
        if result.is_ok() {
            lease.entry.touch();
            self.cache
                .return_idle_bulk(lease.key, lease.entry, lease.eviction_epoch);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn copy_remote_to_remote_path<F>(
        &self,
        source_session: &SavedSession,
        source_all_sessions: &[SavedSession],
        source_path: &str,
        destination_session: &SavedSession,
        destination_all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        destination_path: &str,
        _kind: Option<TransferKind>,
        conflict_policy: TransferConflictPolicy,
        control: Option<TransferRunControl>,
        mut on_progress: F,
    ) -> AppResult<()>
    where
        F: FnMut(TransferProgressUpdate) -> AppResult<()>,
    {
        let source_path = required_remote_path(source_path)?;
        let destination_path = validate_destructive_remote_path(destination_path)?;
        let same_host = source_session.id == destination_session.id
            && source_session.host == destination_session.host
            && source_session.port == destination_session.port
            && source_session.username == destination_session.username;
        let source_connection = connect_sftp_for_transfer(
            source_session,
            source_all_sessions,
            secrets,
            control.as_ref(),
        )
        .await?;
        let destination_connection = if same_host {
            None
        } else {
            Some(
                connect_sftp_for_transfer(
                    destination_session,
                    destination_all_sessions,
                    secrets,
                    control.as_ref(),
                )
                .await?,
            )
        };
        let source_sftp = &source_connection.sftp;
        let (destination_sftp, destination_chain) = match destination_connection.as_ref() {
            Some(connection) => (&connection.sftp, &connection.connection),
            None => (&source_connection.sftp, &source_connection.connection),
        };
        let (publisher, _publisher_connection) = connect_transfer_publisher(
            destination_chain,
            destination_session,
            destination_all_sessions,
            secrets,
        )
        .await?;
        transfer_checkpoint(control.as_ref()).await?;
        let metadata = source_sftp
            .symlink_metadata(source_path.clone())
            .await
            .map_err(|error| AppError::sftp(error.to_string()))?;
        let mut transferred = 0_u64;

        if metadata.file_type().is_dir() {
            let Some(destination_root) =
                prepare_remote_directory_root(destination_sftp, &destination_path, conflict_policy)
                    .await?
            else {
                close_copy_connections(source_connection, destination_connection).await;
                return Ok(());
            };
            let mut created_dirs = HashSet::new();
            record_remote_dir_ancestors(&mut created_dirs, &destination_root);
            let mut stack = vec![(source_path, destination_root)];
            while let Some((source_dir, destination_dir)) = stack.pop() {
                transfer_checkpoint(control.as_ref()).await?;
                let entries = source_sftp
                    .read_dir(source_dir.clone())
                    .await
                    .map_err(|error| AppError::sftp(error.to_string()))?;
                for entry in entries {
                    transfer_checkpoint(control.as_ref()).await?;
                    let entry_name = entry.file_name();
                    validate_remote_entry_name(&entry_name)?;
                    let source_entry = entry.path();
                    let destination_entry = join_remote_path(&destination_dir, &entry_name);
                    if entry.metadata().file_type().is_dir() {
                        ensure_remote_directory(destination_sftp, &destination_entry).await?;
                        created_dirs.insert(destination_entry.clone());
                        stack.push((source_entry, destination_entry));
                    } else {
                        transferred = copy_remote_file(
                            source_sftp,
                            destination_sftp,
                            &publisher,
                            &source_entry,
                            &destination_entry,
                            conflict_policy,
                            transferred,
                            control.as_ref(),
                            Some(&mut created_dirs),
                            &mut on_progress,
                        )
                        .await?;
                    }
                }
            }
        } else {
            transferred = copy_remote_file(
                source_sftp,
                destination_sftp,
                &publisher,
                &source_path,
                &destination_path,
                conflict_policy,
                transferred,
                control.as_ref(),
                None,
                &mut on_progress,
            )
            .await?;
        }

        let _ = on_progress(progress_update(transferred, None));
        close_copy_connections(source_connection, destination_connection).await;
        Ok(())
    }

    pub async fn check_paths_exist(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        paths: &[String],
    ) -> AppResult<Vec<bool>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let normalized = paths
            .iter()
            .map(|path| required_remote_path(path))
            .collect::<AppResult<Vec<_>>>()?;
        retry_sftp_list(|| self.check_paths_exist_once(session, all_sessions, secrets, &normalized))
            .await
    }

    async fn check_paths_exist_once(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        normalized_paths: &[String],
    ) -> AppResult<Vec<bool>> {
        let lease = self
            .cached_sftp_session(session, all_sessions, secrets)
            .await?;
        let sftp = lease.entry.sftp.lock().await;
        check_remote_paths_exist_batched(&sftp, normalized_paths)
            .await
            .inspect_err(|_| {
                self.cache.remove_key_if_entry(&lease.key, &lease.entry);
            })
    }

    pub async fn check_transfer_conflicts(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        items: Vec<TransferConflictCheckItem>,
    ) -> AppResult<Vec<TransferConflict>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let mut conflicts = Vec::new();
        let upload_items = items
            .iter()
            .filter(|item| item.direction == TransferDirection::Upload)
            .collect::<Vec<_>>();
        if !upload_items.is_empty() {
            let remote_paths = upload_items
                .iter()
                .map(|item| required_remote_path(&item.remote_path))
                .collect::<AppResult<Vec<_>>>()?;
            let lease = self
                .cached_sftp_session(session, all_sessions, secrets)
                .await?;
            let sftp = lease.entry.sftp.lock().await;
            let exists_flags = check_remote_paths_exist_batched(&sftp, &remote_paths)
                .await
                .inspect_err(|_| {
                    self.cache.remove_key_if_entry(&lease.key, &lease.entry);
                })?;
            for ((item, remote_path), exists) in
                upload_items.into_iter().zip(remote_paths).zip(exists_flags)
            {
                if exists {
                    conflicts.push(TransferConflict {
                        direction: item.direction,
                        path: remote_path,
                    });
                }
            }
        }

        for item in items
            .iter()
            .filter(|item| item.direction == TransferDirection::Download)
        {
            let local_path = PathBuf::from(required_path(&item.local_path)?);
            if local_path.exists() {
                conflicts.push(TransferConflict {
                    direction: item.direction,
                    path: local_path.to_string_lossy().into_owned(),
                });
            }
        }

        Ok(conflicts)
    }

    async fn cached_sftp_session(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
    ) -> AppResult<CachedSftpLease> {
        self.cached_sftp_session_in_lane(session, all_sessions, secrets, SftpCacheLane::Browse)
            .await
    }

    async fn cached_sftp_session_in_lane(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        lane: SftpCacheLane,
    ) -> AppResult<CachedSftpLease> {
        let execution =
            build_ssh_command_execution(session, all_sessions, "true".to_string(), secrets)?;
        let key = lane.cache_key(&execution);
        let metadata = SftpSessionMetadata::from_execution(&execution);
        self.cache.prune_if_due();
        match lane {
            SftpCacheLane::Browse => {
                if let Some((entry, eviction_epoch)) = self.cache.get_browse(&key) {
                    if let Err(error) = entry._connection.verify_host_keys() {
                        self.cache.remove_key_if_entry(&key, &entry);
                        return Err(error);
                    }
                    entry.touch();
                    return Ok(CachedSftpLease {
                        key,
                        entry,
                        eviction_epoch,
                        needs_liveness_probe: false,
                    });
                }

                let eviction_epoch = self.cache.eviction_epoch();
                let entry = Arc::new(CachedSftpSession::new(
                    metadata,
                    connect_sftp_execution(execution).await?,
                ));
                self.cache.insert_browse(key.clone(), Arc::clone(&entry));
                Ok(CachedSftpLease {
                    key,
                    entry,
                    eviction_epoch,
                    needs_liveness_probe: false,
                })
            }
            SftpCacheLane::BulkTransfer => {
                let (idle_entry, eviction_epoch) = self.cache.take_idle_bulk(&key);
                if let Some(entry) = idle_entry {
                    entry._connection.verify_host_keys()?;
                    let needs_liveness_probe =
                        !should_skip_sftp_liveness_probe(entry.last_used(), Instant::now());
                    entry.touch();
                    return Ok(CachedSftpLease {
                        key,
                        entry,
                        eviction_epoch,
                        needs_liveness_probe,
                    });
                }

                let entry = Arc::new(CachedSftpSession::new(
                    metadata,
                    connect_sftp_execution(execution).await?,
                ));
                Ok(CachedSftpLease {
                    key,
                    entry,
                    eviction_epoch,
                    needs_liveness_probe: false,
                })
            }
        }
    }

    async fn cached_sftp_session_for_transfer(
        &self,
        session: &SavedSession,
        all_sessions: &[SavedSession],
        secrets: &dyn SshCommandSecretResolver,
        control: Option<&TransferRunControl>,
    ) -> AppResult<CachedSftpLease> {
        for attempt in 0..SFTP_TRANSFER_CONNECT_MAX_ATTEMPTS {
            transfer_checkpoint(control).await?;
            let lease = match self
                .cached_sftp_session_in_lane(
                    session,
                    all_sessions,
                    secrets,
                    SftpCacheLane::BulkTransfer,
                )
                .await
            {
                Ok(lease) => lease,
                Err(error)
                    if attempt + 1 < SFTP_TRANSFER_CONNECT_MAX_ATTEMPTS
                        && should_retry_cached_transfer_session_error(&error) =>
                {
                    sleep_transfer_retry_delay(attempt).await;
                    continue;
                }
                Err(error) => return Err(error),
            };

            if !lease.needs_liveness_probe {
                lease.entry.touch();
                return Ok(lease);
            }

            let probe_result = {
                let sftp = lease.entry.sftp.lock().await;
                sftp.try_exists("/")
                    .await
                    .map_err(|error| AppError::sftp(error.to_string()))
            };
            match probe_result {
                Ok(_) => {
                    *lease.entry.publisher.lock().await = None;
                    lease.entry.touch();
                    return Ok(lease);
                }
                Err(error) => {
                    drop(lease);
                    if attempt + 1 < SFTP_TRANSFER_CONNECT_MAX_ATTEMPTS
                        && should_retry_cached_transfer_session_error(&error)
                    {
                        sleep_transfer_retry_delay(attempt).await;
                        continue;
                    }
                    return Err(error);
                }
            }
        }
        unreachable!("cached transfer session retry loop must return")
    }
}

async fn retry_sftp_list<T, F, Fut>(mut operation: F) -> AppResult<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = AppResult<T>>,
{
    for attempt in 0..SFTP_LIST_MAX_ATTEMPTS {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(error)
                if attempt + 1 < SFTP_LIST_MAX_ATTEMPTS && should_retry_sftp_list_error(&error) =>
            {
                let multiplier = 1_u32 << attempt.min(2);
                tokio::time::sleep(SFTP_LIST_RETRY_DELAY.saturating_mul(multiplier)).await;
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("SFTP list retry loop must return")
}

async fn run_concurrent_workers<Fut>(
    workers: Vec<Fut>,
    publish_lock: &AsyncMutex<()>,
) -> AppResult<()>
where
    Fut: Future<Output = AppResult<()>>,
{
    let mut pending: Vec<Option<Pin<Box<Fut>>>> =
        workers.into_iter().map(|fut| Some(Box::pin(fut))).collect();
    let mut first_error: Option<AppError> = None;
    std::future::poll_fn(|cx| {
        let mut any_pending = false;
        for slot in &mut pending {
            let Some(fut) = slot.as_mut() else {
                continue;
            };
            match fut.as_mut().poll(cx) {
                Poll::Ready(Ok(())) => *slot = None,
                Poll::Ready(Err(error)) => {
                    *slot = None;
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
                Poll::Pending => any_pending = true,
            }
        }
        if first_error.is_some() && (!any_pending || publish_lock.try_lock().is_ok()) {
            pending.clear();
            return Poll::Ready(Err(first_error.take().expect("checked first_error")));
        }
        if any_pending {
            Poll::Pending
        } else {
            Poll::Ready(Ok(()))
        }
    })
    .await
}

struct ParallelProgressTracker<'a, F> {
    shared_transferred: AtomicU64,
    total_bytes: Option<u64>,
    progress_lock: Mutex<&'a mut F>,
}

impl<'a, F: FnMut(TransferProgressUpdate) -> AppResult<()>> ParallelProgressTracker<'a, F> {
    fn new(initial_transferred: u64, total_bytes: Option<u64>, on_progress: &'a mut F) -> Self {
        Self {
            shared_transferred: AtomicU64::new(initial_transferred),
            total_bytes,
            progress_lock: Mutex::new(on_progress),
        }
    }

    fn report_delta(&self, delta: u64) -> AppResult<()> {
        if delta == 0 {
            return Ok(());
        }
        let total = self
            .shared_transferred
            .fetch_add(delta, Ordering::SeqCst)
            .saturating_add(delta);
        let mut cb = self
            .progress_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (cb)(progress_update(total, self.total_bytes))
    }

    fn total_transferred(&self) -> u64 {
        self.shared_transferred.load(Ordering::SeqCst)
    }
}

#[allow(clippy::too_many_arguments)]
async fn upload_directory_files_parallel<F>(
    sftps: &[&RusshSftpSession],
    publisher: &RemotePublisher,
    files: &[(PathBuf, String)],
    conflict_policy: TransferConflictPolicy,
    initial_transferred: u64,
    control: Option<&TransferRunControl>,
    created_dirs: &HashSet<String>,
    on_progress: &mut F,
) -> AppResult<u64>
where
    F: FnMut(TransferProgressUpdate) -> AppResult<()>,
{
    let next_index = AtomicUsize::new(0);
    let abort = AtomicBool::new(false);
    let tracker = ParallelProgressTracker::new(initial_transferred, None, on_progress);
    let publish_lock = AsyncMutex::new(());

    let workers = sftps
        .iter()
        .map(|sftp| {
            let mut worker_dirs = created_dirs.clone();
            let (next_index, abort, tracker, publish_lock) =
                (&next_index, &abort, &tracker, &publish_lock);
            async move {
                while !abort.load(Ordering::SeqCst) {
                    let Some((local_file, remote_file)) =
                        files.get(next_index.fetch_add(1, Ordering::SeqCst))
                    else {
                        break;
                    };
                    let mut file_reported = 0_u64;
                    let mut worker_progress = |update: TransferProgressUpdate| {
                        let delta = update.transferred_bytes.saturating_sub(file_reported);
                        file_reported = update.transferred_bytes;
                        tracker.report_delta(delta)
                    };
                    if let Err(error) = upload_file_with_dir_cache(
                        sftp,
                        publisher,
                        local_file,
                        remote_file,
                        conflict_policy,
                        0,
                        control,
                        Some(&mut worker_dirs),
                        Some(publish_lock),
                        &mut worker_progress,
                    )
                    .await
                    {
                        abort.store(true, Ordering::SeqCst);
                        return Err(error);
                    }
                }
                Ok(())
            }
        })
        .collect::<Vec<_>>();

    run_concurrent_workers(workers, &publish_lock).await?;
    Ok(tracker.total_transferred())
}

#[allow(clippy::too_many_arguments)]
async fn download_directory_files_parallel<F>(
    sftps: &[&RusshSftpSession],
    files: &[(String, PathBuf)],
    known_total_bytes: Option<u64>,
    conflict_policy: TransferConflictPolicy,
    initial_transferred: u64,
    control: Option<&TransferRunControl>,
    on_progress: &mut F,
) -> AppResult<u64>
where
    F: FnMut(TransferProgressUpdate) -> AppResult<()>,
{
    let total_bytes = known_total_bytes.map(|bytes| initial_transferred.saturating_add(bytes));
    if let Some(total_bytes) = total_bytes {
        on_progress(progress_update(initial_transferred, Some(total_bytes)))?;
    }
    let next_index = AtomicUsize::new(0);
    let abort = AtomicBool::new(false);
    let tracker = ParallelProgressTracker::new(initial_transferred, total_bytes, on_progress);
    let publish_lock = AsyncMutex::new(());

    let workers = sftps
        .iter()
        .map(|sftp| {
            let (next_index, abort, tracker, publish_lock) =
                (&next_index, &abort, &tracker, &publish_lock);
            async move {
                while !abort.load(Ordering::SeqCst) {
                    let Some((remote_file, local_file)) =
                        files.get(next_index.fetch_add(1, Ordering::SeqCst))
                    else {
                        break;
                    };
                    let mut file_reported = 0_u64;
                    let mut worker_progress = |update: TransferProgressUpdate| {
                        let delta = update.transferred_bytes.saturating_sub(file_reported);
                        file_reported = update.transferred_bytes;
                        tracker.report_delta(delta)
                    };
                    if let Err(error) = download_file_with_publish_lock(
                        sftp,
                        remote_file,
                        local_file,
                        conflict_policy,
                        0,
                        control,
                        Some(publish_lock),
                        &mut worker_progress,
                    )
                    .await
                    {
                        abort.store(true, Ordering::SeqCst);
                        return Err(error);
                    }
                }
                Ok(())
            }
        })
        .collect::<Vec<_>>();

    run_concurrent_workers(workers, &publish_lock).await?;
    Ok(tracker.total_transferred())
}

async fn ensure_remote_parent_dir(
    sftp: &RusshSftpSession,
    remote_path: &str,
    created_dirs: Option<&mut HashSet<String>>,
) -> AppResult<()> {
    if let Some(parent) = remote_parent_path(remote_path) {
        if let Some(created_dirs) = created_dirs {
            create_remote_dir_all_cached(sftp, &parent, created_dirs).await?;
        } else {
            create_remote_dir_all(sftp, &parent).await?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn upload_file<F: FnMut(TransferProgressUpdate) -> AppResult<()>>(
    sftp: &RusshSftpSession,
    publisher: &RemotePublisher,
    local_path: &Path,
    remote_path: &str,
    conflict_policy: TransferConflictPolicy,
    transferred: u64,
    control: Option<&TransferRunControl>,
    on_progress: &mut F,
) -> AppResult<u64> {
    upload_file_with_dir_cache(
        sftp,
        publisher,
        local_path,
        remote_path,
        conflict_policy,
        transferred,
        control,
        None,
        None,
        on_progress,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn upload_file_with_dir_cache<F>(
    sftp: &RusshSftpSession,
    publisher: &RemotePublisher,
    local_path: &Path,
    remote_path: &str,
    conflict_policy: TransferConflictPolicy,
    mut transferred: u64,
    control: Option<&TransferRunControl>,
    created_dirs: Option<&mut HashSet<String>>,
    publish_lock: Option<&AsyncMutex<()>>,
    on_progress: &mut F,
) -> AppResult<u64>
where
    F: FnMut(TransferProgressUpdate) -> AppResult<()>,
{
    transfer_checkpoint(control).await?;
    let mut local = fs::File::open(local_path).await?;
    ensure_remote_parent_dir(sftp, remote_path, created_dirs).await?;
    let before = local.metadata().await?;
    let file_size = before.len();
    if matches!(conflict_policy, TransferConflictPolicy::Skip)
        && sftp.try_exists(remote_path).await.map_err(sftp_error)?
    {
        transferred = transferred.saturating_add(file_size);
        on_progress(progress_update(transferred, None))?;
        return Ok(transferred);
    }
    publisher
        .check_overwrite(sftp, remote_path, conflict_policy)
        .await?;
    let (partial, mut remote) = remote_partial(sftp, remote_path).await?;
    let start = transferred;
    let result = async {
        let preserved_mode =
            preserve_remote_overwrite_metadata(sftp, &partial, remote_path, conflict_policy)
                .await?;
        let mut buffer = vec![0_u8; TRANSFER_BUFFER_SIZE];
        loop {
            transfer_checkpoint(control).await?;
            let read = local.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            transfer_checkpoint(control).await?;
            let last_activity = Arc::new(Mutex::new(Instant::now()));
            await_transfer_io(
                async {
                    remote
                        .write_all(&buffer[..read])
                        .await
                        .map_err(|error| AppError::sftp(error.to_string()))
                },
                control,
                last_activity,
                SFTP_TRANSFER_STALL_TIMEOUT,
            )
            .await?;
            transferred = transferred.saturating_add(read as u64);
            on_progress(progress_update(transferred, None))?;
        }
        let copied = transferred - start;
        validate_local_source(&before, &local.metadata().await?, copied)?;
        validate_local_source(&before, &fs::metadata(local_path).await?, copied)?;
        finish_remote_partial(&mut remote, copied, control).await?;
        if preserved_mode.is_some_and(|mode| mode & 0o7000 != 0) {
            preserve_remote_overwrite_metadata(sftp, &partial, remote_path, conflict_policy)
                .await?;
        }
        let _publish_mutex_guard = match publish_lock {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        transfer_checkpoint(control).await?;
        let _publish_guard = control.map(TransferRunControl::begin_publish).transpose()?;
        publisher
            .publish(sftp, &partial, remote_path, conflict_policy)
            .await?;
        Ok(transferred)
    }
    .await;
    drop(remote);
    if result.as_ref().is_err_and(|error| !outcome_unknown(error)) {
        let _ = sftp.remove_file(partial).await;
    }
    result
}

async fn finish_remote_partial(
    remote: &mut SftpFile,
    copied: u64,
    control: Option<&TransferRunControl>,
) -> AppResult<()> {
    await_transfer_io(
        async {
            remote
                .flush()
                .await
                .map_err(|e| AppError::sftp(e.to_string()))?;
            if remote.metadata().await.map_err(sftp_error)?.size != Some(copied) {
                return Err(AppError::sftp("临时文件长度不符，未发布目标文件"));
            }
            remote
                .shutdown()
                .await
                .map_err(|e| AppError::sftp(e.to_string()))
        },
        control,
        Arc::new(Mutex::new(Instant::now())),
        SFTP_TRANSFER_STALL_TIMEOUT,
    )
    .await
}

async fn download_file<F: FnMut(TransferProgressUpdate) -> AppResult<()>>(
    sftp: &RusshSftpSession,
    remote_path: &str,
    local_path: &Path,
    conflict_policy: TransferConflictPolicy,
    transferred: u64,
    control: Option<&TransferRunControl>,
    on_progress: &mut F,
) -> AppResult<u64> {
    download_file_with_publish_lock(
        sftp,
        remote_path,
        local_path,
        conflict_policy,
        transferred,
        control,
        None,
        on_progress,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn stream_remote_source_pipelined<W, F>(
    source_sftp: &RusshSftpSession,
    source: &mut SftpFile,
    source_path: &str,
    before: &FileAttributes,
    dest: &mut W,
    transferred: u64,
    control: Option<&TransferRunControl>,
    on_progress: &mut F,
) -> AppResult<(u64, u64)>
where
    W: AsyncWrite + Unpin,
    F: FnMut(TransferProgressUpdate) -> AppResult<()>,
{
    let start = transferred;
    let last_activity = Arc::new(Mutex::new(Instant::now()));
    let mut writer = TransferProgressWriter::new(
        dest,
        transferred,
        control,
        on_progress,
        last_activity.clone(),
    );
    await_transfer_io(
        async {
            source
                .read_to_writer_pipelined(&mut writer, SFTP_MAX_INFLIGHT_REQUESTS)
                .await
                .map_err(|error| AppError::sftp(error.to_string()))
        },
        control,
        last_activity,
        SFTP_TRANSFER_STALL_TIMEOUT,
    )
    .await?;
    let end_transferred = writer.transferred_bytes();
    drop(writer);
    let copied = end_transferred - start;
    validate_remote_source(
        before,
        &source.metadata().await.map_err(sftp_error)?,
        copied,
    )?;
    validate_remote_source(
        before,
        &source_sftp
            .metadata(source_path)
            .await
            .map_err(sftp_error)?,
        copied,
    )?;
    source
        .shutdown()
        .await
        .map_err(|e| AppError::sftp(e.to_string()))?;
    Ok((end_transferred, copied))
}

#[allow(clippy::too_many_arguments)]
async fn download_file_with_publish_lock<F>(
    sftp: &RusshSftpSession,
    remote_path: &str,
    local_path: &Path,
    conflict_policy: TransferConflictPolicy,
    mut transferred: u64,
    control: Option<&TransferRunControl>,
    publish_lock: Option<&AsyncMutex<()>>,
    on_progress: &mut F,
) -> AppResult<u64>
where
    F: FnMut(TransferProgressUpdate) -> AppResult<()>,
{
    transfer_checkpoint(control).await?;
    if let Some(parent) = local_path.parent() {
        fs::create_dir_all(parent).await?;
    }
    let mut remote = sftp
        .open(remote_path.to_string())
        .await
        .map_err(|error| AppError::sftp(error.to_string()))?;
    let before = remote.metadata().await.map_err(sftp_error)?;
    let remote_size = before.size;
    if let Some(remote_size) = remote_size {
        on_progress(progress_update(
            transferred,
            Some(transferred.saturating_add(remote_size)),
        ))?;
    }
    if matches!(conflict_policy, TransferConflictPolicy::Skip) && fs::try_exists(local_path).await?
    {
        transferred = transferred.saturating_add(remote_size.unwrap_or(0));
        on_progress(progress_update(transferred, Some(transferred)))?;
        return Ok(transferred);
    }
    let (partial, mut local) = local_partial(local_path).await?;
    let result = async {
        let (end_transferred, copied) = stream_remote_source_pipelined(
            sftp,
            &mut remote,
            remote_path,
            &before,
            &mut local,
            transferred,
            control,
            on_progress,
        )
        .await?;
        transfer_checkpoint(control).await?;
        local.flush().await?;
        local.sync_all().await?;
        if local.metadata().await?.len() != copied {
            return Err(AppError::sftp("临时文件长度不符，未发布目标文件"));
        }
        Ok(end_transferred)
    }
    .await;
    drop(local);
    let result = match result {
        Ok(transferred) => {
            async {
                let _publish_mutex_guard = match publish_lock {
                    Some(lock) => Some(lock.lock().await),
                    None => None,
                };
                transfer_checkpoint(control).await?;
                let _publish_guard = control.map(TransferRunControl::begin_publish).transpose()?;
                publish_local(&partial, local_path, conflict_policy).await?;
                Ok(transferred)
            }
            .await
        }
        Err(error) => Err(error),
    };
    if result.as_ref().is_err_and(|error| !outcome_unknown(error)) {
        let _ = fs::remove_file(partial).await;
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn copy_remote_file<F>(
    source_sftp: &RusshSftpSession,
    destination_sftp: &RusshSftpSession,
    publisher: &RemotePublisher,
    source_path: &str,
    destination_path: &str,
    conflict_policy: TransferConflictPolicy,
    mut transferred: u64,
    control: Option<&TransferRunControl>,
    created_dirs: Option<&mut HashSet<String>>,
    on_progress: &mut F,
) -> AppResult<u64>
where
    F: FnMut(TransferProgressUpdate) -> AppResult<()>,
{
    transfer_checkpoint(control).await?;
    ensure_remote_parent_dir(destination_sftp, destination_path, created_dirs).await?;
    let mut source = source_sftp
        .open(source_path.to_string())
        .await
        .map_err(|error| AppError::sftp(error.to_string()))?;
    let before = source.metadata().await.map_err(sftp_error)?;
    let remote_size = before.size;
    if let Some(remote_size) = remote_size {
        on_progress(progress_update(
            transferred,
            Some(transferred.saturating_add(remote_size)),
        ))?;
    }
    if matches!(conflict_policy, TransferConflictPolicy::Skip)
        && destination_sftp
            .try_exists(destination_path)
            .await
            .map_err(sftp_error)?
    {
        transferred = transferred.saturating_add(remote_size.unwrap_or(0));
        on_progress(progress_update(transferred, Some(transferred)))?;
        return Ok(transferred);
    }
    publisher
        .check_overwrite(destination_sftp, destination_path, conflict_policy)
        .await?;
    let (partial, mut destination) = remote_partial(destination_sftp, destination_path).await?;
    let result = async {
        let preserved_mode = preserve_remote_overwrite_metadata(
            destination_sftp,
            &partial,
            destination_path,
            conflict_policy,
        )
        .await?;
        let (end_transferred, copied) = stream_remote_source_pipelined(
            source_sftp,
            &mut source,
            source_path,
            &before,
            &mut destination,
            transferred,
            control,
            on_progress,
        )
        .await?;
        finish_remote_partial(&mut destination, copied, control).await?;
        if preserved_mode.is_some_and(|mode| mode & 0o7000 != 0) {
            preserve_remote_overwrite_metadata(
                destination_sftp,
                &partial,
                destination_path,
                conflict_policy,
            )
            .await?;
        }
        transfer_checkpoint(control).await?;
        let _publish_guard = control.map(TransferRunControl::begin_publish).transpose()?;
        publisher
            .publish(
                destination_sftp,
                &partial,
                destination_path,
                conflict_policy,
            )
            .await?;
        Ok(end_transferred)
    }
    .await;
    drop(destination);
    if result.as_ref().is_err_and(|error| !outcome_unknown(error)) {
        let _ = destination_sftp.remove_file(partial).await;
    }
    result
}

async fn remove_remote_dir_recursive(sftp: &RusshSftpSession, root: &str) -> AppResult<()> {
    let mut stack = vec![root.to_string()];
    let mut directories = vec![root.to_string()];
    while let Some(path) = stack.pop() {
        let entries = sftp
            .read_dir(path.clone())
            .await
            .map_err(|error| AppError::sftp(error.to_string()))?;
        for entry in entries {
            let entry_path = entry.path();
            if entry.metadata().file_type().is_dir() {
                directories.push(entry_path.clone());
                stack.push(entry_path);
            } else {
                sftp.remove_file(entry_path)
                    .await
                    .map_err(|error| AppError::sftp(error.to_string()))?;
            }
        }
    }

    for directory in directories.into_iter().rev() {
        sftp.remove_dir(directory)
            .await
            .map_err(|error| AppError::sftp(error.to_string()))?;
    }
    Ok(())
}

/// Batch-checks existence of normalized remote paths by grouping them per unique
/// parent directory and issuing a single `read_dir` per directory instead of one
/// `try_exists` RTT per path. Falls back to `try_exists` for any parent whose
/// listing is denied or for paths without a clean parent/name split.
async fn check_remote_paths_exist_batched(
    sftp: &RusshSftpSession,
    normalized_paths: &[String],
) -> AppResult<Vec<bool>> {
    use russh_sftp::{client::error::Error as SftpError, protocol::StatusCode};

    let mut exists = vec![false; normalized_paths.len()];
    let mut by_parent: HashMap<String, Vec<(usize, String)>> = HashMap::new();
    let mut direct_fallback: Vec<usize> = Vec::new();

    for (index, path) in normalized_paths.iter().enumerate() {
        let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        if let Some(parent) = remote_parent_path(path) {
            if !name.is_empty() && name != "." && name != ".." {
                by_parent
                    .entry(parent)
                    .or_default()
                    .push((index, name.to_string()));
                continue;
            }
        }
        direct_fallback.push(index);
    }

    for (parent, children) in by_parent {
        match sftp.read_dir(parent).await {
            Ok(entries) => {
                let existing_names: HashSet<String> =
                    entries.map(|entry| entry.file_name()).collect();
                for (index, name) in children {
                    exists[index] = existing_names.contains(&name);
                }
            }
            Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {}
            Err(_) => {
                for (index, _) in children {
                    direct_fallback.push(index);
                }
            }
        }
    }

    for index in direct_fallback {
        exists[index] = sftp
            .try_exists(normalized_paths[index].clone())
            .await
            .map_err(|error| AppError::sftp(error.to_string()))?;
    }

    Ok(exists)
}

fn record_remote_dir_ancestors(created_dirs: &mut HashSet<String>, path: &str) {
    let mut current = String::new();
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        current.push('/');
        current.push_str(segment);
        created_dirs.insert(current.clone());
    }
}

async fn create_remote_dir_all(sftp: &RusshSftpSession, path: &str) -> AppResult<()> {
    let mut visited = HashSet::new();
    create_remote_dir_all_cached(sftp, path, &mut visited).await
}

async fn create_remote_dir_all_cached(
    sftp: &RusshSftpSession,
    path: &str,
    created_dirs: &mut HashSet<String>,
) -> AppResult<()> {
    if created_dirs.contains(path) {
        return Ok(());
    }
    let mut current = String::new();
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        current.push('/');
        current.push_str(segment);
        if created_dirs.contains(&current) {
            continue;
        }
        if !sftp
            .try_exists(current.clone())
            .await
            .map_err(|error| AppError::sftp(error.to_string()))?
        {
            sftp.create_dir(current.clone())
                .await
                .map_err(|error| AppError::sftp(error.to_string()))?;
        }
        created_dirs.insert(current.clone());
    }
    Ok(())
}

async fn ensure_remote_directory(sftp: &RusshSftpSession, path: &str) -> AppResult<()> {
    match sftp.create_dir(path.to_string()).await {
        Ok(()) => Ok(()),
        Err(error) if is_already_exists_error(&error.to_string()) => Ok(()),
        Err(error) => Err(AppError::sftp(error.to_string())),
    }
}

async fn prepare_remote_directory_root(
    sftp: &RusshSftpSession,
    remote_path: &str,
    conflict_policy: TransferConflictPolicy,
) -> AppResult<Option<String>> {
    match conflict_policy {
        TransferConflictPolicy::Overwrite => {
            create_remote_dir_all(sftp, remote_path).await?;
            Ok(Some(remote_path.to_string()))
        }
        TransferConflictPolicy::Skip => match sftp.create_dir(remote_path.to_string()).await {
            Ok(()) => Ok(Some(remote_path.to_string())),
            Err(error) if is_already_exists_error(&error.to_string()) => Ok(None),
            Err(error) => Err(AppError::sftp(error.to_string())),
        },
        TransferConflictPolicy::Rename => {
            for candidate in remote_conflict_candidates(remote_path).take(1000) {
                match sftp.create_dir(candidate.clone()).await {
                    Ok(()) => return Ok(Some(candidate)),
                    Err(error) if is_already_exists_error(&error.to_string()) => continue,
                    Err(error) => return Err(AppError::sftp(error.to_string())),
                }
            }
            Err(AppError::sftp(format!(
                "无法为远程目录生成不冲突的名称: {remote_path}"
            )))
        }
    }
}

async fn prepare_local_directory_root(
    local_path: &Path,
    conflict_policy: TransferConflictPolicy,
) -> AppResult<Option<PathBuf>> {
    match conflict_policy {
        TransferConflictPolicy::Overwrite => {
            fs::create_dir_all(local_path).await?;
            Ok(Some(local_path.to_path_buf()))
        }
        TransferConflictPolicy::Skip if fs::try_exists(local_path).await? => Ok(None),
        TransferConflictPolicy::Skip => {
            fs::create_dir_all(local_path).await?;
            Ok(Some(local_path.to_path_buf()))
        }
        TransferConflictPolicy::Rename => {
            for candidate in local_conflict_candidates(local_path).take(1000) {
                match fs::create_dir(&candidate).await {
                    Ok(()) => return Ok(Some(candidate)),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error.into()),
                }
            }
            Err(AppError::sftp(format!(
                "无法为本地目录生成不冲突的名称: {}",
                local_path.display()
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        collections::{HashMap, HashSet},
        io::ErrorKind,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Mutex as StdMutex,
        },
        time::Duration,
    };

    use russh_sftp::protocol::{
        Attrs, Data, File, Handle, Name, OpenFlags, Packet, Status, StatusCode, Version,
    };
    use tokio::io::AsyncWriteExt;

    use super::{
        await_transfer_io, bulk_transfer_sftp_config, delete_local_path, rename_local_path,
        retry_transfer_connection, should_retry_cached_transfer_session_error,
        should_retry_sftp_list_error, should_retry_transfer_connect_error,
        validate_destructive_local_path, FileAttributes, RemotePublisher, RusshSftpSession,
        SftpCacheLane, SftpSessionMetadata, TransferProgressUpdate, TransferProgressWriter,
        SFTP_MAX_INFLIGHT_REQUESTS, SFTP_PUBLISH_OUTCOME_UNKNOWN,
    };
    use crate::{
        error::{AppError, AppResult},
        models::{
            session::{AuthMode, SavedSession, SessionType, SshOptions},
            sftp::TransferConflictPolicy,
        },
        services::{
            ssh_command_service::{build_ssh_command_execution, SshCommandSecretResolver},
            transfer_queue::TransferRunControl,
        },
    };

    struct CacheTestSecrets;

    impl SshCommandSecretResolver for CacheTestSecrets {
        fn secret_for(&self, credential_ref: &str) -> AppResult<String> {
            Ok(format!("test-only-{credential_ref}"))
        }
    }

    fn cache_test_session(id: &str) -> SavedSession {
        SavedSession {
            id: id.to_string(),
            name: id.to_string(),
            session_type: SessionType::Ssh,
            group_id: None,
            host: format!("{id}.example.test"),
            port: 22,
            username: "test".to_string(),
            auth_mode: AuthMode::Password,
            credential_ref: Some(format!("credential:{id}")),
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

    fn ok_status(id: u32) -> Status {
        Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        }
    }

    async fn spawn_sftp<H>(handler: H, bulk: bool) -> RusshSftpSession
    where
        H: russh_sftp::server::Handler + Send + 'static,
    {
        let (client, peer) = tokio::io::duplex(65536);
        russh_sftp::server::run(peer, handler).await;
        if bulk {
            RusshSftpSession::new_with_config(client, bulk_transfer_sftp_config())
                .await
                .unwrap()
        } else {
            RusshSftpSession::new(client).await.unwrap()
        }
    }

    #[tokio::test]
    async fn publisher_max_sessions_denial_uses_one_independent_connection_attempt() {
        let attempts = Cell::new(0);
        let denied = AppError::ssh(
            russh::Error::ChannelOpenFailure(russh::ChannelOpenFailure::ConnectFailed).to_string(),
        );
        let result = super::publisher_with_channel_fallback(Err(denied), || async {
            attempts.set(attempts.get() + 1);
            Ok("one raw publisher channel")
        })
        .await
        .unwrap();
        assert_eq!(result, "one raw publisher channel");
        assert_eq!(attempts.get(), 1);

        let denied = AppError::ssh(
            russh::Error::ChannelOpenFailure(russh::ChannelOpenFailure::ResourceShortage)
                .to_string(),
        );
        let failed =
            super::publisher_with_channel_fallback::<(), _, _>(Err(denied.clone()), || async {
                attempts.set(attempts.get() + 1);
                Err(denied.clone())
            })
            .await;
        assert_eq!(failed, Err(denied));
        assert_eq!(
            attempts.get(),
            2,
            "fallback failure must not retry connections or publication"
        );
    }

    #[tokio::test]
    async fn publisher_never_falls_back_on_identity_auth_transport_or_publish_errors() {
        for error in [
            AppError::ssh("SSH 主机密钥校验失败"),
            AppError::credential("authentication failed"),
            AppError::ssh("Disconnected"),
            AppError::sftp("Failed to open channel (ConnectFailed)"),
            AppError::sftp(SFTP_PUBLISH_OUTCOME_UNKNOWN),
            AppError::ssh(
                russh::Error::ChannelOpenFailure(russh::ChannelOpenFailure::UnknownChannelType)
                    .to_string(),
            ),
        ] {
            let result =
                super::publisher_with_channel_fallback::<(), _, _>(Err(error.clone()), || async {
                    panic!("non-channel error must not open another connection")
                })
                .await;
            assert_eq!(result, Err(error));
        }
        assert_eq!(
            super::publisher_with_channel_fallback(Ok(7), || async {
                panic!("working shared channel must be reused")
            })
            .await
            .unwrap(),
            7
        );
    }

    #[test]
    fn sftp_cache_lanes_isolate_bulk_from_browse_and_preserve_reuse() {
        let session = cache_test_session("target");
        let execution =
            build_ssh_command_execution(&session, &[], "true".to_string(), &CacheTestSecrets)
                .unwrap();
        let browse = SftpCacheLane::Browse.cache_key(&execution);
        let bulk = SftpCacheLane::BulkTransfer.cache_key(&execution);
        assert_ne!(browse, bulk);
        assert_eq!(browse, SftpCacheLane::Browse.cache_key(&execution));
        assert_eq!(bulk, SftpCacheLane::BulkTransfer.cache_key(&execution));
    }

    #[test]
    fn sftp_cache_lanes_track_jump_configuration_and_credential_invalidation() {
        let mut target = cache_test_session("target");
        target.ssh_options = Some(SshOptions {
            jump_hosts: vec!["jump".to_string()],
            ..SshOptions::default()
        });
        let jump = cache_test_session("jump");
        let build = |jump: &SavedSession| {
            build_ssh_command_execution(
                &target,
                std::slice::from_ref(jump),
                "true".to_string(),
                &CacheTestSecrets,
            )
            .unwrap()
        };
        let execution = build(&jump);
        let mut changed_host = jump.clone();
        changed_host.host = "other.example.test".to_string();
        let mut changed_version = jump.clone();
        changed_version.updated_at_ms += 1;
        let mut changed_credential = jump.clone();
        changed_credential.credential_ref = Some("credential:new-jump".to_string());

        for lane in [SftpCacheLane::Browse, SftpCacheLane::BulkTransfer] {
            let key = lane.cache_key(&execution);
            for changed in [&changed_host, &changed_version, &changed_credential] {
                assert_ne!(key, lane.cache_key(&build(changed)));
            }
        }
        let metadata = SftpSessionMetadata::from_execution(&execution);
        assert!(metadata.matches_session_id("target"));
        assert!(metadata.matches_session_id("jump"));
        assert!(metadata.matches_credential_ref("credential:target"));
        assert!(metadata.matches_credential_ref("credential:jump"));
    }

    #[test]
    fn retries_only_transient_ssh_and_sftp_directory_errors() {
        assert!(should_retry_sftp_list_error(&AppError::ssh(
            "connection reset"
        )));
        assert!(should_retry_sftp_list_error(&AppError::sftp(
            "channel closed"
        )));
        for error in [
            AppError::credential("invalid password"),
            AppError::validation("invalid path"),
            AppError::sftp("permission denied"),
        ] {
            assert!(!should_retry_sftp_list_error(&error));
        }
    }

    #[test]
    fn retries_only_closed_or_reset_cached_transfer_sessions() {
        for message in [
            "session closed",
            "session is closed",
            "channel closed",
            "channel is closed",
            "connection closed",
            "connection reset by peer",
            "connection timed out (os error 10060)",
            "unexpected EOF",
            "broken pipe",
        ] {
            assert!(should_retry_cached_transfer_session_error(&AppError::sftp(
                message
            )));
        }
        assert!(should_retry_cached_transfer_session_error(&AppError::ssh(
            "由于目标计算机积极拒绝，无法连接。 (os error 10061)",
        )));
        for error in [
            AppError::sftp("permission denied"),
            AppError::credential("invalid password"),
        ] {
            assert!(!should_retry_cached_transfer_session_error(&error));
        }
    }

    #[test]
    fn retries_only_refused_or_timed_out_transfer_connections() {
        for message in [
            "由于目标计算机积极拒绝，无法连接。 (os error 10061)",
            "由于连接方在一段时间后没有正确答复，连接尝试失败。 (os error 10060)",
            "Connection refused",
            "connection timed out",
        ] {
            assert!(should_retry_transfer_connect_error(&AppError::ssh(message)));
        }
        for error in [
            AppError::ssh("authentication failed"),
            AppError::credential("invalid password"),
        ] {
            assert!(!should_retry_transfer_connect_error(&error));
        }
    }

    #[tokio::test]
    async fn retries_refused_transfer_connection_until_success() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let result = retry_transfer_connection(None, 5, Duration::ZERO, {
            let attempts = Arc::clone(&attempts);
            move || {
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    if attempt < 2 {
                        Err(AppError::ssh("connection refused"))
                    } else {
                        Ok("connected")
                    }
                }
            }
        })
        .await
        .expect("third connection attempt should succeed");

        assert_eq!(result, "connected");
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn retries_timed_out_transfer_connection_until_success() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let result = retry_transfer_connection(None, 3, Duration::ZERO, {
            let attempts = Arc::clone(&attempts);
            move || {
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    if attempt == 0 {
                        Err(AppError::ssh("connection timed out (os error 10060)"))
                    } else {
                        Ok("connected")
                    }
                }
            }
        })
        .await
        .expect("second connection attempt should succeed");

        assert_eq!(result, "connected");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn does_not_retry_non_transient_transfer_connection_error() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let error = retry_transfer_connection(None, 5, Duration::ZERO, {
            let attempts = Arc::clone(&attempts);
            move || {
                attempts.fetch_add(1, Ordering::SeqCst);
                async { Err::<(), _>(AppError::credential("invalid password")) }
            }
        })
        .await
        .expect_err("credential error should fail immediately");

        assert!(matches!(error, AppError::Credential(_)));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn bulk_transfer_config_uses_a_large_sftp_request_window() {
        let config = bulk_transfer_sftp_config();
        assert_eq!(config.max_concurrent_writes, SFTP_MAX_INFLIGHT_REQUESTS);
        assert_eq!(config.max_concurrent_writes, 64);
    }

    #[tokio::test]
    async fn pipelined_writer_preserves_pause_resume_and_cancel() {
        let control = TransferRunControl::new();
        let mut output = tokio::io::sink();
        let mut updates = Vec::new();
        let mut on_progress = |update: TransferProgressUpdate| {
            updates.push(update.transferred_bytes);
            Ok(())
        };

        control.pause();
        let mut writer = TransferProgressWriter::new(
            &mut output,
            0,
            Some(&control),
            &mut on_progress,
            Arc::new(StdMutex::new(std::time::Instant::now())),
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(10), writer.write_all(b"abc"))
                .await
                .is_err()
        );

        control.resume();
        writer.write_all(b"abc").await.expect("transfer resumes");
        control.cancel();
        let error = writer
            .write_all(b"d")
            .await
            .expect_err("cancelled transfer stops before another write");
        assert_eq!(error.kind(), ErrorKind::Interrupted);
        drop(writer);
        assert_eq!(updates, vec![3]);
    }

    #[tokio::test]
    async fn stalled_transfer_can_be_cancelled_without_waiting_for_timeout() {
        let control = TransferRunControl::new();
        let cancel = control.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            cancel.cancel();
        });

        let error = await_transfer_io(
            std::future::pending::<AppResult<()>>(),
            Some(&control),
            Arc::new(StdMutex::new(std::time::Instant::now())),
            Duration::from_secs(10),
        )
        .await
        .expect_err("cancel should interrupt stalled remote I/O");

        assert!(error.to_string().contains("取消"));
    }

    #[tokio::test]
    async fn stalled_transfer_fails_after_inactivity_timeout() {
        let error = await_transfer_io(
            std::future::pending::<AppResult<()>>(),
            None,
            Arc::new(StdMutex::new(std::time::Instant::now())),
            Duration::from_millis(10),
        )
        .await
        .expect_err("stalled remote I/O should time out");

        assert!(error.to_string().contains("长时间无响应"));
    }

    #[tokio::test]
    async fn renames_and_deletes_local_files_and_directories() {
        let root =
            std::env::temp_dir().join(format!("zterm-local-file-ops-{}", uuid::Uuid::new_v4()));
        let original = root.join("original.txt");
        let renamed = root.join("renamed.txt");
        let directory = root.join("nested");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        tokio::fs::write(&original, b"data").await.unwrap();
        tokio::fs::write(directory.join("child.txt"), b"data")
            .await
            .unwrap();

        rename_local_path(&original.to_string_lossy(), &renamed.to_string_lossy())
            .await
            .expect("rename local file");
        assert!(!original.exists());
        assert!(renamed.exists());

        delete_local_path(&renamed.to_string_lossy(), false)
            .await
            .expect("delete local file");
        assert!(!renamed.exists());
        assert!(delete_local_path(&directory.to_string_lossy(), false)
            .await
            .is_err());
        delete_local_path(&directory.to_string_lossy(), true)
            .await
            .expect("delete local directory recursively");
        assert!(!directory.exists());

        tokio::fs::remove_dir(root).await.expect("remove test root");
    }

    #[test]
    fn rejects_local_root_paths() {
        #[cfg(windows)]
        let root = r"C:\";
        #[cfg(not(windows))]
        let root = "/";
        assert!(validate_destructive_local_path(root).is_err());
        assert!(validate_destructive_local_path("relative/file.txt").is_err());
    }

    #[tokio::test]
    async fn batched_conflict_check_reads_each_parent_directory_once_and_falls_back_on_denied() {
        #[derive(Clone, Default)]
        struct BatchCheckServer {
            dirs: Arc<StdMutex<HashMap<String, Vec<String>>>>,
            denied_dirs: Arc<StdMutex<HashSet<String>>>,
            existing_paths: Arc<StdMutex<HashSet<String>>>,
            opendir_calls: Arc<AtomicUsize>,
            stat_calls: Arc<AtomicUsize>,
            dir_cursors: Arc<StdMutex<HashMap<String, bool>>>,
        }

        impl russh_sftp::server::Handler for BatchCheckServer {
            type Error = StatusCode;
            fn unimplemented(&self) -> Self::Error {
                StatusCode::OpUnsupported
            }
            async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
                self.opendir_calls.fetch_add(1, Ordering::SeqCst);
                if self.denied_dirs.lock().unwrap().contains(&path) {
                    return Err(StatusCode::PermissionDenied);
                }
                if !self.dirs.lock().unwrap().contains_key(&path) {
                    return Err(StatusCode::NoSuchFile);
                }
                let handle = format!("dir:{id}:{path}");
                self.dir_cursors
                    .lock()
                    .unwrap()
                    .insert(handle.clone(), false);
                Ok(Handle { id, handle })
            }
            async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
                let mut cursors = self.dir_cursors.lock().unwrap();
                let consumed = cursors.get_mut(&handle).ok_or(StatusCode::Failure)?;
                if *consumed {
                    return Err(StatusCode::Eof);
                }
                *consumed = true;
                let path = handle.splitn(3, ':').nth(2).unwrap_or("");
                let names = self
                    .dirs
                    .lock()
                    .unwrap()
                    .get(path)
                    .cloned()
                    .unwrap_or_default();
                Ok(Name {
                    id,
                    files: names.into_iter().map(File::dummy).collect(),
                })
            }
            async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
                self.stat_calls.fetch_add(1, Ordering::SeqCst);
                if self.existing_paths.lock().unwrap().contains(&path) {
                    Ok(Attrs {
                        id,
                        attrs: FileAttributes::default(),
                    })
                } else {
                    Err(StatusCode::NoSuchFile)
                }
            }
            async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
                self.stat(id, path).await
            }
            async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
                self.dir_cursors.lock().unwrap().remove(&handle);
                Ok(ok_status(id))
            }
        }

        let server = BatchCheckServer::default();
        {
            let mut dirs = server.dirs.lock().unwrap();
            dirs.insert("/dir_a".into(), vec!["a0.txt".into(), "a2.txt".into()]);
            dirs.insert("/dir_b".into(), vec!["b1.txt".into()]);
        }
        server.denied_dirs.lock().unwrap().insert("/secret".into());
        server
            .existing_paths
            .lock()
            .unwrap()
            .insert("/secret/hidden.txt".into());

        let sftp = spawn_sftp(server.clone(), false).await;
        let paths = [
            "/dir_a/a0.txt",
            "/dir_a/a1.txt",
            "/dir_a/a2.txt",
            "/dir_b/b0.txt",
            "/dir_b/b1.txt",
            "/missing_dir/x.txt",
            "/missing_dir/y.txt",
            "/secret/hidden.txt",
            "/secret/absent.txt",
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();

        let results = super::check_remote_paths_exist_batched(&sftp, &paths)
            .await
            .expect("batched check should succeed");

        assert_eq!(
            results,
            vec![true, false, true, false, true, false, false, true, false]
        );
        assert_eq!(server.opendir_calls.load(Ordering::SeqCst), 4);
        assert_eq!(server.stat_calls.load(Ordering::SeqCst), 2);
        sftp.close().await.unwrap();
    }

    #[tokio::test]
    async fn cached_remote_dir_creation_skips_already_verified_ancestors() {
        #[derive(Clone, Default)]
        struct DirServer {
            dirs: Arc<StdMutex<HashSet<String>>>,
            stat_calls: Arc<AtomicUsize>,
            mkdir_calls: Arc<AtomicUsize>,
        }

        impl russh_sftp::server::Handler for DirServer {
            type Error = StatusCode;
            fn unimplemented(&self) -> Self::Error {
                StatusCode::OpUnsupported
            }
            async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
                self.stat_calls.fetch_add(1, Ordering::SeqCst);
                if self.dirs.lock().unwrap().contains(&path) {
                    Ok(Attrs {
                        id,
                        attrs: FileAttributes::default(),
                    })
                } else {
                    Err(StatusCode::NoSuchFile)
                }
            }
            async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
                self.stat(id, path).await
            }
            async fn mkdir(
                &mut self,
                id: u32,
                path: String,
                _: FileAttributes,
            ) -> Result<Status, Self::Error> {
                self.mkdir_calls.fetch_add(1, Ordering::SeqCst);
                self.dirs.lock().unwrap().insert(path);
                Ok(ok_status(id))
            }
        }

        let server = DirServer::default();
        let sftp = spawn_sftp(server.clone(), false).await;

        let mut created = HashSet::new();
        super::create_remote_dir_all_cached(&sftp, "/a/b/c", &mut created)
            .await
            .unwrap();
        assert_eq!(server.stat_calls.load(Ordering::SeqCst), 3);
        assert_eq!(server.mkdir_calls.load(Ordering::SeqCst), 3);

        super::create_remote_dir_all_cached(&sftp, "/a/b/c", &mut created)
            .await
            .unwrap();
        assert_eq!(server.stat_calls.load(Ordering::SeqCst), 3);
        assert_eq!(server.mkdir_calls.load(Ordering::SeqCst), 3);

        super::create_remote_dir_all_cached(&sftp, "/a/b/d", &mut created)
            .await
            .unwrap();
        assert_eq!(server.stat_calls.load(Ordering::SeqCst), 4);
        assert_eq!(server.mkdir_calls.load(Ordering::SeqCst), 4);
        sftp.close().await.unwrap();
    }

    #[test]
    fn sftp_fresh_session_skips_liveness_probe_within_ten_seconds() {
        let used_at = std::time::Instant::now();
        assert!(super::should_skip_sftp_liveness_probe(
            used_at,
            used_at + Duration::from_secs(9)
        ));
        assert!(!super::should_skip_sftp_liveness_probe(
            used_at,
            used_at + Duration::from_secs(10)
        ));
        assert!(!super::should_skip_sftp_liveness_probe(
            used_at,
            used_at + Duration::from_secs(30)
        ));
    }

    #[tokio::test]
    async fn parallel_directory_upload_and_download_preserve_contents_progress_and_publish_safety()
    {
        #[derive(Clone, Default)]
        struct MemSftpState {
            files: Arc<StdMutex<HashMap<String, Vec<u8>>>>,
            handles: Arc<StdMutex<HashMap<String, String>>>,
            next_handle: Arc<AtomicUsize>,
        }

        impl MemSftpState {
            fn handle_path(&self, handle: &str) -> Result<String, StatusCode> {
                self.handles
                    .lock()
                    .unwrap()
                    .get(handle)
                    .cloned()
                    .ok_or(StatusCode::Failure)
            }
        }

        impl russh_sftp::server::Handler for MemSftpState {
            type Error = StatusCode;
            fn unimplemented(&self) -> Self::Error {
                StatusCode::OpUnsupported
            }
            async fn init(
                &mut self,
                version: u32,
                _extensions: HashMap<String, String>,
            ) -> Result<Version, Self::Error> {
                Ok(Version {
                    version,
                    extensions: HashMap::from([(
                        "posix-rename@openssh.com".to_string(),
                        "1".to_string(),
                    )]),
                })
            }
            async fn open(
                &mut self,
                id: u32,
                filename: String,
                pflags: OpenFlags,
                _attrs: FileAttributes,
            ) -> Result<Handle, Self::Error> {
                let mut files = self.files.lock().unwrap();
                if pflags.contains(OpenFlags::CREATE) && pflags.contains(OpenFlags::EXCLUDE) {
                    if files.contains_key(&filename) {
                        return Err(StatusCode::Failure);
                    }
                    files.insert(filename.clone(), Vec::new());
                } else if !files.contains_key(&filename) {
                    return Err(StatusCode::NoSuchFile);
                }
                let handle = format!("h-{}", self.next_handle.fetch_add(1, Ordering::SeqCst));
                self.handles
                    .lock()
                    .unwrap()
                    .insert(handle.clone(), filename);
                Ok(Handle { id, handle })
            }
            async fn read(
                &mut self,
                id: u32,
                handle: String,
                offset: u64,
                len: u32,
            ) -> Result<Data, Self::Error> {
                let path = self.handle_path(&handle)?;
                let files = self.files.lock().unwrap();
                let data = files.get(&path).ok_or(StatusCode::NoSuchFile)?;
                let start = usize::try_from(offset).unwrap_or(usize::MAX);
                if start >= data.len() {
                    return Err(StatusCode::Eof);
                }
                let end = start.saturating_add(len as usize).min(data.len());
                Ok(Data {
                    id,
                    data: data[start..end].to_vec(),
                })
            }
            async fn write(
                &mut self,
                id: u32,
                handle: String,
                offset: u64,
                data: Vec<u8>,
            ) -> Result<Status, Self::Error> {
                let path = self.handle_path(&handle)?;
                let mut files = self.files.lock().unwrap();
                let buf = files.get_mut(&path).ok_or(StatusCode::NoSuchFile)?;
                let start = usize::try_from(offset).unwrap_or(usize::MAX);
                let end = start + data.len();
                if buf.len() < end {
                    buf.resize(end, 0);
                }
                buf[start..end].copy_from_slice(&data);
                Ok(ok_status(id))
            }
            async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
                let files = self.files.lock().unwrap();
                let data = files.get(&path).ok_or(StatusCode::NoSuchFile)?;
                Ok(Attrs {
                    id,
                    attrs: FileAttributes {
                        size: Some(data.len() as u64),
                        permissions: Some(0o100644),
                        mtime: Some(1_700_000_000),
                        ..FileAttributes::empty()
                    },
                })
            }
            async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
                self.stat(id, path).await
            }
            async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
                let path = self.handle_path(&handle)?;
                self.stat(id, path).await
            }
            async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
                self.handles.lock().unwrap().remove(&handle);
                Ok(ok_status(id))
            }
            async fn extended(
                &mut self,
                id: u32,
                request: String,
                data: Vec<u8>,
            ) -> Result<Packet, Self::Error> {
                if request != "posix-rename@openssh.com" || data.len() < 8 {
                    return Err(StatusCode::OpUnsupported);
                }
                let src_len = u32::from_be_bytes(data[0..4].try_into().unwrap()) as usize;
                let src = String::from_utf8(data[4..4 + src_len].to_vec())
                    .map_err(|_| StatusCode::BadMessage)?;
                let dst_off = 4 + src_len;
                let dst_len =
                    u32::from_be_bytes(data[dst_off..dst_off + 4].try_into().unwrap()) as usize;
                let dst = String::from_utf8(data[dst_off + 4..dst_off + 4 + dst_len].to_vec())
                    .map_err(|_| StatusCode::BadMessage)?;
                let mut files = self.files.lock().unwrap();
                let content = files.remove(&src).ok_or(StatusCode::NoSuchFile)?;
                files.insert(dst, content);
                Ok(Packet::Status(ok_status(id)))
            }
        }

        let server = MemSftpState::default();
        let mut sessions = Vec::new();
        for _ in 0..4 {
            sessions.push(spawn_sftp(server.clone(), true).await);
        }
        let (pub_client, pub_peer) = tokio::io::duplex(65536);
        russh_sftp::server::run(pub_peer, server.clone()).await;
        let raw_pub = russh_sftp::client::RawSftpSession::new(pub_client);
        let _ = raw_pub.init().await.unwrap();
        let publisher = RemotePublisher::for_test(raw_pub, true);

        let root =
            std::env::temp_dir().join(format!("zterm-parallel-sftp-{}", uuid::Uuid::new_v4()));
        let (src_dir, dst_dir) = (root.join("src"), root.join("dst"));
        tokio::fs::create_dir_all(&src_dir).await.unwrap();
        tokio::fs::create_dir_all(&dst_dir).await.unwrap();

        let mut upload_files = Vec::new();
        let mut download_files = Vec::new();
        let mut expected_total = 0_u64;
        for index in 0..8usize {
            let payload = format!("file-{index}-")
                .repeat(512 + index * 37)
                .into_bytes();
            expected_total += payload.len() as u64;
            let local_src = src_dir.join(format!("item-{index}.dat"));
            tokio::fs::write(&local_src, &payload).await.unwrap();
            let remote_path = format!("/remote/item-{index}.dat");
            upload_files.push((local_src, remote_path.clone()));
            download_files.push((remote_path, dst_dir.join(format!("item-{index}.dat"))));
        }

        let created_dirs = HashSet::from(["/remote".to_string()]);
        let sftp_refs: Vec<&RusshSftpSession> = sessions.iter().collect();
        let control = TransferRunControl::new();

        let mut upload_progress_points = Vec::new();
        let uploaded = super::upload_directory_files_parallel(
            &sftp_refs,
            &publisher,
            &upload_files,
            TransferConflictPolicy::Overwrite,
            0,
            Some(&control),
            &created_dirs,
            &mut |update| {
                upload_progress_points.push(update.transferred_bytes);
                Ok(())
            },
        )
        .await
        .expect("parallel directory upload must succeed");
        assert_eq!(uploaded, expected_total);
        assert!(upload_progress_points.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(upload_progress_points.last().copied(), Some(expected_total));

        let mut download_progress_points = Vec::new();
        let downloaded = super::download_directory_files_parallel(
            &sftp_refs,
            &download_files,
            Some(expected_total),
            TransferConflictPolicy::Overwrite,
            0,
            Some(&control),
            &mut |update| {
                download_progress_points.push(update.transferred_bytes);
                Ok(())
            },
        )
        .await
        .expect("parallel directory download must succeed");
        assert_eq!(downloaded, expected_total);
        assert!(download_progress_points.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(
            download_progress_points.last().copied(),
            Some(expected_total)
        );

        for ((src, _), (_, dst)) in upload_files.iter().zip(download_files.iter()) {
            assert_eq!(
                tokio::fs::read(dst).await.unwrap(),
                tokio::fs::read(src).await.unwrap()
            );
        }

        for session in sessions {
            let _ = session.close().await;
        }
        let _ = tokio::fs::remove_dir_all(&root).await;
    }
}
