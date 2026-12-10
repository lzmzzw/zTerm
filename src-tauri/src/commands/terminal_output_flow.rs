// Author: Liz
use std::str::FromStr;

use serde::Deserialize;
use tauri::{
    ipc::{Channel, CommandArg, CommandItem, InvokeError, InvokeResponseBody, JavaScriptChannelId},
    Runtime, State,
};

use crate::{
    error::AppResult,
    models::terminal::{TerminalAccepted, TerminalOutputFlowLease},
    services::{
        terminal_manager::TerminalManager, terminal_output_dispatcher::TerminalOutputDispatcher,
    },
    state::AppState,
    validation::required_text,
};

pub struct OptionalChannel<TSend = InvokeResponseBody>(pub Option<Channel<TSend>>);

impl<'de, R: Runtime, TSend> CommandArg<'de, R> for OptionalChannel<TSend> {
    fn from_command(command: CommandItem<'de, R>) -> Result<Self, InvokeError> {
        let name = command.name;
        let arg = command.key;
        let webview = command.message.webview();
        let value: Option<String> = Deserialize::deserialize(command)
            .map_err(|error| tauri::Error::InvalidArgs(name, arg, error))?;
        match value {
            None => Ok(Self(None)),
            Some(raw) => JavaScriptChannelId::from_str(&raw)
                .map(|id| Self(Some(id.channel_on(webview))))
                .map_err(|_| InvokeError::from(format!("invalid channel value `{raw}`"))),
        }
    }
}

#[cfg(test)]
pub(crate) fn open_output_flow_for_runtime(
    manager: &TerminalManager,
    dispatcher: &TerminalOutputDispatcher,
    runtime_session_id: &str,
) -> AppResult<TerminalOutputFlowLease> {
    open_output_flow_for_runtime_with_channel(manager, dispatcher, runtime_session_id, None)
}

pub(crate) fn open_output_flow_for_runtime_with_channel(
    manager: &TerminalManager,
    dispatcher: &TerminalOutputDispatcher,
    runtime_session_id: &str,
    on_output: Option<Channel<InvokeResponseBody>>,
) -> AppResult<TerminalOutputFlowLease> {
    let runtime_session_id = required_text("终端运行时", runtime_session_id)?;
    manager.runtime_info(&runtime_session_id)?;
    let lease = dispatcher.open_runtime_with_channel(&runtime_session_id, on_output);
    if let Err(error) = manager.runtime_info(&runtime_session_id) {
        dispatcher.close_runtime(&runtime_session_id, Some(lease.generation));
        return Err(error);
    }
    Ok(TerminalOutputFlowLease {
        generation: lease.generation,
    })
}

#[tauri::command]
pub fn terminal_output_flow_open(
    state: State<'_, AppState>,
    runtime_session_id: String,
    on_output: OptionalChannel<InvokeResponseBody>,
) -> AppResult<TerminalOutputFlowLease> {
    open_output_flow_for_runtime_with_channel(
        state.terminal_manager().as_ref(),
        &state.terminal_output_dispatcher(),
        &runtime_session_id,
        on_output.0,
    )
}

#[tauri::command]
pub fn terminal_output_flow_ack(
    state: State<'_, AppState>,
    runtime_session_id: String,
    generation: u64,
    sequence: u64,
) -> AppResult<TerminalAccepted> {
    let runtime_session_id = required_text("终端运行时", &runtime_session_id)?;
    let accepted = state.terminal_output_dispatcher().acknowledge_runtime(
        &runtime_session_id,
        generation,
        sequence,
    );
    Ok(TerminalAccepted { accepted })
}

#[tauri::command]
pub fn terminal_output_flow_close(
    state: State<'_, AppState>,
    runtime_session_id: String,
    generation: Option<u64>,
) -> AppResult<()> {
    let runtime_session_id = required_text("终端运行时", &runtime_session_id)?;
    state
        .terminal_output_dispatcher()
        .close_runtime(&runtime_session_id, generation);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_output_flow_rejects_missing_runtime_without_leaking_dispatcher_state() {
        let manager = TerminalManager::default();
        let dispatcher = TerminalOutputDispatcher::new(None);
        assert!(open_output_flow_for_runtime(&manager, &dispatcher, "missing-runtime").is_err());
        assert!(!dispatcher.acknowledge_runtime("missing-runtime", 1, 0));
    }

    #[test]
    fn open_output_flow_succeeds_for_live_runtime_and_fails_after_close() {
        let manager = TerminalManager::default();
        let dispatcher = TerminalOutputDispatcher::new(None);
        let info = manager
            .open_rdp_placeholder("s1".into(), "pane-1".into(), "RDP".into())
            .expect("placeholder should open");
        let lease = open_output_flow_for_runtime(&manager, &dispatcher, &info.runtime_session_id)
            .expect("live runtime should open flow");
        assert!(lease.generation >= 1);
        manager
            .close(&info.runtime_session_id)
            .expect("runtime should close");
        assert!(
            open_output_flow_for_runtime(&manager, &dispatcher, &info.runtime_session_id).is_err()
        );
    }
}
