// Author: Liz
use rusqlite::{Connection, OptionalExtension};

use crate::error::AppResult;

const SSH_CONTAINER_DEFAULT_MIGRATION_VERSION: i64 = 1;
const CURRENT_SCHEMA_VERSION: i64 = 2;

pub fn run_migrations(connection: &mut Connection) -> AppResult<()> {
    connection.execute_batch("pragma foreign_keys = on; pragma secure_delete = on;")?;
    let user_version: i64 =
        connection.query_row("pragma user_version", [], |row| row.get(0))?;
    if user_version >= CURRENT_SCHEMA_VERSION {
        return Ok(());
    }
    upgrade_saved_sessions_schema(connection)?;
    connection.execute_batch("pragma foreign_keys = on; pragma secure_delete = on;")?;

    let transaction = connection.transaction()?;
    transaction.execute_batch(
        "
        create table if not exists terminal_layout (
            id integer primary key check (id = 1),
            snapshot_json text not null,
            updated_at_ms integer not null
        );

        create table if not exists app_settings (
            id integer primary key check (id = 1),
            settings_json text not null,
            created_at_ms integer not null,
            updated_at_ms integer not null
        );

        create table if not exists file_transfer_view_state (
            id integer primary key check (id = 1),
            state_json text not null,
            created_at_ms integer not null,
            updated_at_ms integer not null
        );

        create table if not exists terminal_profiles (
            id text primary key,
            name text not null check (length(trim(name)) > 0),
            path text not null check (length(trim(path)) > 0),
            args_json text not null default '[]',
            detected integer not null default 0 check (detected in (0, 1)),
            is_default integer not null default 0 check (is_default in (0, 1)),
            created_at_ms integer not null,
            updated_at_ms integer not null
        );

        create table if not exists session_groups (
            id text primary key,
            parent_id text null references session_groups(id) on delete restrict,
            name text not null check (length(trim(name)) > 0),
            expanded integer not null default 1 check (expanded in (0, 1)),
            sort_order integer not null default 0,
            created_at_ms integer not null,
            updated_at_ms integer not null
        );

        create table if not exists saved_sessions (
            id text primary key,
            name text not null check (length(trim(name)) > 0),
            type text not null check (type in ('ssh', 'local', 'rdp', 'ftp', 'sftp')),
            group_id text null references session_groups(id) on delete set null,
            host text not null check (length(trim(host)) > 0),
            port integer not null check (port between 1 and 65535),
            username text not null,
            auth_mode text not null check (auth_mode in ('password', 'key', 'agent', 'none')),
            credential_ref text null,
            description text null,
            tags_json text not null default '[]',
            sort_order integer not null default 0,
            created_at_ms integer not null,
            updated_at_ms integer not null,
            last_used_at_ms integer null,
            ssh_options_json text null,
            rdp_options_json text null,
            local_options_json text null,
            ftp_options_json text null
        );

        create table if not exists command_history (
            id text primary key,
            scope_kind text null check (scope_kind in ('saved_session', 'local_profile')),
            scope_id text null,
            runtime_session_id text not null,
            command text not null check (length(trim(command)) > 0),
            cwd text null,
            exit_code integer null,
            started_at_ms integer not null,
            finished_at_ms integer null
        );

        create table if not exists transfer_tasks (
            id text primary key,
            saved_session_id text not null references saved_sessions(id) on delete cascade,
            direction text not null check (direction in ('upload', 'download')),
            local_path text not null,
            remote_path text not null,
            kind text null check (kind in ('file', 'directory')),
            conflict_policy text not null default 'overwrite' check (conflict_policy in ('overwrite', 'skip', 'rename')),
            total_bytes integer not null default 0 check (total_bytes >= 0),
            transferred_bytes integer not null default 0 check (transferred_bytes >= 0),
            status text not null check (status in ('queued', 'running', 'paused', 'done', 'failed', 'cancelled')),
            error_message text null,
            created_at_ms integer not null,
            updated_at_ms integer not null,
            task_origin text not null default 'sftp_panel' check (task_origin in ('sftp_panel', 'file_transfer')),
            source_kind text not null default 'local' check (source_kind in ('local', 'ssh')),
            source_session_id text null,
            source_path text not null default '',
            destination_kind text not null default 'ssh' check (destination_kind in ('local', 'ssh')),
            destination_session_id text null,
            destination_path text not null default '',
            group_id text null,
            group_name text null
        );

        create table if not exists transfer_resume (
            task_id text primary key references transfer_tasks(id) on delete cascade,
            phase text not null check (phase in ('copying', 'publishing')),
            manifest_json text not null
        );

        create table if not exists credential_records (
            id text primary key,
            name text not null check (length(trim(name)) > 0),
            kind text not null check (kind in ('ssh_password', 'ssh_key_passphrase', 'rdp_password')),
            credential_ref text not null unique check (length(trim(credential_ref)) > 0),
            created_at_ms integer not null,
            updated_at_ms integer not null
        );

        create table if not exists ai_connection_approval_policies (
            saved_session_id text primary key references saved_sessions(id) on delete cascade,
            approval_mode text not null default 'safe' check (approval_mode in ('request_approval', 'safe', 'full_access')),
            updated_at_ms integer not null
        );

        create table if not exists ai_tool_pending (
            id text primary key,
            tool_id text not null check (length(trim(tool_id)) > 0),
            tool_title text not null check (length(trim(tool_title)) > 0),
            risk_level text not null check (risk_level in ('low', 'medium', 'high', 'critical')),
            arguments_summary text not null,
            arguments_json text not null,
            target_summary text null,
            risk_summary text null,
            requires_confirmation integer not null check (requires_confirmation in (0, 1)),
            requires_secret_input integer not null default 0 check (requires_secret_input in (0, 1)),
            secret_input_label text null,
            status text not null check (status in ('pending', 'rejected', 'succeeded', 'failed')),
            reason text null,
            requested_by text null,
            run_id text null,
            step_id text null,
            created_at_ms integer not null
        );

        create table if not exists ai_tool_audits (
            id text primary key,
            invocation_id text not null,
            tool_id text not null,
            tool_title text not null,
            risk_level text not null check (risk_level in ('low', 'medium', 'high', 'critical')),
            arguments_summary text not null,
            risk_summary text null,
            status text not null check (status in ('pending', 'rejected', 'succeeded', 'failed')),
            result_summary text null,
            error text null,
            audit_context_json text null,
            affected_domains_json text not null default '[]',
            created_at_ms integer not null,
            completed_at_ms integer not null
        );

        create table if not exists session_command_groups (
            id text primary key,
            saved_session_id text null references saved_sessions(id) on delete cascade,
            scope_kind text not null check (scope_kind in ('saved_session', 'local_profile')),
            scope_id text not null check (length(trim(scope_id)) > 0),
            name text not null check (length(trim(name)) > 0),
            sort_order integer not null default 0,
            created_at_ms integer not null,
            updated_at_ms integer not null
        );

        create table if not exists session_command_group_items (
            id text primary key,
            group_id text not null references session_command_groups(id) on delete cascade,
            command text not null check (length(trim(command)) > 0),
            sort_order integer not null default 0,
            created_at_ms integer not null,
            updated_at_ms integer not null
        );

        create index if not exists idx_session_groups_parent_sort on session_groups(parent_id, sort_order);
        create index if not exists idx_terminal_profiles_default on terminal_profiles(is_default desc, name);
        create index if not exists idx_saved_sessions_group_sort on saved_sessions(group_id, sort_order);
        create index if not exists idx_saved_sessions_type on saved_sessions(type);
        create index if not exists idx_command_history_runtime_time on command_history(runtime_session_id, started_at_ms desc);
        create index if not exists idx_command_history_scope_time on command_history(scope_kind, scope_id, started_at_ms desc);
        create index if not exists idx_command_history_command_prefix on command_history(command collate binary, started_at_ms desc, id desc);
        create index if not exists idx_command_history_scope_command_prefix on command_history(scope_kind, scope_id, command collate binary, started_at_ms desc, id desc);
        create index if not exists idx_transfer_tasks_session_status on transfer_tasks(saved_session_id, status);
        create index if not exists idx_credential_records_kind_name on credential_records(kind, name);
        create index if not exists idx_ai_tool_pending_created on ai_tool_pending(created_at_ms desc);
        create index if not exists idx_ai_tool_audits_completed on ai_tool_audits(completed_at_ms desc);
        create index if not exists idx_session_command_groups_session_sort on session_command_groups(saved_session_id, sort_order, updated_at_ms desc);
        create index if not exists idx_session_command_groups_scope_sort on session_command_groups(scope_kind, scope_id, sort_order, updated_at_ms desc);
        create index if not exists idx_session_command_group_items_group_sort on session_command_group_items(group_id, sort_order);
        ",
    )?;
    ensure_transfer_task_strategy_columns(&transaction)?;
    ensure_ai_tool_audit_columns(&transaction)?;
    ensure_ai_tool_pending_columns(&transaction)?;
    purge_legacy_model_data(&transaction)?;
    enable_existing_ssh_container_entries(&transaction)?;
    remove_workspace_data(&transaction)?;
    drop_legacy_agent_runs(&transaction)?;
    drop_source_reuse_records(&transaction)?;
    transaction.execute_batch(&format!("pragma user_version = {CURRENT_SCHEMA_VERSION};"))?;
    transaction.commit()?;
    Ok(())
}

