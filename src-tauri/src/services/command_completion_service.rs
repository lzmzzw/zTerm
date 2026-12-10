// Author: Liz
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[path = "completion_refresh.rs"]
mod refresh;

use serde::Serialize;
use tauri::{AppHandle, Emitter};

pub use super::command_completion_parser::parse_remote_command_output;
use super::command_completion_parser::{
    char_prefix, command_starts_with, command_token, historical_command_uses_path,
    invalid_cwd_value, is_safe_path_component, is_sensitive_command, list_local_path_entries,
    normalize_command_names, path_command_waiting_for_argument, path_name_starts_with, path_query,
    recency_bonus, render_path_token, resolve_local_cwd, resolve_remote_cwd_candidate,
    scan_local_commands, sort_path_entries, strip_path_prefix_case_aware, MAX_INPUT_CHARS,
    MAX_SYSTEM_COMMANDS, POSIX_BUILTINS,
};
use crate::{
    error::{AppError, AppResult},
    models::{
        command_completion::{
            CommandCompletionCandidate, CommandCompletionCwdRequest, CommandCompletionProvider,
            CommandCompletionReplacementRange, CommandCompletionRequest,
        },
        history::HistoryScopeKind,
        session::{SavedSession, SessionType},
        sftp::{FileEntry, FileKind},
        terminal::RuntimeSessionKind,
    },
    services::{
        credential_service::CredentialService,
        external_launch_service::{CompositeSshSecretResolver, ExternalLaunchService},
        sftp_service::SftpService,
        ssh_command_service::{
            build_ssh_command_execution, reusable_connection_key_for_execution, FingerprintSecrets,
            SshCommandService,
        },
    },
    storage::{
        history::search_command_history_prefix,
        sessions::{get_session, list_sessions},
        sqlite::SqliteStore,
    },
};

#[derive(Debug, Clone, Serialize)]
struct TerminalCompletionReadyEvent {
    saved_session_id: String,
    kind: &'static str,
}

const LOCAL_PATH_TTL: Duration = Duration::from_secs(3);
const MAX_LOCAL_PATH_CACHE_KEYS: usize = 64;
const DEFAULT_LIMIT: usize = 8;
const MAX_LIMIT: usize = 20;
const HISTORY_SCAN_LIMIT: usize = 500;
const LOCAL_COMMAND_TTL: Duration = Duration::from_secs(300);
const REMOTE_COMMAND_TTL: Duration = Duration::from_secs(300);
const REMOTE_COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
const REMOTE_PATH_TTL: Duration = Duration::from_secs(15);
const REMOTE_PATH_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REMOTE_PATH_CACHE_KEYS: usize = 128;
const MAX_REMOTE_COMMAND_CACHE_KEYS: usize = 128;
const REMOTE_COMMAND_STALE: Duration = Duration::from_secs(300);
const REMOTE_PATH_STALE: Duration = Duration::from_secs(30);
const REMOTE_COMMAND_DISCOVERY_SCRIPT: &str = r#"
PATH_VALUE=${PATH:-}
OLD_IFS=$IFS
IFS=:
for dir in $PATH_VALUE; do
  [ -d "$dir" ] || continue
  for item in "$dir"/*; do
    [ -f "$item" ] && [ -x "$item" ] && printf '%s\n' "${item##*/}"
  done
done
IFS=$OLD_IFS
"#;

#[derive(Clone, Default)]
pub struct CommandCompletionService {
    inner: Arc<CommandCompletionState>,
}

struct CommandCompletionState {
    local_commands: TtlCache<(), Vec<String>>,
    local_paths: TtlCache<String, Vec<FileEntry>>,
    remote_commands: TtlCache<String, Vec<String>>,
    remote_paths: TtlCache<String, Vec<FileEntry>>,
    refresh: Arc<refresh::Scheduler>,
    runtimes: Mutex<HashMap<String, RuntimeCompletionContext>>,
}

impl Default for CommandCompletionState {
    fn default() -> Self {
        Self {
            local_commands: TtlCache::new(1),
            local_paths: TtlCache::new(MAX_LOCAL_PATH_CACHE_KEYS),
            remote_commands: TtlCache::new(MAX_REMOTE_COMMAND_CACHE_KEYS),
            remote_paths: TtlCache::new(MAX_REMOTE_PATH_CACHE_KEYS),
            refresh: Arc::new(refresh::Scheduler::default()),
            runtimes: Mutex::new(HashMap::new()),
        }
    }
}

#[derive(Clone)]
struct RuntimeCompletionContext {
    kind: RuntimeSessionKind,
    saved_session_id: Option<String>,
    history_scope_kind: Option<HistoryScopeKind>,
    history_scope_id: Option<String>,
}

#[derive(Clone)]
struct TtlCacheEntry<V> {
    value: V,
    expires_at: Instant,
    stale_until: Instant,
    route: Option<refresh::Route>,
}

struct TtlCache<K, V> {
    entries: Mutex<HashMap<K, TtlCacheEntry<V>>>,
    max_entries: usize,
}

impl<K, V> TtlCache<K, V>
where
    K: Eq + std::hash::Hash + Clone,
    V: Clone,
{
    fn new(max_entries: usize) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            max_entries: max_entries.max(1),
        }
    }

    #[cfg(test)]
    fn lock(
        &self,
    ) -> std::sync::LockResult<std::sync::MutexGuard<'_, HashMap<K, TtlCacheEntry<V>>>> {
        self.entries.lock()
    }

    fn get_if<F>(&self, key: &K, lock_error: &'static str, predicate: F) -> AppResult<Option<V>>
    where
        F: FnOnce(&TtlCacheEntry<V>) -> bool,
    {
        let cache = self
            .entries
            .lock()
            .map_err(|_| AppError::terminal(lock_error))?;
        Ok(cache
            .get(key)
            .filter(|entry| predicate(entry))
            .map(|entry| entry.value.clone()))
    }

    fn is_fresh<F>(&self, key: &K, predicate: F) -> bool
    where
        F: FnOnce(&TtlCacheEntry<V>) -> bool,
    {
        self.entries
            .lock()
            .ok()
            .and_then(|cache| cache.get(key).cloned())
            .is_some_and(|entry| entry.expires_at > Instant::now() && predicate(&entry))
    }

    fn insert(
        &self,
        key: K,
        value: V,
        ttl: Duration,
        stale: Duration,
        route: Option<refresh::Route>,
    ) {
        self.insert_many(std::iter::once(key), value, ttl, stale, route);
    }

    fn insert_many<I>(
        &self,
        keys: I,
        value: V,
        ttl: Duration,
        stale: Duration,
        route: Option<refresh::Route>,
    ) where
        I: IntoIterator<Item = K>,
    {
        let mut unique_keys: Vec<K> = Vec::new();
        for key in keys {
            if !unique_keys.iter().any(|existing| existing == &key) {
                unique_keys.push(key);
            }
        }
        if unique_keys.is_empty() {
            return;
        }
        let now = Instant::now();
        let entry = TtlCacheEntry {
            value,
            expires_at: now + ttl,
            stale_until: now + ttl + stale,
            route,
        };
        if let Ok(mut cache) = self.entries.lock() {
            cache.retain(|_, existing| existing.stale_until > now);
            let incoming = unique_keys
                .iter()
                .filter(|key| !cache.contains_key(*key))
                .count();
            while cache.len() + incoming > self.max_entries {
                let Some(oldest_key) = cache
                    .iter()
                    .filter(|(key, _)| !unique_keys.iter().any(|incoming| incoming == *key))
                    .min_by_key(|(_, existing)| existing.expires_at)
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                cache.remove(&oldest_key);
            }
            for key in unique_keys {
                cache.insert(key, entry.clone());
            }
        }
    }
}

fn route_fingerprint(session: &SavedSession, all_sessions: &[SavedSession]) -> AppResult<String> {
    let execution =
        build_ssh_command_execution(session, all_sessions, "true".into(), &FingerprintSecrets)?;
    Ok(
        reusable_connection_key_for_execution("completion", &execution)
            .as_str()
            .to_owned(),
    )
}

fn finalize_candidates(candidates: &mut Vec<CommandCompletionCandidate>, limit: usize) {
    candidates.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.replacement_text.cmp(&right.replacement_text))
    });
    candidates.truncate(limit);
}

