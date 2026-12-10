// Author: Liz
//! Unified native SSH transport, host-key verification, client configuration,
//! and authentication helpers shared by interactive terminals, command execution,
//! and SFTP connections.
use std::{
    fmt,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use russh::{
    client,
    keys::{
        self, agent::AgentIdentity, load_secret_key, PrivateKey, PrivateKeyWithHashAlg, PublicKey,
    },
};
use tokio::sync::mpsc as tokio_mpsc;

use crate::{
    error::{AppError, AppResult},
    models::session::{AuthMode, SavedSession, SessionType},
    services::{
        ssh_command_service::SshCommandSecretResolver,
        ssh_host_key::VerifiedHostKey,
        ssh_native_proxy::spawn_target_stream,
        ssh_native_tunnels::ForwardedTcpip,
    },
    validation::required_text,
};

pub(crate) const SSH_WINDOW_SIZE: u32 = 16 * 1024 * 1024;
pub(crate) const SSH_MAX_PACKET_SIZE: u32 = 32_768;

pub(crate) fn ssh_client_config(
    inactivity_timeout: Option<Duration>,
    keepalive_interval: Option<Duration>,
    keepalive_max: Option<usize>,
) -> Arc<client::Config> {
    let mut config = client::Config {
        inactivity_timeout,
        keepalive_interval,
        window_size: SSH_WINDOW_SIZE,
        maximum_packet_size: SSH_MAX_PACKET_SIZE,
        ..Default::default()
    };
    if let Some(max) = keepalive_max {
        config.keepalive_max = max;
    }
    Arc::new(config)
}

#[derive(Debug)]
pub(crate) struct SshClientHandler {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) verified_keys: Option<Arc<Mutex<Vec<VerifiedHostKey>>>>,
    pub(crate) forwarded: Option<tokio_mpsc::Sender<ForwardedTcpip>>,
    pub(crate) windows_server: Option<Arc<AtomicBool>>,
}

impl SshClientHandler {
    pub(crate) fn for_command(
        host: String,
        port: u16,
        verified_keys: Arc<Mutex<Vec<VerifiedHostKey>>>,
    ) -> Self {
        Self {
            host,
            port,
            verified_keys: Some(verified_keys),
            forwarded: None,
            windows_server: None,
        }
    }

    pub(crate) fn for_terminal(
        host: String,
        port: u16,
        forwarded: tokio_mpsc::Sender<ForwardedTcpip>,
        windows_server: Option<Arc<AtomicBool>>,
    ) -> Self {
        Self {
            host,
            port,
            verified_keys: None,
            forwarded: Some(forwarded),
            windows_server,
        }
    }
}

impl client::Handler for SshClientHandler {
    type Error = russh::Error;

    async fn channel_open_confirmation(
        &mut self,
        _: russh::ChannelId,
        _: u32,
        _: u32,
        session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        if let Some(windows) = &self.windows_server {
            windows.store(
                String::from_utf8_lossy(session.remote_sshid())
                    .to_ascii_lowercase()
                    .contains("windows"),
                Ordering::SeqCst,
            );
        }
        Ok(())
    }

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
        let verified =
            VerifiedHostKey::verify(&self.host, self.port, server_public_key).map_err(|error| {
                russh::Error::IO(std::io::Error::other(format!(
                    "SSH 主机密钥校验失败: {error}"
                )))
            })?;
        if let Some(verified_keys) = &self.verified_keys {
            let mut recorded = verified_keys
                .lock()
                .map_err(|_| russh::Error::IO(std::io::Error::other("SSH 主机密钥记录锁不可用")))?;
            if !recorded.contains(&verified) {
                recorded.push(verified);
            }
        }
        Ok(true)
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<client::Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        // Never wait for channel IO inside the SSH driver callback.
        let Some(forwarded) = &self.forwarded else {
            session.close(channel.id())?;
            return Ok(());
        };
        if let Err(rejected) = forwarded.try_send(ForwardedTcpip {
            channel,
            connected_address: connected_address.to_owned(),
            connected_port,
        }) {
            let incoming = rejected.into_inner();
            session.close(incoming.channel.id())?;
        }
        Ok(())
    }
}

pub(crate) async fn connect_hop_direct_or_proxy(
    host: &str,
    port: u16,
    username: &str,
    proxy_command: Option<&str>,
    jump_hosts: &[String],
    config: Arc<client::Config>,
    handler: SshClientHandler,
) -> AppResult<client::Handle<SshClientHandler>> {
    if let Some(stream) = spawn_target_stream(host, port, username, proxy_command, jump_hosts)? {
        client::connect_stream(config, stream, handler)
            .await
            .map_err(russh_error)
    } else {
        client::connect(config, (host, port), handler)
            .await
            .map_err(russh_error)
    }
}