fn enable_existing_ssh_container_entries(transaction: &rusqlite::Transaction<'_>) -> AppResult<()> {
    let user_version =
        transaction.query_row("pragma user_version", [], |row| row.get::<_, i64>(0))?;
    if user_version >= SSH_CONTAINER_DEFAULT_MIGRATION_VERSION {
        return Ok(());
    }
    let default_container =
        serde_json::to_string(&crate::models::session::SshContainerOptions::default())
            .map_err(|error| crate::error::AppError::storage(error.to_string()))?;
    transaction.execute(
        "
        update saved_sessions
        set ssh_options_json = case
          when ssh_options_json is null
            or json_valid(ssh_options_json) = 0
            or json_type(ssh_options_json) <> 'object'
          then json_set('{}', '$.container', json(?1))
          when json_type(ssh_options_json, '$.container') = 'object'
          then json_set(ssh_options_json, '$.container.enabled', json('true'))
          else json_set(ssh_options_json, '$.container', json(?1))
        end
        where type = 'ssh'
        ",
        [&default_container],
    )?;
    transaction.execute_batch(&format!(
        "pragma user_version = {SSH_CONTAINER_DEFAULT_MIGRATION_VERSION};"
    ))?;
    Ok(())
}

fn upgrade_saved_sessions_schema(connection: &mut Connection) -> AppResult<()> {
    let table_sql = connection
        .query_row(
            "select sql from sqlite_master where type = 'table' and name = 'saved_sessions'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let Some(table_sql) = table_sql else {
        return Ok(());
    };
    if table_sql.contains("'ftp'") && table_sql.contains("ftp_options_json") {
        return Ok(());
    }

    let ftp_options_source = if table_sql.contains("ftp_options_json") {
        "ftp_options_json"
    } else {
        "null"
    };
    connection.execute_batch("pragma foreign_keys = off;")?;
    let migration_result = (|| -> AppResult<()> {
        let transaction = connection.transaction()?;
        transaction.execute_batch(
            "
            create table saved_sessions_next (
                id text primary key,
                name text not null check (length(trim(name)) > 0),
                type text not null check (type in ('ssh', 'local', 'rdp', 'ftp', 'sftp')),
                group_id text null references session_groups(id) on delete set null,
                host text not null check (length(trim(host)) > 0),
                port integer not null check (port between 1 and 65535),
                username text not null,
                auth_mode text not null check (auth_mode in ('password', 'key', 'agent', 'none')),
                credential_ref text null,
                description text null,
                tags_json text not null default '[]',
                sort_order integer not null default 0,
                created_at_ms integer not null,
                updated_at_ms integer not null,
                last_used_at_ms integer null,
                ssh_options_json text null,
                rdp_options_json text null,
                local_options_json text null,
                ftp_options_json text null
            );
            ",
        )?;
        transaction.execute_batch(&format!(
            "
            insert into saved_sessions_next (
                id, name, type, group_id, host, port, username, auth_mode, credential_ref,
                description, tags_json, sort_order, created_at_ms, updated_at_ms,
                last_used_at_ms, ssh_options_json, rdp_options_json, local_options_json, ftp_options_json
            )
            select id, name, type, group_id, host, port, username, auth_mode, credential_ref,
                   description, tags_json, sort_order, created_at_ms, updated_at_ms,
                   last_used_at_ms, ssh_options_json, rdp_options_json, local_options_json, {ftp_options_source}
            from saved_sessions;
            drop table saved_sessions;
            alter table saved_sessions_next rename to saved_sessions;
            "
        ))?;
        transaction.commit()?;
        Ok(())
    })();
    connection.execute_batch("pragma foreign_keys = on; pragma secure_delete = on;")?;
    migration_result
}

