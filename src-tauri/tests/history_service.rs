// Author: Liz
mod common;

use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use zterm_lib::{
    error::AppError,
    models::{
        history::{HistoryScopeKind, HistorySearchOptions},
        session::{AuthMode, LocalOptions, SavedSession, SavedSessionDraft, SessionType},
    },
    services::command_history_service::CommandHistoryService,
    storage::{
        history::{
            clear_command_history, delete_command_history_entries, delete_session_command_group,
            insert_command_history, list_session_command_groups, save_session_command_group,
            search_command_history,
        },
        sessions::save_session,
        sqlite::SqliteStore,
    },
};

fn ssh_draft(name: &str) -> SavedSessionDraft {
    common::ssh_session_draft(None, name, "example.test", "ops", AuthMode::Agent, None)
}

fn save_ssh(store: &SqliteStore, name: &str) -> SavedSession {
    save_session(store, ssh_draft(name)).expect("session should save")
}

fn search_scope(
    store: &SqliteStore,
    kind: HistoryScopeKind,
    scope_id: &str,
) -> Vec<zterm_lib::models::history::CommandHistoryEntry> {
    search_command_history(store, common::history_search(kind, scope_id))
        .expect("history should search")
}

#[test]
fn command_history_captures_completed_commands_and_filters_invalid_input() {
    let store = common::open_memory_store();
    let session = save_ssh(&store, "开发机");
    let service = CommandHistoryService::new(Arc::clone(&store));

    service.register_runtime(
        "runtime-1",
        Some(session.id.clone()),
        Some(HistoryScopeKind::SavedSession),
        Some(session.id.clone()),
    );
    service
        .capture_input("runtime-1", "   \r")
        .expect("blank command should be ignored");
    service
        .capture_input("runtime-1", &format!("{}\r", "x".repeat(4097)))
        .expect("overlong command should be ignored");
    service
        .capture_input("runtime-1", "pw")
        .expect("partial input should buffer");
    service
        .capture_input("runtime-1", "d\rwhoami\n")
        .expect("complete commands should save");

    let entries = search_scope(&store, HistoryScopeKind::SavedSession, &session.id);
    let commands = entries
        .iter()
        .map(|entry| entry.command.as_str())
        .collect::<Vec<_>>();

    assert_eq!(commands.len(), 2);
    assert!(commands.contains(&"pwd"));
    assert!(commands.contains(&"whoami"));
    assert!(entries.iter().all(
        |entry| entry.scope_kind == Some(HistoryScopeKind::SavedSession)
            && entry.scope_id.as_deref() == Some(session.id.as_str())
    ));
}

#[test]
fn command_history_search_filters_limits_and_clears_by_session() {
    let store = common::open_memory_store();
    let session_a = save_ssh(&store, "开发机 A");
    let session_b = save_ssh(&store, "开发机 B");
    let service = CommandHistoryService::new(Arc::clone(&store));
    service.register_runtime(
        "runtime-a",
        Some(session_a.id.clone()),
        Some(HistoryScopeKind::SavedSession),
        Some(session_a.id.clone()),
    );
    service.register_runtime(
        "runtime-b",
        Some(session_b.id.clone()),
        Some(HistoryScopeKind::SavedSession),
        Some(session_b.id.clone()),
    );

    service
        .capture_input("runtime-a", "pwd\r")
        .expect("save pwd");
    service
        .capture_input("runtime-a", "whoami\r")
        .expect("save whoami");
    service
        .capture_input("runtime-b", "whoami\r")
        .expect("save session b");

    let filtered = search_command_history(
        &store,
        HistorySearchOptions {
            query: Some("who".to_string()),
            limit: Some(5000),
            ..common::history_search(HistoryScopeKind::SavedSession, &session_a.id)
        },
    )
    .expect("history should search");

    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].command, "whoami");

    let cleared = clear_command_history(
        &store,
        Some(HistoryScopeKind::SavedSession),
        Some(session_a.id.as_str()),
    )
    .expect("session history should clear");
    assert!(cleared.cleared);

    let remaining = search_scope(&store, HistoryScopeKind::SavedSession, &session_b.id);

    assert_eq!(remaining.len(), 1);
    assert_eq!(
        remaining[0].scope_kind,
        Some(HistoryScopeKind::SavedSession)
    );
    assert_eq!(
        remaining[0].scope_id.as_deref(),
        Some(session_b.id.as_str())
    );
}

