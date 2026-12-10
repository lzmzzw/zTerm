// Author: Liz
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use russh_sftp::client::SftpSession as RusshSftpSession;
use tokio::sync::Mutex as AsyncMutex;

use super::{
    bulk_transfer_sftp_config, should_retry_transfer_connect_error, transfer_checkpoint,
    RemotePublisher, SftpCacheKey, SFTP_DIR_MAX_PARALLEL_CHANNELS, SFTP_DIR_PARALLEL_MIN_FILES,
    SFTP_TRANSFER_CONNECT_MAX_ATTEMPTS, SFTP_TRANSFER_CONNECT_RETRY_DELAY,
};
use crate::{
    error::{AppError, AppResult},
    models::session::{SavedSession, SessionType},
    services::{
        ssh_command_service::{
            build_ssh_command_execution, connect_chain, reusable_connection_key_for_execution,
            reusable_connection_metadata_for_execution, SshCommandExecution,
            SshCommandSecretResolver, SshConnectionChain, SshReusableConnectionMetadata,
        },
        transfer_queue::TransferRunControl,
    },
};

const SFTP_CACHE_IDLE_TTL: Duration = Duration::from_secs(90);
const SFTP_CACHE_PRUNE_INTERVAL: Duration = Duration::from_secs(30);
const SFTP_CACHE_MAX_ENTRIES: usize = 8;
const SFTP_FRESH_SESSION_PROBE_SKIP: Duration = Duration::from_secs(10);

// Bulk transfers hold the SFTP mutex for their entire I/O operation. Separate
// cache entries keep directory operations from waiting on that transfer lock.
#[derive(Clone, Copy, Debug)]
pub(super) enum SftpCacheLane {
    Browse,
    BulkTransfer,
}