fn ensure_ai_tool_pending_columns(transaction: &rusqlite::Transaction<'_>) -> AppResult<()> {
    if !sqlite_column_exists(transaction, "ai_tool_pending", "requires_secret_input")? {
        transaction.execute(
            "alter table ai_tool_pending add column requires_secret_input integer not null default 0",
            [],
        )?;
    }
    if !sqlite_column_exists(transaction, "ai_tool_pending", "secret_input_label")? {
        transaction.execute(
            "alter table ai_tool_pending add column secret_input_label text null",
            [],
        )?;
    }
    transaction.execute(
        "update ai_tool_pending set requires_secret_input = 0 where requires_secret_input is null",
        [],
    )?;
    Ok(())
}

fn purge_legacy_model_data(transaction: &rusqlite::Transaction<'_>) -> AppResult<()> {
    transaction.execute_batch(
        "
        drop table if exists ai_conversation_messages;
        drop table if exists ai_conversations;
        drop table if exists ai_provider_profiles;

        delete from credential_records where kind = 'ai_api_key';
        delete from ai_tool_pending
        where tool_id like 'llm_provider.%'
           or tool_id = 'settings.update_ai_security';
        delete from ai_tool_audits
        where tool_id like 'llm_provider.%'
           or tool_id = 'settings.update_ai_security';
        ",
    )?;

    let credential_table_sql = transaction
        .query_row(
            "select sql from sqlite_master where type = 'table' and name = 'credential_records'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if credential_table_sql
        .as_deref()
        .is_some_and(|sql| sql.contains("ai_api_key"))
    {
        transaction.execute_batch(
            "
            drop index if exists idx_credential_records_kind_name;
            create table credential_records_next (
                id text primary key,
                name text not null check (length(trim(name)) > 0),
                kind text not null check (kind in ('ssh_password', 'ssh_key_passphrase', 'rdp_password')),
                credential_ref text not null unique check (length(trim(credential_ref)) > 0),
                created_at_ms integer not null,
                updated_at_ms integer not null
            );
            insert into credential_records_next (
                id, name, kind, credential_ref, created_at_ms, updated_at_ms
            )
            select id, name, kind, credential_ref, created_at_ms, updated_at_ms
            from credential_records
            where kind <> 'ai_api_key';
            drop table credential_records;
            alter table credential_records_next rename to credential_records;
            create index idx_credential_records_kind_name on credential_records(kind, name);
            ",
        )?;
    }

    if sqlite_column_exists(transaction, "ai_tool_pending", "conversation_id")? {
        transaction.execute_batch(
            "
            drop index if exists idx_ai_tool_pending_created;
            create table ai_tool_pending_next (
                id text primary key,
                tool_id text not null check (length(trim(tool_id)) > 0),
                tool_title text not null check (length(trim(tool_title)) > 0),
                risk_level text not null check (risk_level in ('low', 'medium', 'high', 'critical')),
                arguments_summary text not null,
                arguments_json text not null,
                target_summary text null,
                risk_summary text null,
                requires_confirmation integer not null check (requires_confirmation in (0, 1)),
                requires_secret_input integer not null default 0 check (requires_secret_input in (0, 1)),
                secret_input_label text null,
                status text not null check (status in ('pending', 'rejected', 'succeeded', 'failed')),
                reason text null,
                requested_by text null,
                run_id text null,
                step_id text null,
                created_at_ms integer not null
            );
            insert into ai_tool_pending_next (
                id, tool_id, tool_title, risk_level, arguments_summary, arguments_json,
                target_summary, risk_summary, requires_confirmation, requires_secret_input,
                secret_input_label, status, reason, requested_by, run_id, step_id, created_at_ms
            )
            select id, tool_id, tool_title, risk_level, arguments_summary, arguments_json,
                   target_summary, risk_summary, requires_confirmation, requires_secret_input,
                   secret_input_label, status, reason, requested_by, run_id, step_id, created_at_ms
            from ai_tool_pending
            where conversation_id is null;
            drop table ai_tool_pending;
            alter table ai_tool_pending_next rename to ai_tool_pending;
            create index idx_ai_tool_pending_created on ai_tool_pending(created_at_ms desc);
            ",
        )?;
    }
    Ok(())
}

fn ensure_ai_tool_audit_columns(transaction: &rusqlite::Transaction<'_>) -> AppResult<()> {
    if !sqlite_column_exists(transaction, "ai_tool_audits", "affected_domains_json")? {
        transaction.execute(
            "alter table ai_tool_audits add column affected_domains_json text not null default '[]'",
            [],
        )?;
    }
    transaction.execute(
        "update ai_tool_audits set affected_domains_json = '[]' where affected_domains_json is null or trim(affected_domains_json) = ''",
        [],
    )?;
    Ok(())
}

fn ensure_transfer_task_strategy_columns(transaction: &rusqlite::Transaction<'_>) -> AppResult<()> {
    if !sqlite_column_exists(transaction, "transfer_tasks", "kind")? {
        transaction.execute("alter table transfer_tasks add column kind text null", [])?;
    }
    if !sqlite_column_exists(transaction, "transfer_tasks", "conflict_policy")? {
        transaction.execute(
            "alter table transfer_tasks add column conflict_policy text not null default 'overwrite'",
            [],
        )?;
    }
    transaction.execute(
        "update transfer_tasks set conflict_policy = 'overwrite' where conflict_policy is null or trim(conflict_policy) = ''",
        [],
    )?;
    if !sqlite_column_exists(transaction, "transfer_tasks", "task_origin")? {
        transaction.execute(
            "alter table transfer_tasks add column task_origin text not null default 'sftp_panel'",
            [],
        )?;
    }
    if !sqlite_column_exists(transaction, "transfer_tasks", "source_kind")? {
        transaction.execute(
            "alter table transfer_tasks add column source_kind text not null default 'local'",
            [],
        )?;
    }
    if !sqlite_column_exists(transaction, "transfer_tasks", "source_session_id")? {
        transaction.execute(
            "alter table transfer_tasks add column source_session_id text null",
            [],
        )?;
    }
    if !sqlite_column_exists(transaction, "transfer_tasks", "source_path")? {
        transaction.execute(
            "alter table transfer_tasks add column source_path text not null default ''",
            [],
        )?;
    }
    if !sqlite_column_exists(transaction, "transfer_tasks", "destination_kind")? {
        transaction.execute(
            "alter table transfer_tasks add column destination_kind text not null default 'ssh'",
            [],
        )?;
    }
    if !sqlite_column_exists(transaction, "transfer_tasks", "destination_session_id")? {
        transaction.execute(
            "alter table transfer_tasks add column destination_session_id text null",
            [],
        )?;
    }
    if !sqlite_column_exists(transaction, "transfer_tasks", "destination_path")? {
        transaction.execute(
            "alter table transfer_tasks add column destination_path text not null default ''",
            [],
        )?;
    }
    if !sqlite_column_exists(transaction, "transfer_tasks", "group_id")? {
        transaction.execute(
            "alter table transfer_tasks add column group_id text null",
            [],
        )?;
    }
    if !sqlite_column_exists(transaction, "transfer_tasks", "group_name")? {
        transaction.execute(
            "alter table transfer_tasks add column group_name text null",
            [],
        )?;
    }
    transaction.execute(
        "
        update transfer_tasks
        set task_origin = 'sftp_panel',
            source_kind = case when direction = 'download' then 'ssh' else 'local' end,
            source_session_id = case when direction = 'download' then saved_session_id else null end,
            source_path = case when direction = 'download' then remote_path else local_path end,
            destination_kind = case when direction = 'download' then 'local' else 'ssh' end,
            destination_session_id = case when direction = 'download' then null else saved_session_id end,
            destination_path = case when direction = 'download' then local_path else remote_path end
        where task_origin is null
           or trim(source_path) = ''
           or trim(destination_path) = ''
        ",
        [],
    )?;
    Ok(())
}

fn sqlite_column_exists(
    transaction: &rusqlite::Transaction<'_>,
    table_name: &str,
    column_name: &str,
) -> AppResult<bool> {
    let mut statement = transaction.prepare(&format!("pragma table_info({table_name})"))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == column_name {
            return Ok(true);
        }
    }
    Ok(false)
}

