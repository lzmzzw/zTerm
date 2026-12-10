// Author: Liz
mod common;

use zterm_lib::{
    error::AppError,
    models::session::{
        AuthMode, FtpOptions, LocalEnvironmentVariable, LocalOptions, RdpOptions,
        SavedSessionDraft, SessionType, SshContainerOptions, SshOptions, SshTunnel, SshTunnelKind,
    },
    storage::sessions::{delete_session_group, list_sessions, save_session, save_session_group},
};

fn ssh_draft(group_id: Option<String>) -> SavedSessionDraft {
    SavedSessionDraft {
        group_id,
        tags: vec!["prod".to_string(), "ops".to_string()],
        ..common::ssh_session_draft(
            None,
            "生产跳板机",
            "10.0.0.10",
            "deploy",
            AuthMode::Key,
            Some("cred-prod".to_string()),
        )
    }
}

fn rdp_draft() -> SavedSessionDraft {
    SavedSessionDraft {
        credential_ref: Some("cred-rdp".to_string()),
        tags: vec!["windows".to_string()],
        sort_order: 1,
        ..common::rdp_session_draft(
            "办公 RDP",
            "rdp.example.test",
            "ops",
            Some(RdpOptions {
                domain: Some("CORP".to_string()),
                width: 1440,
                height: 900,
                color_depth: 24,
                redirect_clipboard: true,
                fullscreen: false,
            }),
        )
    }
}

fn local_draft() -> SavedSessionDraft {
    SavedSessionDraft {
        tags: vec!["local".to_string()],
        sort_order: 2,
        ..common::local_session_draft(
            "本机 PowerShell",
            Some(LocalOptions {
                profile_id: Some("pwsh".to_string()),
                working_directory: Some("C:\\Users\\ops".to_string()),
                environment: vec![LocalEnvironmentVariable {
                    name: "ZTERM_ENV".to_string(),
                    value: "enabled".to_string(),
                }],
            }),
        )
    }
}

#[test]
fn sessions_can_save_and_list_ssh_and_rdp_entries() {
    let store = common::open_memory_store();
    let group = save_session_group(&store, common::group_draft(None, "生产环境"))
        .expect("group should save");

    let ssh =
        save_session(&store, ssh_draft(Some(group.id.clone()))).expect("ssh session should save");
    assert!(ssh
        .ssh_options
        .as_ref()
        .and_then(|options| options.container.as_ref())
        .is_some_and(|container| container.enabled && container.runtime == "docker"));
    let rdp = save_session(&store, rdp_draft()).expect("rdp session should save");
    let list = list_sessions(&store).expect("sessions should list");

    assert_eq!(list.groups, vec![group]);
    assert_eq!(list.sessions.len(), 2);
    assert!(list.sessions.iter().any(|session| {
        session.id == ssh.id
            && session.name == "生产跳板机"
            && session.session_type == SessionType::Ssh
            && session.tags == ["prod", "ops"]
    }));
    assert!(list.sessions.iter().any(|session| {
        session.id == rdp.id
            && session.session_type == SessionType::Rdp
            && session.rdp_options.as_ref().is_some_and(|options| {
                options.domain.as_deref() == Some("CORP") && options.redirect_clipboard
            })
    }));
}