pub(crate) async fn connect_hop_through(
    upstream: &client::Handle<SshClientHandler>,
    host: &str,
    port: u16,
    config: Arc<client::Config>,
    handler: SshClientHandler,
) -> AppResult<client::Handle<SshClientHandler>> {
    let channel = upstream
        .channel_open_direct_tcpip(host, u32::from(port), "127.0.0.1", 0)
        .await
        .map_err(russh_error)?;
    client::connect_stream(config, channel.into_stream(), handler)
        .await
        .map_err(russh_error)
}

pub(crate) struct NativeAuthInteraction {
    pub(crate) input: tokio_mpsc::UnboundedReceiver<Vec<u8>>,
    pub(crate) output: tokio_mpsc::Sender<Vec<u8>>,
    pub(crate) pending: Arc<AtomicBool>,
}

impl NativeAuthInteraction {
    pub(crate) async fn answer(
        &mut self,
        name: &str,
        instructions: &str,
        prompt: &str,
        echo: bool,
    ) -> AppResult<String> {
        fn clean(value: &str) -> String {
            value
                .chars()
                .filter(|ch| !ch.is_control() || *ch == '\n')
                .take(2048)
                .collect()
        }
        while self.input.try_recv().is_ok() {}
        self.pending.store(true, Ordering::SeqCst);
        struct Reset(Arc<AtomicBool>);
        impl Drop for Reset {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _reset = Reset(Arc::clone(&self.pending));
        self.output
            .send(
                format!(
                    "\r\n[SSH 认证] {} {}\r\n{}",
                    clean(name),
                    clean(instructions),
                    clean(prompt)
                )
                .into_bytes(),
            )
            .await
            .map_err(|_| AppError::ssh("SSH 终端已关闭"))?;
        let mut answer = Vec::new();
        while let Some(input) = self.input.recv().await {
            for byte in input {
                match byte {
                    b'\r' | b'\n' => {
                        self.output
                            .send(b"\r\n".to_vec())
                            .await
                            .map_err(|_| AppError::ssh("SSH 终端已关闭"))?;
                        return String::from_utf8(answer)
                            .map_err(|_| AppError::credential("SSH 认证响应必须是 UTF-8 文本"));
                    }
                    3 => return Err(AppError::credential("SSH 认证已取消")),
                    8 | 127 => {
                        answer.pop();
                    }
                    byte if !byte.is_ascii_control() => {
                        if answer.len() >= 4096 {
                            return Err(AppError::credential("SSH 认证响应过长"));
                        }
                        answer.push(byte);
                        if echo {
                            let _ = self.output.send(vec![byte]).await;
                        }
                    }
                    _ => {}
                }
            }
        }
        Err(AppError::ssh("SSH 终端已关闭"))
    }
}

pub(crate) async fn authenticate_password<H: client::Handler>(
    handle: &mut client::Handle<H>,
    username: String,
    password: String,
) -> AppResult<bool> {
    handle
        .authenticate_password(username, password)
        .await
        .map_err(russh_error)
        .map(|result| result.success())
}

pub(crate) async fn authenticate_keyboard_password<H: client::Handler>(
    handle: &mut client::Handle<H>,
    username: String,
    password: Option<&str>,
    interaction: &mut NativeAuthInteraction,
) -> AppResult<bool> {
    use client::KeyboardInteractiveAuthResponse as Response;
    let mut response = handle
        .authenticate_keyboard_interactive_start(username, None)
        .await
        .map_err(russh_error)?;
    for _ in 0..8 {
        match response {
            Response::Success => return Ok(true),
            Response::Failure { .. } => return Ok(false),
            Response::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                let mut answers = Vec::with_capacity(prompts.len());
                for prompt in prompts {
                    if let Some(password) =
                        password.filter(|_| is_password_prompt(&prompt.prompt, prompt.echo))
                    {
                        answers.push(password.to_owned());
                    } else {
                        answers.push(
                            interaction
                                .answer(&name, &instructions, &prompt.prompt, prompt.echo)
                                .await?,
                        );
                    }
                }
                response = handle
                    .authenticate_keyboard_interactive_respond(answers)
                    .await
                    .map_err(russh_error)?;
            }
        }
    }
    Err(AppError::credential("SSH 交互认证轮次过多"))
}

fn is_password_prompt(prompt: &str, echo: bool) -> bool {
    let prompt = prompt.trim().to_lowercase();
    !echo
        && matches!(
            prompt.as_str(),
            "password:" | "password" | "密码:" | "密码："
        )
}