fn remove_workspace_data(transaction: &rusqlite::Transaction<'_>) -> AppResult<()> {
    transaction.execute_batch(
        "drop table if exists workspace_tabs;
         drop table if exists workspaces;
         update app_settings
         set settings_json = json_remove(settings_json, '$.workspace_restore_strategy')
         where json_valid(settings_json) and json_type(settings_json) = 'object'
           and json_type(settings_json, '$.workspace_restore_strategy') is not null;
         update app_settings set settings_json = json_set(settings_json, '$.shortcuts',
           json(coalesce((select json_group_array(json(value)) from json_each(settings_json, '$.shortcuts')
             where coalesce(json_extract(value, '$.action_id'), '') not glob 'workspace.*'), '[]')))
         where json_valid(settings_json) and json_type(settings_json, '$.shortcuts') = 'array'
           and exists(select 1 from json_each(settings_json, '$.shortcuts')
             where json_extract(value, '$.action_id') glob 'workspace.*');
         delete from ai_tool_audits where tool_id glob 'workspace.*'
           or (tool_id in ('zterm.context', 'zterm.search')
             and (result_summary like '%工作区%'
               or (json_valid(affected_domains_json) and exists(
                 select 1 from json_each(affected_domains_json) where value = 'workspace'))));
         delete from ai_tool_pending where tool_id glob 'workspace.*';
         update ai_tool_audits set affected_domains_json =
           coalesce((select json_group_array(value) from json_each(affected_domains_json)
             where value <> 'workspace'), '[]')
         where json_valid(affected_domains_json)
           and exists(select 1 from json_each(affected_domains_json) where value = 'workspace');",
    )?;
    Ok(())
}

fn drop_legacy_agent_runs(transaction: &rusqlite::Transaction<'_>) -> AppResult<()> {
    transaction.execute_batch(
        "
        drop index if exists idx_agent_runs_runtime_time;
        drop table if exists agent_runs;
        ",
    )?;
    Ok(())
}

fn drop_source_reuse_records(transaction: &rusqlite::Transaction<'_>) -> AppResult<()> {
    transaction.execute_batch(
        "
        drop index if exists idx_source_reuse_target_path;
        drop table if exists source_reuse_records;
        ",
    )?;
    Ok(())
}
