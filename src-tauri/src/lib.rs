// Author: Liz
use std::{env, path::Path, sync::Mutex};

use tauri::{Emitter, Manager};

const EXTERNAL_SSH_LAUNCH_EVENT: &str = "zterm:external-ssh-launch";
const EXTERNAL_LOCAL_LAUNCH_EVENT: &str = "zterm:external-local-launch";
static EARLY_SECOND_INSTANCE_ARGS: Mutex<Vec<(Vec<String>, String)>> = Mutex::new(Vec::new());

pub mod commands;
#[cfg(windows)]
pub mod desktop_compatibility;
pub mod error;
#[cfg(windows)]
mod explorer_launch;
pub mod models;
pub mod paths;
pub mod security;
pub mod services;
pub mod state;
pub mod storage;
pub(crate) mod time;
pub(crate) mod validation;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(windows)]
    explorer_launch::prepare_working_directory();
    #[cfg(windows)]
    let context = {
        let mut context = tauri::generate_context!();
        desktop_compatibility::apply_webview2_compatibility(&mut context);
        context
    };
    #[cfg(not(windows))]
    let context = tauri::generate_context!();

    let mut builder = tauri::Builder::default();
    if should_enable_single_instance(cfg!(debug_assertions)) {
        builder = builder.plugin(tauri_plugin_single_instance::init(handle_second_instance));
    }

    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .plugin(updater_plugin())
        .setup(setup_app_state)
        .invoke_handler(tauri::generate_handler![
            commands::agent::agent_codex_open,
            commands::agent::agent_set_active_terminal,
            commands::agent::agent_codex_close,
            commands::agent::agent_codex_unbind,
            commands::sessions::sessions_list,
            commands::sessions::sessions_save_group,
            commands::sessions::sessions_delete_group,
            commands::sessions::sessions_save_session,
            commands::sessions::sessions_delete_session,
            commands::sessions::sessions_export_csv,
            commands::sessions::sessions_test_connection,
            commands::terminal_layout::terminal_layout_get,
            commands::terminal_layout::terminal_layout_save,
            commands::settings::settings_get,
            commands::settings::settings_save,
            commands::settings::settings_reset,
            commands::settings::shortcut_registry_list,
            commands::mcp::mcp_server_status,
            commands::mcp::mcp_server_set_enabled,
            commands::mcp::mcp_server_rotate_token,
            commands::mcp::mcp_tool_catalog_list,
            commands::mcp::mcp_tool_confirm,
            commands::mcp::mcp_tool_pending,
            commands::mcp::mcp_tool_audit,
            commands::mcp::mcp_connection_approval_mode_get,
            commands::mcp::mcp_connection_approval_mode_set,
            commands::terminal_profile::terminal_profile_list,
            commands::terminal_profile::terminal_profile_detect,
            commands::terminal_profile::terminal_profile_set_default,
            commands::command_completion::command_completion_suggest,
            commands::command_completion::command_completion_resolve_cwd,
            commands::history::history_search,
            commands::history::history_clear,
            commands::history::history_delete_entries,
            commands::history::history_command_group_list,
            commands::history::history_command_group_save,
            commands::history::history_command_group_delete,
            commands::credential::credentials_list,
            commands::credential::credentials_save,
            commands::credential::credentials_read_secret,
            commands::credential::credentials_delete,
            commands::credential::credentials_test,
            commands::external_launch::external_launch_take_pending,
            commands::external_launch::external_launch_take_pending_local,
            commands::external_launch::external_launch_get_ssh_options,
            commands::external_launch::external_launch_update_ssh_options,
            commands::sftp::sftp_list,
            commands::sftp::sftp_mkdir,
            commands::sftp::sftp_upload,
            commands::sftp::sftp_download,
            commands::sftp::sftp_classify_local_paths,
            commands::sftp::sftp_check_transfer_conflicts,
            commands::sftp::sftp_delete,
            commands::sftp::sftp_rename,
            commands::sftp::file_transfer_default_local_path,
            commands::sftp::file_transfer_local_roots,
            commands::sftp::file_transfer_view_state_get,
            commands::sftp::file_transfer_view_state_save,
            commands::sftp::file_transfer_list_endpoint,
            commands::sftp::file_transfer_rename_endpoint,
            commands::sftp::file_transfer_delete_endpoint,
            commands::sftp::file_transfer_check_conflicts,
            commands::sftp::file_transfer_enqueue,
            commands::sftp::file_transfer_list,
            commands::sftp::transfer_list,
            commands::sftp::transfer_retry,
            commands::sftp::transfer_pause,
            commands::sftp::transfer_resume,
            commands::sftp::transfer_cancel,
            commands::sftp::transfer_delete,
            commands::sftp::transfer_clear_all,
            commands::server_info::server_info_snapshot,
            commands::ssh_container::ssh_container_enter_runtime,
            commands::ssh_container::ssh_container_list,
            commands::ssh_container::ssh_container_start,
            commands::terminal::terminal_open,
            commands::terminal::terminal_open_ssh_container,
            commands::terminal::terminal_open_default_local,
            commands::terminal::terminal_write,
            commands::terminal::terminal_write_bytes,
            commands::terminal::terminal_zmodem_read_files,
            commands::terminal::terminal_zmodem_save_file,
            commands::terminal::terminal_zmodem_diagnostic,
            commands::terminal::terminal_resize,
            commands::terminal::terminal_close,
            commands::terminal_output_flow::terminal_output_flow_open,
            commands::terminal_output_flow::terminal_output_flow_ack,
            commands::terminal_output_flow::terminal_output_flow_close,
        ])
        .build(context)
        .expect("failed to build zTerm");
    app.run(|app_handle, event| {
        if matches!(event, tauri::RunEvent::ExitRequested { .. }) {
            let Some(state) = app_handle.try_state::<state::AppState>() else {
                return;
            };
            if let Err(error) = tauri::async_runtime::block_on(state.shutdown()) {
                eprintln!(
                    "application shutdown cleanup failed: {}",
                    security::redaction::redact_sensitive(&error.to_string())
                );
            }
        }
    });
}