pub(crate) async fn authenticate_private_key_path<H: client::Handler>(
    handle: &mut client::Handle<H>,
    username: String,
    identity_file: &std::path::Path,
    passphrase: Option<&str>,
) -> AppResult<bool> {
    let key = load_secret_key(identity_file, passphrase).map_err(key_error)?;
    authenticate_private_key(handle, username, key).await
}

pub(crate) async fn authenticate_private_key<H: client::Handler>(
    handle: &mut client::Handle<H>,
    username: String,
    key: PrivateKey,
) -> AppResult<bool> {
    let hash = handle
        .best_supported_rsa_hash()
        .await
        .map_err(russh_error)?
        .flatten();
    handle
        .authenticate_publickey(username, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
        .await
        .map_err(russh_error)
        .map(|result| result.success())
}

pub(crate) async fn authenticate_agent<H: client::Handler>(
    handle: &mut client::Handle<H>,
    username: String,
) -> AppResult<bool> {
    authenticate_agent_matching(handle, username, None).await
}

pub(crate) async fn authenticate_agent_matching<H: client::Handler>(
    handle: &mut client::Handle<H>,
    username: String,
    allowed: Option<&[PublicKey]>,
) -> AppResult<bool> {
    let mut agent = connect_agent().await?;
    let identities = agent.request_identities().await.map_err(agent_error)?;
    for identity in identities {
        let key = match &identity {
            AgentIdentity::PublicKey { key, .. } => key.clone(),
            AgentIdentity::Certificate { .. } => identity.public_key().into_owned(),
        };
        if allowed.is_some_and(|allowed| {
            !allowed
                .iter()
                .any(|selected| selected.key_data() == key.key_data())
        }) {
            continue;
        }
        let hash = handle
            .best_supported_rsa_hash()
            .await
            .map_err(russh_error)?
            .flatten();
        let result = handle
            .authenticate_publickey_with(username.clone(), key, hash, &mut agent)
            .await
            .map_err(|error| AppError::credential(format!("SSH agent 认证失败: {error}")))?;
        if result.success() {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(unix)]
async fn connect_agent() -> AppResult<
    keys::agent::client::AgentClient<Box<dyn keys::agent::client::AgentStream + Send + Unpin>>,
> {
    keys::agent::client::AgentClient::connect_env()
        .await
        .map(|client| client.dynamic())
        .map_err(agent_error)
}

#[cfg(windows)]
async fn connect_agent() -> AppResult<
    keys::agent::client::AgentClient<Box<dyn keys::agent::client::AgentStream + Send + Unpin>>,
> {
    const OPENSSH_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

    match keys::agent::client::AgentClient::connect_named_pipe(OPENSSH_AGENT_PIPE).await {
        Ok(client) => Ok(client.dynamic()),
        Err(openssh_error) => keys::agent::client::AgentClient::connect_pageant()
            .await
            .map(|client| client.dynamic())
            .map_err(|pageant_error| {
                AppError::credential(format!(
                    "SSH agent 连接失败: OpenSSH agent ({OPENSSH_AGENT_PIPE}) {openssh_error}; Pageant {pageant_error}"
                ))
            }),
    }
}

#[cfg(not(any(unix, windows)))]
async fn connect_agent() -> AppResult<
    keys::agent::client::AgentClient<Box<dyn keys::agent::client::AgentStream + Send + Unpin>>,
> {
    Err(AppError::unsupported("当前平台不支持 SSH agent 认证"))
}

pub(crate) fn required_credential_ref<'a>(
    session: &'a SavedSession,
    message: &str,
) -> AppResult<&'a str> {
    session
        .credential_ref
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AppError::validation(message))
}

pub(crate) fn matching_jump_session<'a>(
    jump_host: &str,
    all_sessions: &'a [SavedSession],
    current_session_id: &str,
) -> Option<&'a SavedSession> {
    let normalized = normalize_auth_target(jump_host);
    if normalized.is_empty() {
        return None;
    }
    all_sessions.iter().find(|candidate| {
        candidate.session_type == SessionType::Ssh
            && candidate.id != current_session_id
            && (normalized == normalize_auth_target(&ssh_prompt_target(candidate))
                || normalized == normalize_auth_target(&ssh_jump_target(candidate))
                || normalized == normalize_auth_target(&candidate.id))
    })
}

pub(crate) fn ssh_prompt_target(session: &SavedSession) -> String {
    if session.username.trim().is_empty() {
        session.host.trim().to_string()
    } else {
        format!("{}@{}", session.username.trim(), session.host.trim())
    }
}

fn ssh_jump_target(session: &SavedSession) -> String {
    let target = ssh_prompt_target(session);
    if session.port == 22 {
        target
    } else {
        format!("{target}:{}", session.port)
    }
}