#[test]
fn command_history_deletes_only_selected_entries_in_the_active_scope() {
    let store = common::open_memory_store();
    let session_a = save_ssh(&store, "开发机 A");
    let session_b = save_ssh(&store, "开发机 B");
    let first = insert_command_history(
        &store,
        common::history_draft(
            HistoryScopeKind::SavedSession,
            &session_a.id,
            "runtime-a",
            "pwd",
            1,
        ),
    )
    .expect("first history should save");
    let second = insert_command_history(
        &store,
        common::history_draft(
            HistoryScopeKind::SavedSession,
            &session_a.id,
            "runtime-a",
            "whoami",
            2,
        ),
    )
    .expect("second history should save");
    let other_scope = insert_command_history(
        &store,
        common::history_draft(
            HistoryScopeKind::SavedSession,
            &session_b.id,
            "runtime-b",
            "hostname",
            3,
        ),
    )
    .expect("other scope history should save");

    let result = delete_command_history_entries(
        &store,
        Some(HistoryScopeKind::SavedSession),
        Some(session_a.id.as_str()),
        &[first.id, other_scope.id],
    )
    .expect("selected entries should delete");
    assert_eq!(result.deleted_count, 1);

    let remaining = search_scope(&store, HistoryScopeKind::SavedSession, &session_a.id);
    assert_eq!(
        remaining
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        vec![second.id.as_str()]
    );
}

#[test]
fn command_history_defaults_to_recent_1000_and_prunes_per_session() {
    let store = common::open_memory_store();
    let session = save_ssh(&store, "开发机");

    for index in 0..1002 {
        insert_command_history(
            &store,
            common::history_draft(
                HistoryScopeKind::SavedSession,
                &session.id,
                format!("runtime-{index:04}"),
                format!("cmd-{index:04}"),
                index,
            ),
        )
        .expect("command should save");
    }

    let entries = search_scope(&store, HistoryScopeKind::SavedSession, &session.id);

    assert_eq!(entries.len(), 1000);
    assert_eq!(
        entries.first().map(|entry| entry.command.as_str()),
        Some("cmd-1001")
    );
    assert_eq!(
        entries.last().map(|entry| entry.command.as_str()),
        Some("cmd-0002")
    );
    assert!(!entries.iter().any(|entry| entry.command == "cmd-0000"));
    assert!(!entries.iter().any(|entry| entry.command == "cmd-0001"));
}

#[test]
fn command_history_deduplicates_by_most_recent_trimmed_command() {
    let store = common::open_memory_store();
    let session = save_ssh(&store, "开发机");

    for (command, started_at_ms) in [("whoami", 10), ("pwd", 20), ("  whoami  ", 30)] {
        insert_command_history(
            &store,
            common::history_draft(
                HistoryScopeKind::SavedSession,
                &session.id,
                format!("runtime-{started_at_ms}"),
                command,
                started_at_ms,
            ),
        )
        .expect("history should insert");
    }

    let entries = search_command_history(
        &store,
        HistorySearchOptions {
            deduplicate: Some(true),
            ..common::history_search(HistoryScopeKind::SavedSession, &session.id)
        },
    )
    .expect("deduplicated history should search");

    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].command, "whoami");
    assert_eq!(entries[0].started_at_ms, 30);
    assert_eq!(entries[1].command, "pwd");
}