impl CommandCompletionService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_runtime(
        &self,
        runtime_session_id: &str,
        kind: RuntimeSessionKind,
        saved_session_id: Option<String>,
        history_scope_kind: Option<HistoryScopeKind>,
        history_scope_id: Option<String>,
    ) {
        if runtime_session_id.trim().is_empty() {
            return;
        }
        if let Ok(mut runtimes) = self.inner.runtimes.lock() {
            runtimes.insert(
                runtime_session_id.to_string(),
                RuntimeCompletionContext {
                    kind,
                    saved_session_id,
                    history_scope_kind,
                    history_scope_id,
                },
            );
        }
    }

    pub fn unregister_runtime(&self, runtime_session_id: &str) {
        if let Ok(mut runtimes) = self.inner.runtimes.lock() {
            runtimes.remove(runtime_session_id);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn suggest_with_refresh(
        &self,
        store: Arc<SqliteStore>,
        ssh_commands: SshCommandService,
        sftp: SftpService,
        credential_service: CredentialService,
        external_launch: Option<ExternalLaunchService>,
        app: Option<AppHandle>,
        request: CommandCompletionRequest,
    ) -> AppResult<Vec<CommandCompletionCandidate>> {
        let normalized = NormalizedCompletionRequest::try_from(request)?;
        if normalized.prefix.trim().is_empty() {
            return Ok(Vec::new());
        }
        let context = self.runtime_context(&normalized.runtime_session_id)?;
        if context.kind == RuntimeSessionKind::Ssh {
            if let Some(saved_session_id) = context.saved_session_id.as_deref() {
                match self.prepare_remote_route(
                    store.as_ref(),
                    external_launch.as_ref(),
                    saved_session_id,
                ) {
                    Ok((session, all_sessions, route)) => {
                        self.spawn_remote_commands_refresh(
                            Arc::clone(&store),
                            ssh_commands,
                            credential_service.clone(),
                            external_launch.clone(),
                            app.clone(),
                            saved_session_id.to_string(),
                            session.clone(),
                            all_sessions.clone(),
                            route.clone(),
                        );
                        if let Some(query) =
                            path_query(&normalized.prefix, normalized.cwd.as_deref(), false)
                        {
                            self.spawn_remote_paths_refresh(
                                Arc::clone(&store),
                                sftp,
                                credential_service,
                                external_launch,
                                app,
                                saved_session_id.to_string(),
                                query.lookup_directory,
                                session,
                                all_sessions,
                                route,
                            );
                        }
                    }
                    Err(_) => self.inner.refresh.invalidate(saved_session_id),
                }
            }
        }
        self.suggest_normalized(store.as_ref(), normalized, &context)
    }

    pub fn suggest(
        &self,
        store: &SqliteStore,
        request: CommandCompletionRequest,
    ) -> AppResult<Vec<CommandCompletionCandidate>> {
        let request = NormalizedCompletionRequest::try_from(request)?;
        if request.prefix.trim().is_empty() {
            return Ok(Vec::new());
        }
        let context = self.runtime_context(&request.runtime_session_id)?;
        if context.kind == RuntimeSessionKind::Ssh {
            if let Some(session_id) = context.saved_session_id.as_deref() {
                if self.prepare_remote_route(store, None, session_id).is_err() {
                    self.inner.refresh.invalidate(session_id);
                }
            }
        }
        self.suggest_normalized(store, request, &context)
    }

    fn suggest_normalized(
        &self,
        store: &SqliteStore,
        request: NormalizedCompletionRequest,
        context: &RuntimeCompletionContext,
    ) -> AppResult<Vec<CommandCompletionCandidate>> {
        let mut candidates = Vec::new();
        let mut seen_replacements = HashSet::new();
        let local = context.kind == RuntimeSessionKind::Local;
        let path_context = matches!(
            context.kind,
            RuntimeSessionKind::Local | RuntimeSessionKind::Ssh
        ) && (path_query(&request.prefix, request.cwd.as_deref(), local)
            .is_some()
            || path_command_waiting_for_argument(&request.prefix));

        self.push_path_candidates(&request, context, &mut seen_replacements, &mut candidates)?;
        if path_context {
            self.boost_path_candidates_with_history(
                store,
                &request,
                context.history_scope_kind,
                context.history_scope_id.as_deref(),
                &mut candidates,
            )?;
            finalize_candidates(&mut candidates, request.limit);
            return Ok(candidates);
        }
        self.push_history_candidates(
            store,
            &request,
            context.history_scope_kind,
            context.history_scope_id.as_deref(),
            0.78,
            "当前会话历史",
            &mut seen_replacements,
            &mut candidates,
        )?;
        if candidates.len() < request.limit {
            self.push_system_candidates(
                &request,
                context,
                &mut seen_replacements,
                &mut candidates,
            )?;
        }
        if candidates.len() < request.limit
            && (context.history_scope_kind.is_none() || context.history_scope_id.is_none())
        {
            self.push_history_candidates(
                store,
                &request,
                None,
                None,
                0.54,
                "全局历史",
                &mut seen_replacements,
                &mut candidates,
            )?;
        }

        finalize_candidates(&mut candidates, request.limit);
        Ok(candidates)
    }

    pub fn refresh_remote_commands(
        &self,
        store: Arc<SqliteStore>,
        ssh_commands: SshCommandService,
        credential_service: CredentialService,
        saved_session_id: String,
    ) {
        self.refresh_remote_commands_with_external(
            store,
            ssh_commands,
            credential_service,
            None,
            None,
            saved_session_id,
        );
    }

    pub fn refresh_remote_commands_with_external(
        &self,
        store: Arc<SqliteStore>,
        ssh_commands: SshCommandService,
        credential_service: CredentialService,
        external_launch: Option<ExternalLaunchService>,
        app: Option<AppHandle>,
        saved_session_id: String,
    ) {
        let Ok((session, all_sessions, route)) =
            self.prepare_remote_route(store.as_ref(), external_launch.as_ref(), &saved_session_id)
        else {
            self.inner.refresh.invalidate(&saved_session_id);
            return;
        };
        self.spawn_remote_commands_refresh(
            store,
            ssh_commands,
            credential_service,
            external_launch,
            app,
            saved_session_id,
            session,
            all_sessions,
            route,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_remote_probe(
        &self,
        store: &SqliteStore,
        external_launch: Option<&ExternalLaunchService>,
        saved_session_id: &str,
        route: &refresh::Route,
        app: Option<&AppHandle>,
        kind: &'static str,
        probe: &mut refresh::Probe,
        store_result: impl FnOnce(),
    ) {
        if self.route_still_current(store, external_launch, saved_session_id, route) {
            let published = self.inner.refresh.publish(route, store_result);
            probe.succeeded();
            if published {
                emit_completion_ready(app, saved_session_id, kind);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_remote_commands_refresh(
        &self,
        store: Arc<SqliteStore>,
        ssh_commands: SshCommandService,
        credential_service: CredentialService,
        external_launch: Option<ExternalLaunchService>,
        app: Option<AppHandle>,
        saved_session_id: String,
        session: SavedSession,
        all_sessions: Vec<SavedSession>,
        route: refresh::Route,
    ) {
        if self.remote_cache_is_fresh(&saved_session_id) {
            return;
        }
        let host = format!("{}:{}", session.host.to_ascii_lowercase(), session.port);
        let Some(mut probe) = self.inner.refresh.start(&route, &host, "commands") else {
            return;
        };
        let service = self.clone();
        tauri::async_runtime::spawn(async move {
            let secrets =
                build_completion_secret_resolver(credential_service, external_launch.as_ref());
            let result: AppResult<Vec<String>> = async {
                let output = tokio::time::timeout(
                    REMOTE_COMMAND_TIMEOUT,
                    ssh_commands.execute_reusable(
                        "completion",
                        &session,
                        &all_sessions,
                        REMOTE_COMMAND_DISCOVERY_SCRIPT.to_string(),
                        &secrets,
                    ),
                )
                .await
                .map_err(|_| AppError::ssh("远端命令探测超时"))??;
                if output.success && !output.stdout_truncated {
                    Ok(parse_remote_command_output(
                        &output.stdout,
                        MAX_SYSTEM_COMMANDS,
                    ))
                } else {
                    Err(AppError::ssh("远端命令探测失败"))
                }
            }
            .await;

            if let Ok(commands) = result {
                service.finish_remote_probe(
                    store.as_ref(),
                    external_launch.as_ref(),
                    &saved_session_id,
                    &route,
                    app.as_ref(),
                    "commands",
                    &mut probe,
                    || {
                        service.store_remote_commands_for_route(
                            &saved_session_id,
                            commands,
                            Some(route.clone()),
                        );
                    },
                );
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_remote_paths_refresh(
        &self,
        store: Arc<SqliteStore>,
        sftp: SftpService,
        credential_service: CredentialService,
        external_launch: Option<ExternalLaunchService>,
        app: Option<AppHandle>,
        saved_session_id: String,
        lookup: String,
        session: SavedSession,
        all_sessions: Vec<SavedSession>,
        route: refresh::Route,
    ) {
        let provisional_key = remote_path_cache_key(&saved_session_id, &lookup);
        if self.remote_path_cache_is_fresh(&provisional_key) {
            return;
        }
        let host = format!("{}:{}", session.host.to_ascii_lowercase(), session.port);
        let Some(mut probe) = self
            .inner
            .refresh
            .start(&route, &host, &format!("path:{lookup}"))
        else {
            return;
        };

        let service = self.clone();
        tauri::async_runtime::spawn(async move {
            let secrets =
                build_completion_secret_resolver(credential_service, external_launch.as_ref());
            let result: AppResult<(String, Vec<FileEntry>)> = async {
                let canonical_input = if lookup == "~" || lookup.starts_with("~/") {
                    let home = tokio::time::timeout(
                        REMOTE_PATH_TIMEOUT,
                        sftp.canonicalize(&session, &all_sessions, &secrets, "."),
                    )
                    .await
                    .map_err(|_| AppError::sftp("远端主目录解析超时"))??;
                    format!("{}{}", home.trim_end_matches('/'), &lookup[1..])
                } else {
                    lookup.clone()
                };
                let canonical = tokio::time::timeout(
                    REMOTE_PATH_TIMEOUT,
                    sftp.canonicalize(&session, &all_sessions, &secrets, &canonical_input),
                )
                .await
                .map_err(|_| AppError::sftp("远端路径解析超时"))??;
                let entries = tokio::time::timeout(
                    REMOTE_PATH_TIMEOUT,
                    sftp.list_for_completion(&session, &all_sessions, &secrets, &canonical),
                )
                .await
                .map_err(|_| AppError::sftp("远端目录读取超时"))??;
                Ok((canonical, entries))
            }
            .await;

            if let Ok((canonical, entries)) = result {
                service.finish_remote_probe(
                    store.as_ref(),
                    external_launch.as_ref(),
                    &saved_session_id,
                    &route,
                    app.as_ref(),
                    "paths",
                    &mut probe,
                    || {
                        service.store_remote_path_entries_for_route(
                            &saved_session_id,
                            &lookup,
                            &canonical,
                            entries,
                            Some(route.clone()),
                        );
                    },
                );
            }
        });
    }

    pub fn refresh_remote_commands_for_runtime(
        &self,
        store: Arc<SqliteStore>,
        ssh_commands: SshCommandService,
        credential_service: CredentialService,
        runtime_session_id: &str,
    ) {
        let context = self
            .inner
            .runtimes
            .lock()
            .ok()
            .and_then(|runtimes| runtimes.get(runtime_session_id).cloned());
        let Some(saved_session_id) = context
            .filter(|context| context.kind == RuntimeSessionKind::Ssh)
            .and_then(|context| context.saved_session_id)
        else {
            return;
        };
        self.refresh_remote_commands(store, ssh_commands, credential_service, saved_session_id);
    }

    #[cfg(test)]
    pub fn refresh_remote_paths_for_request(
        &self,
        store: Arc<SqliteStore>,
        sftp: SftpService,
        credential_service: CredentialService,
        request: &CommandCompletionRequest,
    ) {
        let Ok(normalized) = NormalizedCompletionRequest::try_from(request.clone()) else {
            return;
        };
        let Ok(context) = self.runtime_context(&normalized.runtime_session_id) else {
            return;
        };
        let Some(saved_session_id) = context
            .saved_session_id
            .filter(|_| context.kind == RuntimeSessionKind::Ssh)
        else {
            return;
        };
        let Some(query) = path_query(&normalized.prefix, normalized.cwd.as_deref(), false) else {
            return;
        };
        let Ok((session, all_sessions, route)) =
            self.prepare_remote_route(store.as_ref(), None, &saved_session_id)
        else {
            self.inner.refresh.invalidate(&saved_session_id);
            return;
        };
        self.spawn_remote_paths_refresh(
            store,
            sftp,
            credential_service,
            None,
            None,
            saved_session_id,
            query.lookup_directory,
            session,
            all_sessions,
            route,
        );
    }

    pub async fn resolve_cwd_with_external(
        &self,
        store: Arc<SqliteStore>,
        sftp: SftpService,
        credential_service: CredentialService,
        external_launch: Option<ExternalLaunchService>,
        request: CommandCompletionCwdRequest,
    ) -> AppResult<Option<String>> {
        let runtime_session_id = request.runtime_session_id.trim();
        if runtime_session_id.is_empty() {
            return Err(AppError::validation("运行会话 ID 不能为空"));
        }
        if request
            .current_cwd
            .as_deref()
            .is_some_and(invalid_cwd_value)
            || request.target.as_deref().is_some_and(invalid_cwd_value)
        {
            return Err(AppError::validation("工作目录参数无效"));
        }
        let context = self.runtime_context(runtime_session_id)?;
        match context.kind {
            RuntimeSessionKind::Local => Ok(resolve_local_cwd(
                request.current_cwd.as_deref(),
                request.target.as_deref(),
            )),
            RuntimeSessionKind::Ssh => {
                let Some(saved_session_id) = context.saved_session_id else {
                    return Ok(None);
                };
                let (session, all_sessions, route) = self.prepare_remote_route(
                    store.as_ref(),
                    external_launch.as_ref(),
                    &saved_session_id,
                )?;
                let secrets =
                    build_completion_secret_resolver(credential_service, external_launch.as_ref());
                let target = request.target.as_deref();
                let home = if target.is_none()
                    || target.is_some_and(|value| value == "~" || value.starts_with("~/"))
                {
                    Some(
                        tokio::time::timeout(
                            REMOTE_PATH_TIMEOUT,
                            sftp.canonicalize(&session, &all_sessions, &secrets, "."),
                        )
                        .await
                        .map_err(|_| AppError::sftp("远端主目录解析超时"))??,
                    )
                } else {
                    None
                };
                let candidate = resolve_remote_cwd_candidate(
                    request.current_cwd.as_deref(),
                    target,
                    home.as_deref(),
                )?;
                let canonical = tokio::time::timeout(
                    REMOTE_PATH_TIMEOUT,
                    sftp.canonicalize(&session, &all_sessions, &secrets, &candidate),
                )
                .await
                .map_err(|_| AppError::sftp("远端工作目录解析超时"))??;
                let entries = tokio::time::timeout(
                    REMOTE_PATH_TIMEOUT,
                    sftp.list_for_completion(&session, &all_sessions, &secrets, &canonical),
                )
                .await
                .map_err(|_| AppError::sftp("远端工作目录验证超时"))??;
                if self.route_still_current(
                    store.as_ref(),
                    external_launch.as_ref(),
                    &saved_session_id,
                    &route,
                ) {
                    self.inner.refresh.publish(&route, || {
                        self.store_remote_path_entries_for_route(
                            &saved_session_id,
                            &canonical,
                            &canonical,
                            entries,
                            Some(route.clone()),
                        );
                    });
                }
                Ok(Some(canonical))
            }
            RuntimeSessionKind::SshContainer | RuntimeSessionKind::RdpPlaceholder => Ok(None),
        }
    }

    fn route_still_current(
        &self,
        store: &SqliteStore,
        external_launch: Option<&ExternalLaunchService>,
        saved_session_id: &str,
        route: &refresh::Route,
    ) -> bool {
        match self.prepare_remote_route(store, external_launch, saved_session_id) {
            Ok((_, _, current)) => current == *route,
            Err(_) => {
                self.inner.refresh.invalidate(saved_session_id);
                false
            }
        }
    }

    fn prepare_remote_route(
        &self,
        store: &SqliteStore,
        external_launch: Option<&ExternalLaunchService>,
        saved_session_id: &str,
    ) -> AppResult<(SavedSession, Vec<SavedSession>, refresh::Route)> {
        let session = match external_launch
            .map(|external| external.get_session(saved_session_id))
            .transpose()?
            .flatten()
        {
            Some(transient) => transient,
            None => get_session(store, saved_session_id)?,
        };
        if session.session_type != SessionType::Ssh {
            return Err(AppError::validation("远端补全只支持 SSH 会话"));
        }
        let all_sessions = list_sessions(store)?.sessions;
        let fingerprint = route_fingerprint(&session, &all_sessions)?;
        let route = self
            .inner
            .refresh
            .bind(saved_session_id, fingerprint)
            .ok_or_else(|| AppError::terminal("补全路由锁不可用"))?;
        Ok((session, all_sessions, route))
    }

    fn runtime_context(&self, runtime_session_id: &str) -> AppResult<RuntimeCompletionContext> {
        self.inner
            .runtimes
            .lock()
            .map_err(|_| AppError::terminal("command completion runtime lock was poisoned"))?
            .get(runtime_session_id)
            .cloned()
            .ok_or_else(|| AppError::validation("运行会话不存在或不支持补全"))
    }

    #[allow(clippy::too_many_arguments)]
    fn push_history_candidates(
        &self,
        store: &SqliteStore,
        request: &NormalizedCompletionRequest,
        scope_kind: Option<HistoryScopeKind>,
        scope_id: Option<&str>,
        base_score: f64,
        source_label: &str,
        seen_replacements: &mut HashSet<String>,
        candidates: &mut Vec<CommandCompletionCandidate>,
    ) -> AppResult<()> {
        let entries = search_command_history_prefix(
            store,
            &request.prefix,
            scope_kind,
            scope_id,
            Some(HISTORY_SCAN_LIMIT),
        )?;
        for (index, entry) in entries.into_iter().enumerate() {
            if candidates.len() >= request.limit {
                break;
            }
            let command = entry.command.trim();
            if command == request.prefix
                || !command.starts_with(&request.prefix)
                || is_sensitive_command(command)
                || !seen_replacements.insert(command.to_string())
            {
                continue;
            }
            let Some(suffix) = command.strip_prefix(&request.prefix) else {
                continue;
            };
            candidates.push(CommandCompletionCandidate {
                provider: CommandCompletionProvider::History,
                replacement_text: command.to_string(),
                suffix: suffix.to_string(),
                replacement_range: CommandCompletionReplacementRange {
                    start: 0,
                    end: request.cursor,
                },
                score: (base_score + recency_bonus(index)).min(1.0),
                source_label: source_label.to_string(),
            });
        }
        Ok(())
    }

    fn push_system_candidates(
        &self,
        request: &NormalizedCompletionRequest,
        context: &RuntimeCompletionContext,
        seen_replacements: &mut HashSet<String>,
        candidates: &mut Vec<CommandCompletionCandidate>,
    ) -> AppResult<()> {
        let Some(token) = command_token(&request.prefix) else {
            return Ok(());
        };
        if token.name.is_empty() {
            return Ok(());
        }

        let posix = || {
            POSIX_BUILTINS
                .iter()
                .map(|cmd| (*cmd).to_string())
                .collect::<Vec<_>>()
        };
        let commands = match context.kind {
            RuntimeSessionKind::Local => self.local_commands()?,
            RuntimeSessionKind::Ssh => {
                let mut commands = posix();
                if let Some(saved_session_id) = context.saved_session_id.as_deref() {
                    commands.extend(self.remote_commands(saved_session_id)?);
                }
                normalize_command_names(commands, MAX_SYSTEM_COMMANDS)
            }
            RuntimeSessionKind::SshContainer => posix(),
            RuntimeSessionKind::RdpPlaceholder => Vec::new(),
        };

        let source_label = match context.kind {
            RuntimeSessionKind::Local | RuntimeSessionKind::RdpPlaceholder => "系统命令",
            RuntimeSessionKind::Ssh => "远端系统命令",
            RuntimeSessionKind::SshContainer => "容器内建命令",
        };
        for (index, command) in commands.into_iter().enumerate() {
            if candidates.len() >= request.limit {
                break;
            }
            if command == token.name || !command_starts_with(&command, &token.name) {
                continue;
            }
            let replacement_text =
                format!("{}{}", char_prefix(&request.prefix, token.start), command);
            if replacement_text == request.prefix
                || !replacement_text.starts_with(&request.prefix)
                || !seen_replacements.insert(replacement_text.clone())
            {
                continue;
            }
            let Some(suffix) = replacement_text
                .strip_prefix(&request.prefix)
                .map(ToOwned::to_owned)
            else {
                continue;
            };
            candidates.push(CommandCompletionCandidate {
                provider: CommandCompletionProvider::System,
                replacement_text,
                suffix,
                replacement_range: CommandCompletionReplacementRange {
                    start: token.start,
                    end: request.cursor,
                },
                score: (0.64 + recency_bonus(index)).min(0.9),
                source_label: source_label.to_string(),
            });
        }
        Ok(())
    }

    fn push_path_candidates(
        &self,
        request: &NormalizedCompletionRequest,
        context: &RuntimeCompletionContext,
        seen_replacements: &mut HashSet<String>,
        candidates: &mut Vec<CommandCompletionCandidate>,
    ) -> AppResult<()> {
        if !matches!(
            context.kind,
            RuntimeSessionKind::Local | RuntimeSessionKind::Ssh
        ) {
            return Ok(());
        }
        let local = context.kind == RuntimeSessionKind::Local;
        let Some(query) = path_query(&request.prefix, request.cwd.as_deref(), local) else {
            return Ok(());
        };
        let entries = if local {
            self.local_path_entries(&query.lookup_directory)
        } else if let Some(saved_session_id) = context.saved_session_id.as_deref() {
            self.remote_path_entries(saved_session_id, &query.lookup_directory)?
        } else {
            Vec::new()
        };

        for (index, entry) in entries.into_iter().enumerate() {
            if candidates.len() >= request.limit {
                break;
            }
            if !query.entry_filter.accepts(entry.kind)
                || (query.name_prefix.is_empty() && entry.name.starts_with('.'))
                || !path_name_starts_with(&entry.name, &query.name_prefix, local)
                || !is_safe_path_component(&entry.name)
            {
                continue;
            }
            let trailing_sep = if entry.kind == FileKind::Directory {
                query.separator
            } else {
                ""
            };
            let token_value = format!("{}{}{}", query.display_directory, entry.name, trailing_sep);
            let rendered = render_path_token(&token_value, query.quote, query.quote_closed, local);
            let replacement_text = format!(
                "{}{}",
                char_prefix(&request.prefix, query.token_start),
                rendered
            );
            if replacement_text == request.prefix
                || !seen_replacements.insert(replacement_text.clone())
            {
                continue;
            }
            candidates.push(CommandCompletionCandidate {
                provider: CommandCompletionProvider::Path,
                suffix: format!(
                    "{}{}",
                    strip_path_prefix_case_aware(&entry.name, &query.name_prefix, local),
                    trailing_sep
                ),
                replacement_text,
                replacement_range: CommandCompletionReplacementRange {
                    start: query.token_start,
                    end: request.cursor,
                },
                score: (0.88 + recency_bonus(index)).min(0.99),
                source_label: if local {
                    "本机路径"
                } else {
                    "远端路径"
                }
                .to_string(),
            });
        }
        Ok(())
    }

    fn boost_path_candidates_with_history(
        &self,
        store: &SqliteStore,
        request: &NormalizedCompletionRequest,
        scope_kind: Option<HistoryScopeKind>,
        scope_id: Option<&str>,
        candidates: &mut [CommandCompletionCandidate],
    ) -> AppResult<()> {
        if candidates.is_empty() {
            return Ok(());
        }
        let (Some(scope_kind), Some(scope_id)) = (scope_kind, scope_id) else {
            return Ok(());
        };
        let history = search_command_history_prefix(
            store,
            &request.prefix,
            Some(scope_kind),
            Some(scope_id),
            Some(HISTORY_SCAN_LIMIT),
        )?;
        for candidate in candidates {
            if history.iter().any(|entry| {
                historical_command_uses_path(&entry.command, &candidate.replacement_text)
            }) {
                candidate.score = (candidate.score + 0.02).min(0.99);
                candidate.source_label = format!("{} · 历史常用", candidate.source_label);
            }
        }
        Ok(())
    }

    fn route_entry_current<V>(&self, entry: &TtlCacheEntry<V>) -> bool {
        entry
            .route
            .as_ref()
            .is_none_or(|route| self.inner.refresh.current(route))
    }

    fn remote_path_entries(
        &self,
        saved_session_id: &str,
        lookup_directory: &str,
    ) -> AppResult<Vec<FileEntry>> {
        let key = remote_path_cache_key(saved_session_id, lookup_directory);
        let now = Instant::now();
        Ok(self
            .inner
            .remote_paths
            .get_if(
                &key,
                "command completion path cache lock was poisoned",
                |entry| entry.stale_until > now && self.route_entry_current(entry),
            )?
            .unwrap_or_default())
    }

    fn remote_path_cache_is_fresh(&self, key: &str) -> bool {
        self.inner
            .remote_paths
            .is_fresh(&key.to_string(), |entry| self.route_entry_current(entry))
    }

    #[cfg(test)]
    fn store_remote_path_entries(
        &self,
        saved_session_id: &str,
        requested_directory: &str,
        canonical_directory: &str,
        entries: Vec<FileEntry>,
    ) {
        self.store_remote_path_entries_for_route(
            saved_session_id,
            requested_directory,
            canonical_directory,
            entries,
            None,
        );
    }

    fn local_path_entries(&self, directory: &str) -> Vec<FileEntry> {
        let now = Instant::now();
        if let Ok(Some(cached)) = self.inner.local_paths.get_if(
            &directory.to_string(),
            "command completion local path cache lock was poisoned",
            |entry| entry.expires_at > now,
        ) {
            return cached;
        }
        let entries = list_local_path_entries(directory);
        self.inner.local_paths.insert(
            directory.to_string(),
            entries.clone(),
            LOCAL_PATH_TTL,
            Duration::ZERO,
            None,
        );
        entries
    }

    fn store_remote_path_entries_for_route(
        &self,
        saved_session_id: &str,
        requested_directory: &str,
        canonical_directory: &str,
        mut entries: Vec<FileEntry>,
        route: Option<refresh::Route>,
    ) {
        sort_path_entries(&mut entries);
        self.inner.remote_paths.insert_many(
            [
                remote_path_cache_key(saved_session_id, requested_directory),
                remote_path_cache_key(saved_session_id, canonical_directory),
            ],
            entries,
            REMOTE_PATH_TTL,
            REMOTE_PATH_STALE,
            route,
        );
    }

    fn local_commands(&self) -> AppResult<Vec<String>> {
        let now = Instant::now();
        if let Some(cached) = self.inner.local_commands.get_if(
            &(),
            "command completion local cache lock was poisoned",
            |entry| entry.expires_at > now,
        )? {
            return Ok(cached);
        }

        let commands = scan_local_commands();
        self.inner.local_commands.insert(
            (),
            commands.clone(),
            LOCAL_COMMAND_TTL,
            Duration::ZERO,
            None,
        );
        Ok(commands)
    }

    fn remote_commands(&self, saved_session_id: &str) -> AppResult<Vec<String>> {
        let now = Instant::now();
        Ok(self
            .inner
            .remote_commands
            .get_if(
                &saved_session_id.to_string(),
                "command completion remote cache lock was poisoned",
                |entry| entry.stale_until > now && self.route_entry_current(entry),
            )?
            .unwrap_or_default())
    }

    fn remote_cache_is_fresh(&self, saved_session_id: &str) -> bool {
        self.inner
            .remote_commands
            .is_fresh(&saved_session_id.to_string(), |entry| {
                self.route_entry_current(entry)
            })
    }

    #[cfg(test)]
    fn store_remote_commands(&self, saved_session_id: &str, commands: Vec<String>) {
        self.store_remote_commands_for_route(saved_session_id, commands, None);
    }

    fn store_remote_commands_for_route(
        &self,
        saved_session_id: &str,
        commands: Vec<String>,
        route: Option<refresh::Route>,
    ) {
        let commands = normalize_command_names(commands, MAX_SYSTEM_COMMANDS);
        self.inner.remote_commands.insert(
            saved_session_id.to_string(),
            commands,
            REMOTE_COMMAND_TTL,
            REMOTE_COMMAND_STALE,
            route,
        );
    }
}

struct NormalizedCompletionRequest {
    cursor: usize,
    limit: usize,
    prefix: String,
    runtime_session_id: String,
    cwd: Option<String>,
}

impl TryFrom<CommandCompletionRequest> for NormalizedCompletionRequest {
    type Error = AppError;

    fn try_from(request: CommandCompletionRequest) -> Result<Self, Self::Error> {
        let runtime_session_id = request.runtime_session_id.trim().to_string();
        if runtime_session_id.is_empty() {
            return Err(AppError::validation("运行会话 ID 不能为空"));
        }
        if request.input.chars().count() > MAX_INPUT_CHARS {
            return Err(AppError::validation("补全输入过长"));
        }
        let cursor = request.cursor.min(request.input.chars().count());
        Ok(Self {
            cursor,
            limit: request.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT),
            prefix: char_prefix(&request.input, cursor),
            runtime_session_id,
            cwd: request
                .cwd
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty() && value.chars().count() <= MAX_INPUT_CHARS),
        })
    }
}

fn build_completion_secret_resolver(
    credential_service: CredentialService,
    external_launch: Option<&ExternalLaunchService>,
) -> CompositeSshSecretResolver {
    external_launch
        .cloned()
        .unwrap_or_default()
        .composite_secret_resolver(credential_service)
}

fn emit_completion_ready(app: Option<&AppHandle>, saved_session_id: &str, kind: &'static str) {
    if let Some(app) = app {
        let _ = app.emit(
            "terminal:completion-ready",
            TerminalCompletionReadyEvent {
                saved_session_id: saved_session_id.to_string(),
                kind,
            },
        );
    }
}

fn remote_path_cache_key(saved_session_id: &str, lookup_directory: &str) -> String {
    format!("{saved_session_id}\0{lookup_directory}")
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Arc, time::SystemTime};

    use super::{remote_path_cache_key, CommandCompletionService};
    use crate::{
        models::{
            command_completion::{
                CommandCompletionCandidate, CommandCompletionProvider, CommandCompletionRequest,
            },
            history::{CommandHistoryDraft, HistoryScopeKind},
            session::{AuthMode, SavedSessionDraft, SessionType, SshOptions},
            sftp::{FileEntry, FileKind},
            terminal::RuntimeSessionKind,
        },
        services::command_completion_parser::{
            command_token, list_local_path_entries, parse_remote_command_output,
            path_command_waiting_for_argument, path_query, resolve_local_cwd,
            resolve_remote_cwd_candidate, PathEntryFilter,
        },
        storage::{history::insert_command_history, sessions::save_session, sqlite::SqliteStore},
    };

    fn ssh_draft(name: &str) -> SavedSessionDraft {
        SavedSessionDraft {
            id: None,
            name: name.to_string(),
            session_type: SessionType::Ssh,
            group_id: None,
            host: "example.test".to_string(),
            port: 22,
            username: "ops".to_string(),
            auth_mode: AuthMode::Agent,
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

    fn path_entry(name: &str, kind: FileKind) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: format!("/srv/{name}"),
            kind,
            size: 0,
            modified_at_ms: None,
            permissions: None,
        }
    }

    fn insert_history(
        store: &SqliteStore,
        scope_id: &str,
        runtime_id: &str,
        command: &str,
        cwd: Option<&str>,
        started_at_ms: i64,
    ) {
        insert_command_history(
            store,
            CommandHistoryDraft {
                scope_kind: Some(HistoryScopeKind::SavedSession),
                scope_id: Some(scope_id.to_string()),
                runtime_session_id: runtime_id.to_string(),
                command: command.to_string(),
                cwd: cwd.map(str::to_string),
                exit_code: cwd.map(|_| 0),
                started_at_ms,
                finished_at_ms: cwd.map(|_| started_at_ms + 1),
            },
        )
        .expect("history insert");
    }

    fn suggest_req(
        service: &CommandCompletionService,
        store: &SqliteStore,
        runtime_id: &str,
        input: &str,
        limit: usize,
        cwd: Option<&str>,
    ) -> Vec<CommandCompletionCandidate> {
        service
            .suggest(
                store,
                CommandCompletionRequest {
                    runtime_session_id: runtime_id.to_string(),
                    input: input.to_string(),
                    cursor: input.chars().count(),
                    limit: Some(limit),
                    cwd: cwd.map(str::to_string),
                },
            )
            .expect("completion should suggest")
    }

    fn has_replacement(candidates: &[CommandCompletionCandidate], expected: &str) -> bool {
        candidates
            .iter()
            .any(|candidate| candidate.replacement_text == expected)
    }

    #[test]
    fn command_completion_prioritizes_current_history_and_filters_sensitive_commands() {
        let store = Arc::new(SqliteStore::open_in_memory().expect("store should open"));
        let session_a = save_session(store.as_ref(), ssh_draft("A")).expect("session a");
        let session_b = save_session(store.as_ref(), ssh_draft("B")).expect("session b");

        for (scope_id, runtime_id, command, started_at_ms) in [
            (session_b.id.as_str(), "runtime-b", "git branch", 10),
            (session_a.id.as_str(), "runtime-a", "git status --short", 20),
            (session_a.id.as_str(), "runtime-a", "git status --short", 30),
            (
                session_a.id.as_str(),
                "runtime-a",
                "curl -H 'Authorization: Bearer token'",
                40,
            ),
        ] {
            insert_history(
                store.as_ref(),
                scope_id,
                runtime_id,
                command,
                None,
                started_at_ms,
            );
        }

        let service = CommandCompletionService::new();
        service.register_runtime(
            "runtime-a",
            RuntimeSessionKind::Ssh,
            Some(session_a.id.clone()),
            Some(HistoryScopeKind::SavedSession),
            Some(session_a.id.clone()),
        );

        let candidates = suggest_req(&service, store.as_ref(), "runtime-a", "git s", 5, None);
        assert_eq!(candidates[0].replacement_text, "git status --short");
        assert_eq!(candidates[0].provider, CommandCompletionProvider::History);
        assert_eq!(candidates[0].suffix, "tatus --short");
        assert!(!candidates
            .iter()
            .any(|candidate| candidate.replacement_text.contains("Bearer")));
        assert_eq!(
            candidates
                .iter()
                .filter(|candidate| candidate.replacement_text == "git status --short")
                .count(),
            1
        );
    }

    #[test]
    fn command_completion_history_prefix_survives_substring_scan_limit() {
        let store = SqliteStore::open_in_memory().expect("store should open");
        for (scope_id, cmd, ts) in [
            ("current", "zcustom current", 1),
            ("other", "zcustom current", 2),
            ("current", "zcustom current", 3),
            ("other", "zcustom global", 4),
        ] {
            insert_history(&store, scope_id, "runtime-prefix", cmd, None, ts);
        }
        for index in 0..550 {
            insert_history(
                &store,
                "current",
                "runtime-prefix",
                &format!("echo zcustom distraction-{index}"),
                None,
                100 + index,
            );
        }
        insert_history(
            &store,
            "current",
            "runtime-prefix",
            "ZCUSTOM uppercase",
            None,
            1000,
        );
        let service = CommandCompletionService::new();
        service.register_runtime(
            "runtime-prefix",
            RuntimeSessionKind::Ssh,
            Some("current".to_string()),
            Some(HistoryScopeKind::SavedSession),
            Some("current".to_string()),
        );
        let candidates = suggest_req(&service, &store, "runtime-prefix", "zcustom ", 8, None);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].replacement_text, "zcustom current");
        assert_eq!(candidates[0].suffix, "current");
        assert_eq!(candidates[0].source_label, "当前会话历史");
        assert!(!has_replacement(&candidates, "zcustom global"));
    }

    #[test]
    fn command_completion_uses_system_commands_only_at_command_position() {
        let store = Arc::new(SqliteStore::open_in_memory().expect("store should open"));
        let service = CommandCompletionService::new();
        service.register_runtime(
            "runtime-local",
            RuntimeSessionKind::Local,
            None,
            Some(HistoryScopeKind::LocalProfile),
            Some("pwsh".to_string()),
        );

        let command_position = command_token("git | ec").expect("token should exist");
        assert_eq!(command_position.name, "ec");
        assert_eq!(command_position.start, 6);
        assert!(command_token("git status").is_none());

        let candidates = suggest_req(&service, store.as_ref(), "runtime-local", "ec", 5, None);
        assert!(candidates.iter().any(|candidate| {
            candidate.provider == CommandCompletionProvider::System
                && candidate.replacement_text == "echo"
        }));
    }

    #[test]
    fn command_completion_parses_remote_command_output_with_dedup_and_limits() {
        let commands = parse_remote_command_output(
            "git\nssh\nbad command\nkubectl\ngit\nsecret=bad\ncargo\n",
            3,
        );
        assert_eq!(commands, vec!["cargo", "git", "kubectl"]);
    }

    #[test]
    fn completion_refresh_caches_have_bounded_stale_and_generation_visibility() {
        let service = CommandCompletionService::new();
        let route = service
            .inner
            .refresh
            .bind("session", "route1".into())
            .unwrap();
        service.store_remote_commands_for_route(
            "session",
            vec!["example".into()],
            Some(route.clone()),
        );
        service.store_remote_path_entries_for_route(
            "session",
            "/tmp",
            "/tmp",
            vec![path_entry("example", FileKind::File)],
            Some(route.clone()),
        );
        let past = std::time::Instant::now() - std::time::Duration::from_secs(1);
        let path_key = remote_path_cache_key("session", "/tmp");
        service
            .inner
            .remote_commands
            .lock()
            .unwrap()
            .get_mut("session")
            .unwrap()
            .expires_at = past;
        service
            .inner
            .remote_paths
            .lock()
            .unwrap()
            .get_mut(&path_key)
            .unwrap()
            .expires_at = past;
        assert!(!service.remote_cache_is_fresh("session"));
        assert!(!service.remote_path_cache_is_fresh(&path_key));
        assert_eq!(service.remote_commands("session").unwrap(), vec!["example"]);
        assert_eq!(
            service
                .remote_path_entries("session", "/tmp")
                .unwrap()
                .len(),
            1
        );
        service
            .inner
            .remote_paths
            .lock()
            .unwrap()
            .get_mut(&path_key)
            .unwrap()
            .stale_until = std::time::Instant::now();
        assert!(service
            .remote_path_entries("session", "/tmp")
            .unwrap()
            .is_empty());
        let current = service
            .inner
            .refresh
            .bind("session", "route2".into())
            .unwrap();
        assert!(service.remote_commands("session").unwrap().is_empty());
        assert!(service
            .remote_path_entries("session", "/tmp")
            .unwrap()
            .is_empty());
        assert!(!service
            .inner
            .refresh
            .publish(&route, || panic!("obsolete result")));
        assert!(service.inner.refresh.publish(&current, || {
            service.store_remote_commands_for_route(
                "session",
                vec!["current".into()],
                Some(current.clone()),
            )
        }));
        service
            .inner
            .remote_commands
            .lock()
            .unwrap()
            .get_mut("session")
            .unwrap()
            .stale_until = std::time::Instant::now();
        assert!(service.remote_commands("session").unwrap().is_empty());
    }

    #[test]
    fn completion_refresh_command_and_path_caches_are_bounded() {
        let service = CommandCompletionService::new();
        for index in 0..140 {
            let key = index.to_string();
            service.store_remote_commands(&key, vec!["example".into()]);
            service.store_remote_path_entries(
                &key,
                "/tmp",
                "/canonical",
                vec![path_entry("example", FileKind::File)],
            );
        }
        assert!(service.inner.remote_commands.lock().unwrap().len() <= 128);
        assert!(service.inner.remote_paths.lock().unwrap().len() <= 128);
    }

    #[test]
    fn completion_refresh_rereads_changed_target_and_jump_routes_before_publish() {
        let store = SqliteStore::open_in_memory().unwrap();
        let jump = save_session(&store, ssh_draft("jump")).unwrap();
        let mut target_draft = ssh_draft("target");
        target_draft.ssh_options = Some(SshOptions {
            jump_hosts: vec![jump.id.clone()],
            ..SshOptions::default()
        });
        let target = save_session(&store, target_draft).unwrap();
        let service = CommandCompletionService::new();
        let (_, _, old_route) = service
            .prepare_remote_route(&store, None, &target.id)
            .unwrap();
        let mut changed_jump = ssh_draft("jump");
        changed_jump.id = Some(jump.id);
        changed_jump.host = "changed.invalid".into();
        save_session(&store, changed_jump).unwrap();
        assert!(!service.route_still_current(&store, None, &target.id, &old_route));
        assert!(!service
            .inner
            .refresh
            .publish(&old_route, || panic!("old jump route")));
        let (_, _, new_route) = service
            .prepare_remote_route(&store, None, &target.id)
            .unwrap();
        assert!(service.route_still_current(&store, None, &target.id, &new_route));
        let mut changed_target = ssh_draft("target");
        changed_target.id = Some(target.id.clone());
        changed_target.port = 2222;
        save_session(&store, changed_target).unwrap();
        assert!(!service.route_still_current(&store, None, &target.id, &new_route));
    }

    #[test]
    fn command_completion_deduplicates_remote_refresh_inflight_by_session() {
        let service = CommandCompletionService::new();
        let first = service
            .inner
            .refresh
            .bind("session-1", "route1".into())
            .unwrap();
        let second = service
            .inner
            .refresh
            .bind("session-2", "route2".into())
            .unwrap();
        let mut probe = service
            .inner
            .refresh
            .start(&first, "host1", "commands")
            .unwrap();
        assert!(service
            .inner
            .refresh
            .start(&first, "host1", "commands")
            .is_none());
        assert!(service
            .inner
            .refresh
            .start(&second, "host2", "commands")
            .is_some());
        probe.succeeded();
        drop(probe);
        assert!(service
            .inner
            .refresh
            .start(&first, "host1", "commands")
            .is_some());
    }

    #[test]
    fn path_query_supports_relative_absolute_home_and_quoted_paths() {
        assert!(path_query("cat lo", None, false).is_none());

        let relative = path_query("cp ../lo", Some("/srv/app"), false).expect("relative path");
        assert_eq!(relative.lookup_directory, "/srv/app/..");
        assert_eq!(relative.display_directory, "../");
        assert_eq!(relative.name_prefix, "lo");

        let absolute = path_query("ls /var/lo", Some("/srv/app"), false).expect("absolute path");
        assert_eq!(absolute.lookup_directory, "/var");
        assert_eq!(absolute.display_directory, "/var/");
        assert_eq!(
            path_query("ls /var/lo", None, false)
                .expect("absolute path without cwd")
                .lookup_directory,
            "/var"
        );

        let home = path_query("cat ~/Do", Some("/srv/app"), false).expect("home path");
        assert_eq!(home.lookup_directory, "~");
        assert_eq!(home.name_prefix, "Do");
        assert!(path_query("cat ~/Do", None, false).is_some());

        let quoted = path_query("mv \"My Fi", Some("/srv/app"), false).expect("quoted path");
        assert_eq!(quoted.name_prefix, "My Fi");
        assert_eq!(quoted.quote, Some('"'));
        assert!(!quoted.quote_closed);

        let closed = path_query("cd 'lo'", Some("/srv/app"), false).expect("closed quote");
        assert_eq!(closed.name_prefix, "lo");
        assert_eq!(closed.quote, Some('\''));
        assert!(closed.quote_closed);
    }

    #[test]
    fn path_query_understands_archive_and_docker_compose_argument_positions() {
        let tar_archive = path_query("tar -czf ar", Some("/srv"), false).expect("tar archive");
        assert_eq!(tar_archive.entry_filter, PathEntryFilter::Files);
        assert_eq!(tar_archive.name_prefix, "ar");

        let tar_directory =
            path_query("tar --directory=sr", Some("/srv"), false).expect("tar directory");
        assert_eq!(tar_directory.entry_filter, PathEntryFilter::Directories);
        assert_eq!(tar_directory.name_prefix, "sr");
        assert_eq!(
            tar_directory.token_start,
            "tar --directory=".chars().count()
        );

        assert_eq!(
            path_query("zip ar", Some("/srv"), false)
                .expect("zip archive")
                .entry_filter,
            PathEntryFilter::Files
        );
        assert_eq!(
            path_query("zip archive.zip sr", Some("/srv"), false)
                .expect("zip source")
                .entry_filter,
            PathEntryFilter::Any
        );

        assert_eq!(
            path_query("unzip ar", Some("/srv"), false)
                .expect("unzip archive")
                .entry_filter,
            PathEntryFilter::Files
        );
        assert!(path_query("unzip archive.zip member", Some("/srv"), false).is_none());
        assert_eq!(
            path_query("unzip archive.zip -d sr", Some("/srv"), false)
                .expect("unzip target")
                .entry_filter,
            PathEntryFilter::Directories
        );

        assert_eq!(
            path_query("docker compose -f co", Some("/srv"), false)
                .expect("compose file")
                .entry_filter,
            PathEntryFilter::Files
        );
        let compose_inline = path_query("docker compose --file=co", Some("/srv"), false)
            .expect("inline compose file");
        assert_eq!(compose_inline.name_prefix, "co");
        assert_eq!(
            compose_inline.token_start,
            "docker compose --file=".chars().count()
        );
        assert_eq!(
            path_query("docker compose --project-directory sr", Some("/srv"), false)
                .expect("compose project directory")
                .entry_filter,
            PathEntryFilter::Directories
        );

        assert!(path_command_waiting_for_argument("tar -czf"));
        assert!(path_command_waiting_for_argument("docker compose --file"));
        assert!(!path_command_waiting_for_argument("docker compose"));
    }

    #[test]
    fn remote_path_cache_is_scoped_and_commands_filter_entry_kinds() {
        let store = Arc::new(SqliteStore::open_in_memory().expect("store should open"));
        let service = CommandCompletionService::new();
        service.register_runtime(
            "runtime-a",
            RuntimeSessionKind::Ssh,
            Some("session-a".to_string()),
            None,
            None,
        );
        service.store_remote_path_entries(
            "session-a",
            "/srv",
            "/srv",
            vec![
                path_entry("logs", FileKind::Directory),
                path_entry("local.txt", FileKind::File),
            ],
        );

        let cd = suggest_req(
            &service,
            store.as_ref(),
            "runtime-a",
            "cd lo",
            8,
            Some("/srv"),
        );
        assert!(has_replacement(&cd, "cd logs/"));
        assert!(!cd.iter().any(|c| c.replacement_text.contains("local.txt")));

        for (input, expected_dir, expected_file) in [
            ("cat lo", "cat logs/", "cat local.txt"),
            ("less lo", "less logs/", "less local.txt"),
        ] {
            let results = suggest_req(
                &service,
                store.as_ref(),
                "runtime-a",
                input,
                8,
                Some("/srv"),
            );
            assert!(has_replacement(&results, expected_dir));
            assert!(has_replacement(&results, expected_file));
        }

        let mkdir = suggest_req(
            &service,
            store.as_ref(),
            "runtime-a",
            "mkdir lo",
            8,
            Some("/srv"),
        );
        assert_eq!(mkdir.len(), 1);
        assert_eq!(mkdir[0].replacement_text, "mkdir logs/");

        let closed_quote = suggest_req(
            &service,
            store.as_ref(),
            "runtime-a",
            "cd 'lo'",
            8,
            Some("/srv"),
        );
        assert!(has_replacement(&closed_quote, "cd 'logs/'"));

        service.store_remote_path_entries(
            "session-a",
            "/srv",
            "/srv",
            [
                "safe file",
                "bad;touch pwn",
                "bad$(touch pwn)",
                "bad`id`",
                "bad\r\ncommand",
                "bad'quote",
            ]
            .into_iter()
            .map(|name| path_entry(name, FileKind::File))
            .collect(),
        );
        let safe = suggest_req(
            &service,
            store.as_ref(),
            "runtime-a",
            "cat ",
            20,
            Some("/srv"),
        );
        assert!(has_replacement(&safe, "cat 'safe file'"));
        assert!(!safe.iter().any(|c| {
            ["touch", "`id`", "command", "quote"]
                .iter()
                .any(|bad| c.replacement_text.contains(bad))
        }));
        assert!(service
            .remote_path_entries("session-b", "/srv")
            .expect("session-b cache")
            .is_empty());
        let route = service
            .inner
            .refresh
            .bind("session-a", "route".into())
            .unwrap();
        let _probe = service
            .inner
            .refresh
            .start(&route, "host-a", "path:/tmp")
            .unwrap();
        assert!(service
            .inner
            .refresh
            .start(&route, "host-a", "path:/tmp")
            .is_none());

        for index in 0..200 {
            let directory = format!("/cache-{index}");
            service.store_remote_path_entries(
                "session-a",
                &directory,
                &directory,
                vec![path_entry("entry", FileKind::File)],
            );
        }
        assert!(service.inner.remote_paths.lock().expect("path cache").len() <= 128);
    }

    #[test]
    fn path_commands_never_fall_back_to_history_when_the_directory_has_no_match() {
        let store = Arc::new(SqliteStore::open_in_memory().expect("store should open"));
        let session = save_session(store.as_ref(), ssh_draft("path context")).expect("session");
        insert_history(
            store.as_ref(),
            &session.id,
            "runtime-path",
            "cd config",
            Some("/root"),
            10,
        );
        insert_history(
            store.as_ref(),
            &session.id,
            "runtime-path",
            "cd ssh",
            Some("/root"),
            20,
        );

        let service = CommandCompletionService::new();
        service.register_runtime(
            "runtime-path",
            RuntimeSessionKind::Ssh,
            Some(session.id.clone()),
            Some(HistoryScopeKind::SavedSession),
            Some(session.id.clone()),
        );
        service.store_remote_path_entries(
            &session.id,
            "/root",
            "/root",
            [".cache", "snap", "ssh", ".vim"]
                .into_iter()
                .map(|name| path_entry(name, FileKind::Directory))
                .collect(),
        );

        for input in ["cd", "cd c"] {
            let candidates = suggest_req(
                &service,
                store.as_ref(),
                "runtime-path",
                input,
                8,
                Some("/root"),
            );
            assert!(candidates.is_empty(), "unexpected candidates for {input:?}");
        }

        let visible = suggest_req(
            &service,
            store.as_ref(),
            "runtime-path",
            "cd s",
            8,
            Some("/root"),
        );
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].replacement_text, "cd ssh/");
        assert_eq!(visible[0].source_label, "远端路径 · 历史常用");
        assert!(visible
            .iter()
            .all(|c| c.provider == CommandCompletionProvider::Path));
        assert!(has_replacement(&visible, "cd snap/"));
        assert!(has_replacement(&visible, "cd ssh/"));

        let root = suggest_req(
            &service,
            store.as_ref(),
            "runtime-path",
            "cd ",
            8,
            Some("/root"),
        );
        assert!(root.iter().all(
            |c| !c.replacement_text.contains(".cache") && !c.replacement_text.contains(".vim")
        ));

        let hidden = suggest_req(
            &service,
            store.as_ref(),
            "runtime-path",
            "cd .",
            8,
            Some("/root"),
        );
        assert!(has_replacement(&hidden, "cd .cache/"));
    }

    #[test]
    fn archive_and_compose_commands_keep_matching_navigation_directories() {
        let store = Arc::new(SqliteStore::open_in_memory().expect("store should open"));
        let service = CommandCompletionService::new();
        service.register_runtime(
            "runtime-tools",
            RuntimeSessionKind::Ssh,
            Some("session-tools".to_string()),
            None,
            None,
        );
        service.store_remote_path_entries(
            "session-tools",
            "/srv",
            "/srv",
            vec![
                path_entry("archive.zip", FileKind::File),
                path_entry("compose.yaml", FileKind::File),
                path_entry("config", FileKind::Directory),
                path_entry("src", FileKind::Directory),
            ],
        );

        for (input, expected) in [
            ("tar -xf ar", "tar -xf archive.zip"),
            ("unzip ar", "unzip archive.zip"),
            ("zip archive.zip s", "zip archive.zip src/"),
            ("tar -czf backup.tar s", "tar -czf backup.tar src/"),
            ("docker compose -f co", "docker compose -f compose.yaml"),
            (
                "docker compose --file=co",
                "docker compose --file=compose.yaml",
            ),
            (
                "docker compose --project-directory c",
                "docker compose --project-directory config/",
            ),
        ] {
            let candidates = suggest_req(
                &service,
                store.as_ref(),
                "runtime-tools",
                input,
                8,
                Some("/srv"),
            );
            assert!(
                candidates
                    .iter()
                    .all(|c| c.provider == CommandCompletionProvider::Path),
                "unexpected provider for {input:?}"
            );
            assert!(
                has_replacement(&candidates, expected),
                "missing expected candidate for {input:?}"
            );
        }

        let compose_files = suggest_req(
            &service,
            store.as_ref(),
            "runtime-tools",
            "docker compose -f ",
            8,
            Some("/srv"),
        );
        assert!(compose_files
            .iter()
            .any(|c| c.replacement_text.ends_with("config/")));
    }

    #[test]
    fn local_path_listing_scans_past_two_hundred_entries_before_sorting() {
        let unique = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("zterm-completion-{}-{unique}", std::process::id()));
        fs::create_dir(&directory).expect("create test directory");
        for index in 0..205 {
            fs::write(directory.join(format!("entry-{index:03}")), b"").expect("create entry");
        }
        fs::write(directory.join("zzz-match"), b"").expect("create matching entry");

        let entries = list_local_path_entries(&directory.to_string_lossy());
        assert!(entries.iter().any(|entry| entry.name == "zzz-match"));
        fs::remove_dir_all(&directory).expect("remove test directory");
    }

    #[test]
    fn cwd_resolution_keeps_local_no_arg_rejects_missing_and_remote_no_arg_uses_home() {
        let current = std::env::current_dir().expect("current directory");
        assert_eq!(
            resolve_local_cwd(Some(&current.to_string_lossy()), None),
            Some(
                fs::canonicalize(&current)
                    .expect("canonical current directory")
                    .to_string_lossy()
                    .to_string()
            )
        );
        assert!(resolve_local_cwd(
            Some(&current.to_string_lossy()),
            Some("definitely-missing-zterm-directory")
        )
        .is_none());
        assert_eq!(
            resolve_remote_cwd_candidate(Some("/srv"), None, Some("/home/ops"))
                .expect("remote home"),
            "/home/ops"
        );
    }

    #[test]
    fn remote_path_completion_preserves_entries_past_two_hundred_and_supports_symlinks_and_parentheses(
    ) {
        let store = Arc::new(SqliteStore::open_in_memory().expect("store should open"));
        let service = CommandCompletionService::default();
        service.register_runtime(
            "runtime-large",
            RuntimeSessionKind::Ssh,
            Some("session-large".to_string()),
            None,
            None,
        );
        let mut entries = (0..240)
            .map(|index| path_entry(&format!("entry-{index:03}"), FileKind::File))
            .collect::<Vec<_>>();
        entries.extend([
            path_entry("zzz-nginx", FileKind::Directory),
            path_entry("current", FileKind::Symlink),
            path_entry("report (1).txt", FileKind::File),
            path_entry("deploy.sh", FileKind::File),
        ]);
        service.store_remote_path_entries("session-large", "/etc", "/etc", entries);

        for (input, cwd, expected) in [
            ("cd /etc/zzz", "/", "cd /etc/zzz-nginx/"),
            ("cd /etc/cur", "/", "cd /etc/current"),
            ("python3 /etc/rep", "/", "python3 '/etc/report (1).txt'"),
            (
                "kubectl apply -f /etc/dep",
                "/",
                "kubectl apply -f /etc/deploy.sh",
            ),
            ("./dep", "/etc", "./deploy.sh"),
        ] {
            let candidates = suggest_req(
                &service,
                store.as_ref(),
                "runtime-large",
                input,
                8,
                Some(cwd),
            );
            assert!(
                has_replacement(&candidates, expected),
                "missing expected candidate {expected:?} for {input:?}"
            );
        }
    }
}