fn handle_second_instance(app: &tauri::AppHandle, args: Vec<String>, cwd: String) {
    let Ok(mut early_args) = EARLY_SECOND_INSTANCE_ARGS.lock() else {
        eprintln!("external launch ignored: early launch lock was poisoned");
        return;
    };
    let Some(state) = app.try_state::<state::AppState>() else {
        early_args.push((args, cwd));
        return;
    };
    drop(early_args);
    register_second_instance_args(app, state.external_launch_service(), args, &cwd);

    focus_main_window(app);
}

fn should_enable_single_instance(debug_assertions: bool) -> bool {
    !debug_assertions
}

fn register_second_instance_args(
    app: &tauri::AppHandle,
    service: services::external_launch_service::ExternalLaunchService,
    args: Vec<String>,
    cwd: &str,
) {
    match service.register_local_from_args(args.clone(), Some(Path::new(cwd))) {
        Ok(true) => {
            if let Err(error) = app.emit(EXTERNAL_LOCAL_LAUNCH_EVENT, ()) {
                eprintln!("failed to notify external local launch: {error}");
            }
            return;
        }
        Ok(false) => {}
        Err(error) => {
            eprintln!(
                "external local launch ignored: {}",
                security::redaction::redact_sensitive(&error.to_string())
            );
            return;
        }
    }
    let parent_command_line = forwarded_instance_parent_command_line(&args);
    let registration = service.register_from_forwarded_args(args, parent_command_line);
    match registration {
        Ok(Some(_)) => {
            if let Err(error) = app.emit(EXTERNAL_SSH_LAUNCH_EVENT, ()) {
                eprintln!("failed to notify external launch: {error}");
            }
        }
        Ok(None) => {}
        Err(error) => eprintln!(
            "external launch ignored: {}",
            security::redaction::redact_sensitive(&error.to_string())
        ),
    }
}

#[cfg(all(windows, not(test)))]
fn forwarded_instance_parent_command_line(args: &[String]) -> Option<String> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    if !args
        .iter()
        .any(|arg| arg.trim().to_ascii_lowercase().ends_with(".moba"))
    {
        return None;
    }
    let executable_path = std::env::current_exe().ok()?;
    let current_pid = Pid::from_u32(std::process::id());
    let mut system = System::new();
    let refresh_kind = ProcessRefreshKind::nothing()
        .with_exe(UpdateKind::OnlyIfNotSet)
        .with_cmd(UpdateKind::OnlyIfNotSet);
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind);

    let sibling = system
        .processes()
        .values()
        .filter(|process| {
            process.pid() != current_pid
                && process.exe().is_some_and(|exe| {
                    exe.as_os_str()
                        .eq_ignore_ascii_case(executable_path.as_os_str())
                })
        })
        .max_by_key(|process| process.start_time())?;
    let parent_pid = sibling.parent()?;
    let parent = system.process(parent_pid)?;
    let command_line = format_windows_command_line(parent.cmd());
    (!command_line.is_empty()).then_some(command_line)
}