impl SftpCacheLane {
    pub(super) fn cache_key(self, execution: &SshCommandExecution) -> SftpCacheKey {
        let scope = match self {
            Self::Browse => "sftp:browse",
            Self::BulkTransfer => "sftp:bulk",
        };
        SftpCacheKey(
            reusable_connection_key_for_execution(scope, execution)
                .as_str()
                .to_string(),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SftpSessionMetadata {
    ssh: SshReusableConnectionMetadata,
}

impl SftpSessionMetadata {
    pub(super) fn from_execution(execution: &SshCommandExecution) -> Self {
        Self {
            ssh: reusable_connection_metadata_for_execution(execution),
        }
    }

    pub(super) fn matches_credential_ref(&self, credential_ref: &str) -> bool {
        self.ssh.matches_credential_ref(credential_ref)
    }

    pub(super) fn matches_session_id(&self, session_id: &str) -> bool {
        self.ssh.matches_session_id(session_id)
    }
}

#[derive(Default)]
struct SftpSessionCacheState {
    browse: HashMap<SftpCacheKey, Arc<CachedSftpSession>>,
    idle_bulk: Vec<(SftpCacheKey, Arc<CachedSftpSession>)>,
    eviction_epoch: u64,
}

pub(super) struct SftpSessionCache {
    state: Mutex<SftpSessionCacheState>,
    last_pruned: Mutex<Instant>,
}

impl SftpSessionCache {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(SftpSessionCacheState::default()),
            last_pruned: Mutex::new(Instant::now()),
        }
    }

    pub(super) fn eviction_epoch(&self) -> u64 {
        self.state
            .lock()
            .map(|state| state.eviction_epoch)
            .unwrap_or_default()
    }

    pub(super) fn get_browse(&self, key: &SftpCacheKey) -> Option<(Arc<CachedSftpSession>, u64)> {
        self.state.lock().ok().and_then(|state| {
            state
                .browse
                .get(key)
                .cloned()
                .map(|entry| (entry, state.eviction_epoch))
        })
    }

    pub(super) fn insert_browse(&self, key: SftpCacheKey, entry: Arc<CachedSftpSession>) {
        if let Ok(mut state) = self.state.lock() {
            state.browse.insert(key, entry);
            prune_sftp_entries(&mut state, Instant::now());
        }
    }

    pub(super) fn take_idle_bulk(
        &self,
        key: &SftpCacheKey,
    ) -> (Option<Arc<CachedSftpSession>>, u64) {
        let Ok(mut state) = self.state.lock() else {
            return (None, 0);
        };
        let epoch = state.eviction_epoch;
        let entry = state
            .idle_bulk
            .iter()
            .rposition(|(existing_key, _)| existing_key == key)
            .map(|index| state.idle_bulk.swap_remove(index).1);
        (entry, epoch)
    }

    pub(super) fn return_idle_bulk(
        &self,
        key: SftpCacheKey,
        entry: Arc<CachedSftpSession>,
        eviction_epoch: u64,
    ) {
        if let Ok(mut state) = self.state.lock() {
            if state.eviction_epoch != eviction_epoch {
                return;
            }
            state.idle_bulk.push((key, entry));
            prune_sftp_entries(&mut state, Instant::now());
        }
    }

    pub(super) fn prune_if_due(&self) {
        let Ok(mut last_pruned) = self.last_pruned.lock() else {
            return;
        };
        if last_pruned.elapsed() < SFTP_CACHE_PRUNE_INTERVAL {
            return;
        }
        *last_pruned = Instant::now();
        drop(last_pruned);

        if let Ok(mut state) = self.state.lock() {
            prune_sftp_entries(&mut state, Instant::now());
        }
    }

    pub(super) fn remove_key_if_entry(&self, key: &SftpCacheKey, entry: &Arc<CachedSftpSession>) {
        if let Ok(mut state) = self.state.lock() {
            if state
                .browse
                .get(key)
                .is_some_and(|current| Arc::ptr_eq(current, entry))
            {
                state.browse.remove(key);
            }
            state.idle_bulk.retain(|(existing_key, current)| {
                existing_key != key || !Arc::ptr_eq(current, entry)
            });
        }
    }

    pub(super) fn remove_matching(&self, mut predicate: impl FnMut(&SftpSessionMetadata) -> bool) {
        if let Ok(mut state) = self.state.lock() {
            state.browse.retain(|_, entry| !predicate(&entry.metadata));
            state
                .idle_bulk
                .retain(|(_, entry)| !predicate(&entry.metadata));
            state.eviction_epoch = state.eviction_epoch.saturating_add(1);
        }
    }
}

pub(super) struct CachedSftpLease {
    pub(super) entry: Arc<CachedSftpSession>,
    pub(super) key: SftpCacheKey,
    pub(super) eviction_epoch: u64,
    pub(super) needs_liveness_probe: bool,
}

pub(super) fn should_skip_sftp_liveness_probe(last_used: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_used) < SFTP_FRESH_SESSION_PROBE_SKIP
}

pub(super) struct CachedSftpSession {
    pub(super) _connection: SshConnectionChain,
    last_used: Mutex<Instant>,
    metadata: SftpSessionMetadata,
    pub(super) sftp: AsyncMutex<RusshSftpSession>,
    pub(super) publisher: AsyncMutex<Option<(RemotePublisher, PublisherConnectionGuard)>>,
}

impl CachedSftpSession {
    pub(super) fn new(metadata: SftpSessionMetadata, connection: ConnectedSftpSession) -> Self {
        Self {
            _connection: connection.connection,
            last_used: Mutex::new(Instant::now()),
            metadata,
            sftp: AsyncMutex::new(connection.sftp),
            publisher: AsyncMutex::new(None),
        }
    }

    pub(super) fn last_used(&self) -> Instant {
        self.last_used
            .lock()
            .map(|last_used| *last_used)
            .unwrap_or_else(|_| Instant::now())
    }

    pub(super) fn touch(&self) {
        if let Ok(mut last_used) = self.last_used.lock() {
            *last_used = Instant::now();
        }
    }
}

