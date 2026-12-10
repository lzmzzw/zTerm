use std::collections::HashSet;

use rusqlite::Connection;

use crate::{
    error::{AppError, AppResult},
    models::terminal_layout::{PaneNode, TerminalLayoutConnection, TerminalLayoutSnapshot},
    storage::{kv::JsonKvRepo, sqlite::SqliteStore},
};

const TERMINAL_LAYOUT_REPO: JsonKvRepo = JsonKvRepo {
    table: "terminal_layout",
    json_column: "snapshot_json",
    has_created_at: false,
};

pub fn get_terminal_layout(store: &SqliteStore) -> AppResult<Option<TerminalLayoutSnapshot>> {
    store.with_connection(|connection| {
        TERMINAL_LAYOUT_REPO
            .load_singleton_with_conn::<TerminalLayoutSnapshot>(connection)?
            .map(|snapshot| sanitize(snapshot, connection))
            .transpose()
    })
}

pub fn save_terminal_layout(
    store: &SqliteStore,
    snapshot: TerminalLayoutSnapshot,
) -> AppResult<TerminalLayoutSnapshot> {
    store.write_transaction(|transaction| {
        let snapshot = sanitize(snapshot, transaction)?;
        let json = serde_json::to_string(&snapshot)
            .map_err(|error| AppError::storage(error.to_string()))?;
        if json.len() > 1_048_576 {
            return Err(AppError::validation("终端布局不能超过 1 MiB"));
        }
        TERMINAL_LAYOUT_REPO.save_singleton_json_in_tx(transaction, &json)?;
        Ok(snapshot)
    })
}

fn sanitize(
    mut snapshot: TerminalLayoutSnapshot,
    connection: &Connection,
) -> AppResult<TerminalLayoutSnapshot> {
    let active_index = snapshot
        .tabs
        .iter()
        .position(|tab| tab.id == snapshot.active_tab_id)
        .unwrap_or(0);
    if snapshot.tabs.is_empty() {
        return Err(AppError::validation("当前终端布局不能为空"));
    }
    let active = snapshot.tabs.remove(active_index);
    snapshot.active_tab_id = active.id.clone();
    snapshot.tabs = vec![active];
    let mut statement = connection.prepare("select id from saved_sessions")?;
    let valid_ids = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<HashSet<_>, _>>()?;
    let mut seen_tab_ids = HashSet::new();
    for tab in &mut snapshot.tabs {
        sanitize_pane(&mut tab.root, &valid_ids, &mut seen_tab_ids, 0)?;
    }
    Ok(snapshot)
}

fn allocate_unique_tab_id(pane_id: &str, seen_tab_ids: &mut HashSet<String>) -> String {
    let mut index = 1usize;
    loop {
        let candidate = format!("{pane_id}-tab-{index}");
        if seen_tab_ids.insert(candidate.clone()) {
            return candidate;
        }
        index += 1;
    }
}

fn sanitize_pane(
    node: &mut PaneNode,
    valid_ids: &HashSet<String>,
    seen_tab_ids: &mut HashSet<String>,
    depth: usize,
) -> AppResult<()> {
    if depth > 16 {
        return Err(AppError::validation("终端分栏层级过深"));
    }
    match node {
        PaneNode::Leaf {
            id,
            saved_session_id,
            title,
            active_terminal_tab_id,
            terminal_tabs,
        } => {
            terminal_tabs.retain(|tab| {
                !matches!(
                    tab.connection_source.as_deref(),
                    Some("external_ssh" | "external_local")
                ) && !tab
                    .saved_session_id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("external:"))
            });
            for tab in terminal_tabs.iter_mut() {
                if tab
                    .saved_session_id
                    .as_ref()
                    .is_some_and(|id| !valid_ids.contains(id))
                {
                    tab.saved_session_id = None;
                    tab.connection_source = Some("missing".into());
                    tab.container_target = None;
                }
                let trimmed_id = tab.id.trim();
                let needs_new_id =
                    trimmed_id.is_empty() || !seen_tab_ids.insert(trimmed_id.to_string());
                if needs_new_id {
                    let previous_id = tab.id.clone();
                    let next_id = allocate_unique_tab_id(id, seen_tab_ids);
                    if active_terminal_tab_id.as_deref() == Some(previous_id.as_str()) {
                        *active_terminal_tab_id = Some(next_id.clone());
                    }
                    tab.id = next_id;
                } else if trimmed_id != tab.id {
                    let previous_id = tab.id.clone();
                    let next_id = trimmed_id.to_string();
                    if active_terminal_tab_id.as_deref() == Some(previous_id.as_str()) {
                        *active_terminal_tab_id = Some(next_id.clone());
                    }
                    tab.id = next_id;
                }
            }
            if terminal_tabs.is_empty() {
                let unique_id = allocate_unique_tab_id(id, seen_tab_ids);
                terminal_tabs.push(TerminalLayoutConnection {
                    id: unique_id,
                    title: "新建终端".into(),
                    saved_session_id: None,
                    connection_source: Some("empty".into()),
                    container_target: None,
                    path: None,
                });
            }
            let active = terminal_tabs
                .iter()
                .find(|tab| Some(tab.id.as_str()) == active_terminal_tab_id.as_deref())
                .unwrap_or(&terminal_tabs[0]);
            *saved_session_id = active.saved_session_id.clone();
            *title = active.title.clone();
            *active_terminal_tab_id = Some(active.id.clone());
        }
        PaneNode::Split {
            direction,
            ratio,
            first,
            second,
            ..
        } => {
            if !matches!(direction.as_str(), "horizontal" | "vertical")
                || !ratio.is_finite()
                || !(0.0..1.0).contains(ratio)
                || *ratio == 0.0
            {
                return Err(AppError::validation("终端分栏方向或比例无效"));
            }
            sanitize_pane(first, valid_ids, seen_tab_ids, depth + 1)?;
            sanitize_pane(second, valid_ids, seen_tab_ids, depth + 1)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_explorer_connections_are_not_persisted_with_their_paths() {
        let mut pane = PaneNode::Leaf {
            id: "pane".into(),
            saved_session_id: None,
            title: "临时目录".into(),
            active_terminal_tab_id: Some("temporary".into()),
            terminal_tabs: vec![TerminalLayoutConnection {
                id: "temporary".into(),
                title: "临时目录".into(),
                saved_session_id: None,
                connection_source: Some("external_local".into()),
                container_target: None,
                path: Some("C:\\private directory".into()),
            }],
        };
        sanitize_pane(&mut pane, &HashSet::new(), &mut HashSet::new(), 0).unwrap();
        let PaneNode::Leaf { terminal_tabs, .. } = pane else {
            panic!("expected leaf")
        };
        assert_eq!(terminal_tabs.len(), 1);
        assert_eq!(terminal_tabs[0].connection_source.as_deref(), Some("empty"));
        assert!(terminal_tabs[0].path.is_none());
    }
}