#[test]
fn sessions_can_save_local_entries_and_ssh_tunnels() {
    let store = common::open_memory_store();
    let mut ssh_draft = ssh_draft(None);
    ssh_draft.ssh_options = Some(SshOptions {
        connect_timeout_ms: Some(10_000),
        keepalive_interval_ms: Some(30_000),
        proxy_command: Some("nc jump 22".to_string()),
        identity_file: None,
        jump_hosts: vec!["jump-1".to_string(), "jump-2".to_string()],
        tunnels: vec![
            SshTunnel {
                mode: Some("host_service".to_string()),
                name: Some("PostgreSQL 隧道".to_string()),
                kind: SshTunnelKind::Local,
                auto_open: true,
                bind_address: Some("127.0.0.1".to_string()),
                local_port: Some(15432),
                remote_host: Some("db.internal".to_string()),
                remote_port: Some(5432),
            },
            SshTunnel {
                mode: Some("socks".to_string()),
                name: Some("本机 SOCKS".to_string()),
                kind: SshTunnelKind::Dynamic,
                auto_open: false,
                bind_address: Some("127.0.0.1".to_string()),
                local_port: Some(1080),
                remote_host: None,
                remote_port: None,
            },
        ],
        container: Some(SshContainerOptions {
            enabled: true,
            runtime: "docker".to_string(),
            container: "api".to_string(),
            shell: Some("/bin/sh".to_string()),
            user: Some("app".to_string()),
            workdir: Some("/srv/app".to_string()),
        }),
    });

    let ssh = save_session(&store, ssh_draft).expect("ssh session with tunnels should save");
    let local = save_session(&store, local_draft()).expect("local session should save");
    let list = list_sessions(&store).expect("sessions should list");

    let listed_ssh = list
        .sessions
        .iter()
        .find(|session| session.id == ssh.id)
        .expect("ssh session should list");
    assert_eq!(
        listed_ssh
            .ssh_options
            .as_ref()
            .expect("ssh options should persist")
            .tunnels
            .len(),
        2
    );
    assert_eq!(
        listed_ssh
            .ssh_options
            .as_ref()
            .expect("ssh options should persist")
            .tunnels[0]
            .name
            .as_deref(),
        Some("PostgreSQL 隧道")
    );
    assert_eq!(
        listed_ssh
            .ssh_options
            .as_ref()
            .expect("ssh options should persist")
            .tunnels[0]
            .mode
            .as_deref(),
        Some("host_service")
    );
    assert_eq!(
        listed_ssh
            .ssh_options
            .as_ref()
            .expect("ssh options should persist")
            .jump_hosts,
        ["jump-1", "jump-2"]
    );

    let listed_local = list
        .sessions
        .iter()
        .find(|session| session.id == local.id)
        .expect("local session should list");
    assert_eq!(listed_local.session_type, SessionType::Local);
    assert_eq!(
        listed_local
            .local_options
            .as_ref()
            .and_then(|options| options.profile_id.as_deref()),
        Some("pwsh")
    );
    assert_eq!(
        listed_local
            .local_options
            .as_ref()
            .expect("local options should persist")
            .environment,
        [LocalEnvironmentVariable {
            name: "ZTERM_ENV".to_string(),
            value: "enabled".to_string()
        }]
    );
    assert_eq!(
        listed_ssh
            .ssh_options
            .as_ref()
            .and_then(|options| options.container.as_ref())
            .map(|container| container.container.as_str()),
        Some("api")
    );
}

#[test]
fn non_empty_group_delete_returns_validation_error() {
    let store = common::open_memory_store();
    let group = save_session_group(&store, common::group_draft(None, "生产环境"))
        .expect("group should save");
    save_session(&store, ssh_draft(Some(group.id.clone()))).expect("ssh session should save");

    let error =
        delete_session_group(&store, &group.id).expect_err("non-empty group should not delete");

    assert!(matches!(error, AppError::Validation(message) if message.contains("分组下仍有会话")));
}

#[test]
fn ftp_and_sftp_sessions_persist_protocol_types_and_ftp_options() {
    let store = common::open_memory_store();
    let ftp = save_session(
        &store,
        SavedSessionDraft {
            credential_ref: Some("credential:ftp".to_string()),
            ..common::ftp_session_draft(
                "FTP Upload",
                "ftp.example.test",
                "ops",
                Some(FtpOptions {
                    connect_timeout_ms: Some(10_000),
                    initial_directory: Some("/incoming".to_string()),
                    passive_mode: true,
                    anonymous: false,
                }),
            )
        },
    )
    .expect("FTP session should save");
    let sftp = save_session(
        &store,
        SavedSessionDraft {
            credential_ref: Some("credential:sftp".to_string()),
            sort_order: 1,
            ..common::sftp_session_draft("SFTP Upload", "sftp.example.test", "ops")
        },
    )
    .expect("SFTP session should save");

    let sessions = list_sessions(&store)
        .expect("sessions should list")
        .sessions;
    let listed_ftp = sessions
        .iter()
        .find(|session| session.id == ftp.id)
        .expect("FTP should list");
    assert_eq!(listed_ftp.session_type, SessionType::Ftp);
    assert_eq!(
        listed_ftp
            .ftp_options
            .as_ref()
            .and_then(|options| options.initial_directory.as_deref()),
        Some("/incoming")
    );
    assert_eq!(
        sessions
            .iter()
            .find(|session| session.id == sftp.id)
            .map(|session| session.session_type),
        Some(SessionType::Sftp)
    );
}