fn prune_sftp_entries(state: &mut SftpSessionCacheState, now: Instant) {
    state
        .browse
        .retain(|_, entry| now.duration_since(entry.last_used()) <= SFTP_CACHE_IDLE_TTL);
    state
        .idle_bulk
        .retain(|(_, entry)| now.duration_since(entry.last_used()) <= SFTP_CACHE_IDLE_TTL);

    while state.browse.len() + state.idle_bulk.len() > SFTP_CACHE_MAX_ENTRIES {
        let oldest_browse = state
            .browse
            .iter()
            .min_by_key(|(_, entry)| entry.last_used())
            .map(|(key, entry)| (key.clone(), entry.last_used()));
        let oldest_bulk = state
            .idle_bulk
            .iter()
            .enumerate()
            .min_by_key(|(_, (_, entry))| entry.last_used())
            .map(|(index, (_, entry))| (index, entry.last_used()));

        match (oldest_browse, oldest_bulk) {
            (Some((browse_key, browse_time)), Some((bulk_index, bulk_time))) => {
                if browse_time <= bulk_time {
                    state.browse.remove(&browse_key);
                } else {
                    state.idle_bulk.swap_remove(bulk_index);
                }
            }
            (Some((browse_key, _)), None) => {
                state.browse.remove(&browse_key);
            }
            (None, Some((bulk_index, _))) => {
                state.idle_bulk.swap_remove(bulk_index);
            }
            (None, None) => break,
        }
    }
}

pub(super) async fn sleep_transfer_retry_delay(attempt: usize) {
    let multiplier = 1_u32 << attempt.min(3);
    tokio::time::sleep(SFTP_TRANSFER_CONNECT_RETRY_DELAY.saturating_mul(multiplier)).await;
}

async fn connect_sftp(
    session: &SavedSession,
    all_sessions: &[SavedSession],
    secrets: &dyn SshCommandSecretResolver,
) -> AppResult<ConnectedSftpSession> {
    if !matches!(session.session_type, SessionType::Ssh | SessionType::Sftp) {
        return Err(AppError::unsupported("SFTP 只支持 SSH/SFTP 会话"));
    }
    let execution =
        build_ssh_command_execution(session, all_sessions, "true".to_string(), secrets)?;
    connect_sftp_execution(execution).await
}

pub(super) async fn connect_sftp_for_transfer(
    session: &SavedSession,
    all_sessions: &[SavedSession],
    secrets: &dyn SshCommandSecretResolver,
    control: Option<&TransferRunControl>,
) -> AppResult<ConnectedSftpSession> {
    retry_transfer_connection(
        control,
        SFTP_TRANSFER_CONNECT_MAX_ATTEMPTS,
        SFTP_TRANSFER_CONNECT_RETRY_DELAY,
        || connect_sftp(session, all_sessions, secrets),
    )
    .await
}

pub(super) async fn retry_transfer_connection<T, Connect, ConnectFuture>(
    control: Option<&TransferRunControl>,
    max_attempts: usize,
    base_delay: Duration,
    mut connect: Connect,
) -> AppResult<T>
where
    Connect: FnMut() -> ConnectFuture,
    ConnectFuture: Future<Output = AppResult<T>>,
{
    let max_attempts = max_attempts.max(1);
    for attempt in 0..max_attempts {
        transfer_checkpoint(control).await?;
        match connect().await {
            Ok(connection) => return Ok(connection),
            Err(error)
                if attempt + 1 < max_attempts && should_retry_transfer_connect_error(&error) =>
            {
                let multiplier = 1_u32 << attempt.min(3);
                tokio::time::sleep(base_delay.saturating_mul(multiplier)).await;
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("transfer connection retry loop must return")
}

pub(super) struct PublisherConnectionGuard(Option<SshConnectionChain>);

impl Drop for PublisherConnectionGuard {
    fn drop(&mut self) {
        if let Some(connection) = self.0.take() {
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    connection.disconnect("sftp publisher complete").await;
                });
            }
        }
    }
}

fn publisher_channel_denied(error: &AppError) -> bool {
    let AppError::Ssh(message) = error else {
        return false;
    };
    [
        russh::ChannelOpenFailure::AdministrativelyProhibited,
        russh::ChannelOpenFailure::ConnectFailed,
        russh::ChannelOpenFailure::ResourceShortage,
    ]
    .into_iter()
    .any(|reason| *message == russh::Error::ChannelOpenFailure(reason).to_string())
}