#[test]
fn command_history_search_and_clear_scope_to_local_profile() {
    let store = common::open_memory_store();
    for (profile_id, runtime_session_id, command, started_at_ms) in [
        ("pwsh", "runtime-a", "pwd", 10),
        ("pwsh", "runtime-b", "whoami", 20),
        ("git-bash", "runtime-c", "hostname", 30),
    ] {
        insert_command_history(
            &store,
            common::history_draft(
                HistoryScopeKind::LocalProfile,
                profile_id,
                runtime_session_id,
                command,
                started_at_ms,
            ),
        )
        .expect("history should insert");
    }

    let runtime_entries = search_command_history(
        &store,
        HistorySearchOptions {
            deduplicate: Some(true),
            ..common::history_search(HistoryScopeKind::LocalProfile, "pwsh")
        },
    )
    .expect("runtime history should search");

    assert_eq!(
        runtime_entries
            .iter()
            .map(|entry| entry.command.as_str())
            .collect::<Vec<_>>(),
        vec!["whoami", "pwd"]
    );

    let cleared =
        clear_command_history(&store, Some(HistoryScopeKind::LocalProfile), Some("pwsh"))
            .expect("local profile history should clear");
    assert!(cleared.cleared);

    let remaining = search_scope(&store, HistoryScopeKind::LocalProfile, "git-bash");

    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].runtime_session_id, "runtime-c");
}

#[test]
fn command_history_search_for_saved_session_uses_connection_scope_only() {
    let store = common::open_memory_store();
    let session_a = save_ssh(&store, "开发机 A");
    let session_b = save_ssh(&store, "开发机 B");

    for (scope_kind, scope_id, runtime_session_id, command, started_at_ms) in [
        (
            HistoryScopeKind::SavedSession,
            session_a.id.as_str(),
            "runtime-old-a",
            "uptime",
            10,
        ),
        (
            HistoryScopeKind::SavedSession,
            session_a.id.as_str(),
            "runtime-current",
            "df -h",
            30,
        ),
        (
            HistoryScopeKind::SavedSession,
            session_b.id.as_str(),
            "runtime-b",
            "hostname",
            20,
        ),
        (
            HistoryScopeKind::LocalProfile,
            "pwsh",
            "runtime-local",
            "whoami",
            40,
        ),
    ] {
        insert_command_history(
            &store,
            common::history_draft(
                scope_kind,
                scope_id,
                runtime_session_id,
                command,
                started_at_ms,
            ),
        )
        .expect("history should insert");
    }

    let entries = search_scope(&store, HistoryScopeKind::SavedSession, &session_a.id);

    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.command.as_str())
            .collect::<Vec<_>>(),
        vec!["df -h", "uptime"]
    );

    let cleared = clear_command_history(
        &store,
        Some(HistoryScopeKind::SavedSession),
        Some(session_a.id.as_str()),
    )
    .expect("active tab history should clear");
    assert!(cleared.cleared);

    let remaining = search_scope(&store, HistoryScopeKind::SavedSession, &session_b.id);

    assert_eq!(
        remaining
            .iter()
            .map(|entry| entry.command.as_str())
            .collect::<Vec<_>>(),
        vec!["hostname"]
    );

    let local_entries = search_scope(&store, HistoryScopeKind::LocalProfile, "pwsh");
    assert_eq!(
        local_entries
            .iter()
            .map(|entry| entry.command.as_str())
            .collect::<Vec<_>>(),
        vec!["whoami"]
    );
}

#[test]
fn command_history_ignores_terminal_control_responses() {
    let store = common::open_memory_store();
    let session = save_ssh(&store, "开发机");
    let service = CommandHistoryService::new(Arc::clone(&store));

    service.register_runtime(
        "runtime-1",
        Some(session.id.clone()),
        Some(HistoryScopeKind::SavedSession),
        Some(session.id.clone()),
    );
    service
        .capture_input("runtime-1", "\u{1b}[1;1R\u{1b}[I\u{1b}[O\r")
        .expect("pure control input should be ignored");
    service
        .capture_input("runtime-1", "\u{1b}[1;1R\u{1b}[Ill\u{1b}[O\r")
        .expect("command mixed with control input should save only command text");

    let entries = search_scope(&store, HistoryScopeKind::SavedSession, &session.id);

    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.command.as_str())
            .collect::<Vec<_>>(),
        vec!["ll"]
    );
}