#[cfg(all(windows, not(test)))]
fn format_windows_command_line(args: &[std::ffi::OsString]) -> String {
    args.iter()
        .map(|arg| {
            let text = arg.to_string_lossy();
            if text.is_empty() || text.chars().any(char::is_whitespace) || text.contains('"') {
                format!("\"{}\"", text.replace('"', "\\\""))
            } else {
                text.into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(any(not(windows), test))]
fn forwarded_instance_parent_command_line(_args: &[String]) -> Option<String> {
    None
}

fn focus_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn updater_plugin() -> tauri::plugin::TauriPlugin<tauri::Wry, tauri_plugin_updater::Config> {
    let mut builder = tauri_plugin_updater::Builder::new();
    if let Ok(pubkey) = env::var("ZTERM_UPDATER_PUBKEY") {
        let pubkey = pubkey.trim();
        if !pubkey.is_empty() {
            builder = builder.pubkey(pubkey);
        }
    }
    builder.build()
}

fn setup_app_state(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let mut early_args = EARLY_SECOND_INSTANCE_ARGS
        .lock()
        .map_err(|_| "early external launch lock was poisoned")?;
    let paths = paths::AppPaths::default_for_install()?;
    paths.ensure_dirs()?;
    if let Err(error) = commands::agent::cleanup_stale_agent_session_directories() {
        eprintln!(
            "stale Agent session cleanup failed: {}",
            security::redaction::redact_sensitive(&error.to_string())
        );
    }
    let storage = storage::sqlite::SqliteStore::open(paths.db_path())?;
    let state = state::AppState::new_with_app_handle(storage, app.handle().clone());
    state.transfer_queue().reconcile_interrupted_tasks()?;
    let startup_cwd = env::current_dir().ok();
    let _ = register_startup_args(
        &state.external_launch_service(),
        env::args().collect(),
        startup_cwd.as_deref(),
    )
    .inspect_err(|error| {
        eprintln!(
            "external launch ignored: {}",
            security::redaction::redact_sensitive(&error.to_string())
        );
    });
    for (args, cwd) in early_args.drain(..) {
        let _ = register_startup_args(
            &state.external_launch_service(),
            args,
            Some(Path::new(&cwd)),
        )
        .inspect_err(|error| {
            eprintln!(
                "external launch ignored: {}",
                security::redaction::redact_sensitive(&error.to_string())
            );
        });
    }
    if let Err(error) = tauri::async_runtime::block_on(commands::mcp::start_mcp_if_enabled(
        state.storage(),
        state.ai_tool_service(),
        state.mcp_service(),
    )) {
        eprintln!(
            "MCP autostart failed: {}",
            security::redaction::redact_sensitive(&error.to_string())
        );
    }
    app.manage(state);
    drop(early_args);
    Ok(())
}

fn register_startup_args(
    service: &services::external_launch_service::ExternalLaunchService,
    args: Vec<String>,
    cwd: Option<&Path>,
) -> error::AppResult<()> {
    if !service.register_local_from_args(args.clone(), cwd)? {
        service.register_from_args(args)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::should_enable_single_instance;

    #[test]
    fn startup_local_launches_are_queued_without_creating_ssh_sessions() {
        let service = crate::services::external_launch_service::ExternalLaunchService::default();
        let directory = std::env::temp_dir().to_string_lossy().into_owned();
        super::register_startup_args(
            &service,
            vec!["zterm.exe".into(), "--open-local".into(), directory.clone()],
            None,
        )
        .unwrap();
        let launches = service.take_pending_local_launches().unwrap();
        assert_eq!(launches.len(), 1);
        assert_eq!(launches[0].working_directory, directory);
        assert!(service.take_pending_launches().unwrap().is_empty());
    }

    #[test]
    fn no_argument_startup_queues_the_inherited_directory() {
        let service = crate::services::external_launch_service::ExternalLaunchService::default();
        let directory = std::env::temp_dir();
        super::register_startup_args(&service, vec!["zterm.exe".into()], Some(&directory)).unwrap();
        assert_eq!(
            std::fs::canonicalize(
                &service.take_pending_local_launches().unwrap()[0].working_directory
            )
            .unwrap(),
            std::fs::canonicalize(&directory).unwrap()
        );
        assert!(service.take_pending_launches().unwrap().is_empty());
    }

    #[test]
    fn crate_metadata_matches_project() {
        assert_eq!(env!("CARGO_PKG_NAME"), "zterm");
        assert_eq!(env!("CARGO_PKG_VERSION"), "0.6.4");
    }

    #[test]
    fn single_instance_is_enabled_only_outside_development() {
        assert!(!should_enable_single_instance(true));
        assert!(should_enable_single_instance(false));
    }
}