pub(super) async fn publisher_with_channel_fallback<T, F, Fut>(
    initial: AppResult<T>,
    fallback: F,
) -> AppResult<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = AppResult<T>>,
{
    match initial {
        Err(error) if publisher_channel_denied(&error) => fallback().await,
        result => result,
    }
}

pub(super) async fn connect_transfer_publisher(
    connection: &SshConnectionChain,
    session: &SavedSession,
    all_sessions: &[SavedSession],
    secrets: &dyn SshCommandSecretResolver,
) -> AppResult<(RemotePublisher, PublisherConnectionGuard)> {
    let initial = RemotePublisher::new(connection)
        .await
        .map(|publisher| (publisher, PublisherConnectionGuard(None)));
    publisher_with_channel_fallback(initial, || async {
        // MaxSessions=1 can reject the second channel on a healthy transport.
        // Establish a separately authenticated and host-key-verified chain;
        // open only its raw publisher channel, not another bulk SFTP session.
        let execution =
            build_ssh_command_execution(session, all_sessions, "true".to_string(), secrets)?;
        let guard = PublisherConnectionGuard(Some(connect_chain(&execution).await?));
        let publisher =
            RemotePublisher::new(guard.0.as_ref().expect("publisher owns connection")).await?;
        Ok((publisher, guard))
    })
    .await
}

async fn open_sftp_channel_on_connection(
    connection: &SshConnectionChain,
) -> AppResult<RusshSftpSession> {
    let channel = connection.open_session_channel().await?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|error| AppError::sftp(error.to_string()))?;
    RusshSftpSession::new_with_config(channel.into_stream(), bulk_transfer_sftp_config())
        .await
        .map_err(|error| AppError::sftp(error.to_string()))
}

pub(super) async fn open_parallel_sftp_channels_if_needed(
    connection: &SshConnectionChain,
    file_count: usize,
) -> Vec<RusshSftpSession> {
    if file_count < SFTP_DIR_PARALLEL_MIN_FILES {
        return Vec::new();
    }
    let target_extra = file_count
        .min(SFTP_DIR_MAX_PARALLEL_CHANNELS)
        .saturating_sub(1);
    let mut extras = Vec::with_capacity(target_extra);
    for _ in 0..target_extra {
        match open_sftp_channel_on_connection(connection).await {
            Ok(session) => extras.push(session),
            Err(_) => break,
        }
    }
    extras
}

pub(super) fn collect_sftp_refs<'a>(
    primary: &'a RusshSftpSession,
    extras: &'a [RusshSftpSession],
) -> Vec<&'a RusshSftpSession> {
    std::iter::once(primary).chain(extras.iter()).collect()
}

pub(super) async fn close_sftp_channels(channels: Vec<RusshSftpSession>) {
    for channel in channels {
        let _ = channel.close().await;
    }
}

pub(super) async fn close_copy_connections(
    source: ConnectedSftpSession,
    destination: Option<ConnectedSftpSession>,
) {
    source.close("sftp remote copy completed").await;
    if let Some(destination) = destination {
        destination.close("sftp remote copy completed").await;
    }
}

pub(super) async fn connect_sftp_execution(
    execution: SshCommandExecution,
) -> AppResult<ConnectedSftpSession> {
    let connection = connect_chain(&execution).await?;
    let sftp = match open_sftp_channel_on_connection(&connection).await {
        Ok(sftp) => sftp,
        Err(error) => {
            connection.disconnect("sftp session failed").await;
            return Err(error);
        }
    };
    Ok(ConnectedSftpSession { connection, sftp })
}

pub(super) struct ConnectedSftpSession {
    pub(super) connection: SshConnectionChain,
    pub(super) sftp: RusshSftpSession,
}

impl ConnectedSftpSession {
    pub(super) async fn close(self, message: &str) {
        let _ = self.sftp.close().await;
        self.connection.disconnect(message).await;
    }
}