#[test]
fn command_history_uses_shell_submitted_commands_for_integrated_runtimes() {
    let store = common::open_memory_store();
    let service = CommandHistoryService::new(Arc::clone(&store));

    service.register_runtime(
        "runtime-pwsh",
        None,
        Some(HistoryScopeKind::LocalProfile),
        Some("pwsh".to_string()),
    );
    service.enable_shell_integration("runtime-pwsh");
    service
        .capture_input("runtime-pwsh", "npm run tauri:dev\r")
        .expect("integrated runtime input should be accepted without being persisted");

    let command = "npm run tauri:dev";
    let payload = BASE64_STANDARD.encode(command.as_bytes());
    let marker = format!("\u{1b}]633;ZTermCommand;{payload}\u{7}");
    let split_at = marker
        .find("Command")
        .expect("marker should contain command")
        + 3;
    let (first, first_changed) = service
        .consume_output(
            "runtime-pwsh",
            &format!("PS C:\\work> {}", &marker[..split_at]),
        )
        .expect("first marker chunk should be consumed");
    let (second, second_changed) = service
        .consume_output(
            "runtime-pwsh",
            &format!("{}\r\ncommand output", &marker[split_at..]),
        )
        .expect("second marker chunk should be consumed");

    assert_eq!(first, "PS C:\\work> ");
    assert_eq!(second, "\r\ncommand output");
    assert!(!first_changed);
    assert!(second_changed);
    let entries = search_scope(&store, HistoryScopeKind::LocalProfile, "pwsh");
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.command.as_str())
            .collect::<Vec<_>>(),
        vec![command]
    );
}

#[test]
fn command_history_strips_invalid_shell_markers_without_persisting_them() {
    let store = common::open_memory_store();
    let service = CommandHistoryService::new(Arc::clone(&store));
    service.register_runtime(
        "runtime-pwsh",
        None,
        Some(HistoryScopeKind::LocalProfile),
        Some("pwsh".to_string()),
    );
    service.enable_shell_integration("runtime-pwsh");

    let (visible, history_changed) = service
        .consume_output(
            "runtime-pwsh",
            "before\u{1b}]633;ZTermCommand;not-base64\u{7}after",
        )
        .expect("invalid marker should not break terminal output");

    assert_eq!(visible, "beforeafter");
    assert!(!history_changed);
    assert!(search_scope(&store, HistoryScopeKind::LocalProfile, "pwsh").is_empty());
}

#[test]
fn command_history_skips_runtime_without_history_scope() {
    let store = common::open_memory_store();
    let service = CommandHistoryService::new(Arc::clone(&store));

    service.register_runtime("runtime-legacy", None, None, None);
    service
        .capture_input("runtime-legacy", "pwd\r")
        .expect("missing history scope should not break terminal input");

    assert!(search_scope(&store, HistoryScopeKind::LocalProfile, "pwsh").is_empty());

    let search_error = search_command_history(
        &store,
        HistorySearchOptions {
            query: None,
            scope_kind: None,
            scope_id: None,
            limit: None,
            deduplicate: None,
        },
    )
    .expect_err("history search without scope should fail");
    assert!(matches!(search_error, AppError::Validation(_)));

    let clear_error = clear_command_history(&store, None, None)
        .expect_err("history clear without scope should fail");
    assert!(matches!(clear_error, AppError::Validation(_)));
}