fn normalize_auth_target(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

pub(crate) fn russh_error(error: russh::Error) -> AppError {
    AppError::ssh(error.to_string())
}

pub(crate) fn key_error(error: keys::Error) -> AppError {
    AppError::credential(format!("SSH 私钥解析失败: {error}"))
}

pub(crate) fn agent_error(error: keys::Error) -> AppError {
    AppError::credential(format!("SSH agent 连接失败: {error}"))
}

#[derive(Clone)]
pub(crate) enum SshSessionAuth {
    Agent,
    None,
    Password(String),
    PrivateKey {
        identity_file: PathBuf,
        passphrase: Option<String>,
    },
}

impl fmt::Debug for SshSessionAuth {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Agent => formatter.write_str("Agent"),
            Self::None => formatter.write_str("None"),
            Self::Password(_) => formatter.write_str("Password(<redacted>)"),
            Self::PrivateKey {
                identity_file,
                passphrase,
            } => formatter
                .debug_struct("PrivateKey")
                .field("identity_file", identity_file)
                .field(
                    "passphrase",
                    &passphrase
                        .as_ref()
                        .map(|_| "<redacted>")
                        .unwrap_or("<none>"),
                )
                .finish(),
        }
    }
}

pub(crate) struct ResolvedSshEndpoint {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) username: String,
    pub(crate) auth: SshSessionAuth,
    pub(crate) credential_ref: Option<String>,
    pub(crate) identity_file: Option<PathBuf>,
}

pub(crate) fn resolve_ssh_session_endpoint(
    session: &SavedSession,
    secrets: &dyn SshCommandSecretResolver,
) -> AppResult<ResolvedSshEndpoint> {
    let host = required_text("主机", &session.host)?;
    let username = required_text("用户名", &session.username)?;
    if session.port == 0 {
        return Err(AppError::validation("端口必须大于 0"));
    }
    let mut credential_ref = None;
    let mut identity_file_for_key = None;
    let auth = match session.auth_mode {
        AuthMode::Password => {
            let required = required_credential_ref(session, "密码认证需要凭据引用")?;
            credential_ref = Some(required.to_string());
            SshSessionAuth::Password(secrets.secret_for(required)?)
        }
        AuthMode::Key => {
            let identity_file = session
                .ssh_options
                .as_ref()
                .and_then(|options| options.identity_file.as_deref())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| AppError::validation("密钥认证需要 ssh_options.identity_file"))?;
            if identity_file.contains('\n')
                || identity_file.contains('\r')
                || identity_file.contains('\0')
            {
                return Err(AppError::validation("identity_file 不能包含控制字符"));
            }
            let identity_path = PathBuf::from(identity_file);
            identity_file_for_key = Some(identity_path.clone());
            credential_ref = session.credential_ref.clone();
            let passphrase = session
                .credential_ref
                .as_deref()
                .map(|credential_ref| secrets.secret_for(credential_ref))
                .transpose()?;
            SshSessionAuth::PrivateKey {
                identity_file: identity_path,
                passphrase,
            }
        }
        AuthMode::Agent => SshSessionAuth::Agent,
        AuthMode::None => SshSessionAuth::None,
    };
    Ok(ResolvedSshEndpoint {
        host,
        port: session.port,
        username,
        auth,
        credential_ref,
        identity_file: identity_file_for_key,
    })
}

pub(crate) async fn authenticate_session_auth<H: client::Handler>(
    handle: &mut client::Handle<H>,
    username: String,
    auth: &SshSessionAuth,
) -> AppResult<bool> {
    match auth {
        SshSessionAuth::Password(password) => {
            authenticate_password(handle, username, password.clone()).await
        }
        SshSessionAuth::PrivateKey {
            identity_file,
            passphrase,
        } => {
            authenticate_private_key_path(handle, username, identity_file, passphrase.as_deref())
                .await
        }
        SshSessionAuth::Agent => authenticate_agent(handle, username).await,
        SshSessionAuth::None => handle
            .authenticate_none(username)
            .await
            .map_err(russh_error)
            .map(|result| result.success()),
    }
}

pub(crate) fn ssh_auth_failed(username: &str, host: &str, port: u16) -> AppError {
    AppError::credential(format!("SSH 认证失败: {username}@{host}:{port}"))
}

pub(crate) async fn disconnect_ssh_handles(
    target: &client::Handle<SshClientHandler>,
    jumps: &[client::Handle<SshClientHandler>],
    message: &str,
) {
    let _ = target
        .disconnect(russh::Disconnect::ByApplication, message, "")
        .await;
    for jump in jumps.iter().rev() {
        let _ = jump
            .disconnect(russh::Disconnect::ByApplication, message, "")
            .await;
    }
}