#[test]
fn session_command_groups_round_trip_and_stay_scoped_to_saved_session() {
    let store = common::open_memory_store();
    let session_a = save_ssh(&store, "开发机 A");
    let session_b = save_ssh(&store, "开发机 B");

    let saved = save_session_command_group(
        &store,
        common::command_group_draft(
            None,
            &session_a.id,
            "巡检",
            vec![
                " uptime ".to_string(),
                "".to_string(),
                "df -h".to_string(),
                "   ".to_string(),
            ],
        ),
    )
    .expect("command group should save");

    assert_eq!(saved.name, "巡检");
    assert_eq!(
        saved
            .items
            .iter()
            .map(|item| item.command.as_str())
            .collect::<Vec<_>>(),
        vec!["uptime", "df -h"]
    );

    let session_a_groups =
        list_session_command_groups(&store, HistoryScopeKind::SavedSession, &session_a.id)
            .expect("groups should list");
    let session_b_groups =
        list_session_command_groups(&store, HistoryScopeKind::SavedSession, &session_b.id)
            .expect("groups should list");
    assert_eq!(session_a_groups.len(), 1);
    assert_eq!(session_b_groups.len(), 0);

    let updated = save_session_command_group(
        &store,
        common::command_group_draft(
            Some(saved.id.clone()),
            &session_a.id,
            "快速巡检",
            vec!["whoami".to_string()],
        ),
    )
    .expect("command group should update");

    assert_eq!(updated.id, saved.id);
    assert_eq!(updated.name, "快速巡检");
    assert_eq!(updated.items.len(), 1);
    assert_eq!(updated.items[0].command, "whoami");

    let deleted = delete_session_command_group(&store, &updated.id)
        .expect("command group should delete");
    assert!(deleted.deleted);
    assert!(
        list_session_command_groups(&store, HistoryScopeKind::SavedSession, &session_a.id)
            .expect("groups should list")
            .is_empty()
    );
}

#[test]
fn saved_local_connections_isolate_history_and_command_groups() {
    let store = common::open_memory_store();
    let service = CommandHistoryService::new(Arc::clone(&store));
    let sessions = ["project-a", "project-b"].map(|name| {
        let mut draft = ssh_draft(name);
        draft.session_type = SessionType::Local;
        draft.local_options = Some(LocalOptions {
            profile_id: Some("pwsh".to_string()),
            working_directory: Some(format!("C:\\{name}")),
            environment: Vec::new(),
        });
        save_session(&store, draft).expect("local session should save")
    });
    for session in &sessions {
        service.register_runtime(
            &session.id,
            Some(session.id.clone()),
            Some(HistoryScopeKind::SavedSession),
            Some(session.id.clone()),
        );
        service
            .capture_input(&session.id, &format!("echo {}\r", session.name))
            .expect("history should save");
        save_session_command_group(
            &store,
            common::command_group_draft(
                None,
                &session.id,
                "build",
                vec![format!("echo {}", session.name)],
            ),
        )
        .expect("local command group should save");
    }
    for session in &sessions {
        let entries = search_scope(&store, HistoryScopeKind::SavedSession, &session.id);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].command, format!("echo {}", session.name));
        let groups =
            list_session_command_groups(&store, HistoryScopeKind::SavedSession, &session.id)
                .expect("groups should list");
        assert_eq!(groups.len(), 1);
        assert_eq!(
            groups[0].saved_session_id.as_deref(),
            Some(session.id.as_str())
        );
        assert_eq!(groups[0].items[0].command, entries[0].command);
    }
    clear_command_history(
        &store,
        Some(HistoryScopeKind::SavedSession),
        Some(&sessions[0].id),
    )
    .expect("first connection history should clear");
    let remaining = search_scope(&store, HistoryScopeKind::SavedSession, &sessions[1].id);
    assert_eq!(remaining.len(), 1);
    assert_eq!(
        list_session_command_groups(&store, HistoryScopeKind::SavedSession, &sessions[0].id)
            .expect("clear must retain groups")
            .len(),
        1
    );
}
