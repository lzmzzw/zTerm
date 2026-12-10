// Author: Liz
use std::{path::Path, sync::Mutex};

use rusqlite::{Connection, Transaction};

use crate::{
    error::{AppError, AppResult},
    storage::migrations::run_migrations,
};

pub struct SqliteStore {
    connection: Mutex<Connection>,
}

impl SqliteStore {
    pub fn open(db_path: impl AsRef<Path>) -> AppResult<Self> {
        let db_path = db_path.as_ref();
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let mut connection = Connection::open(db_path)?;
        configure_connection(&connection)?;
        run_migrations(&mut connection)?;

        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    pub fn open_in_memory() -> AppResult<Self> {
        let mut connection = Connection::open_in_memory()?;
        configure_connection(&connection)?;
        run_migrations(&mut connection)?;

        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    pub fn with_connection<T>(
        &self,
        operation: impl FnOnce(&Connection) -> AppResult<T>,
    ) -> AppResult<T> {
        let guard = self
            .connection
            .lock()
            .map_err(|_| AppError::storage("sqlite connection lock was poisoned"))?;
        operation(&guard)
    }

    pub fn write_transaction<T>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> AppResult<T>,
    ) -> AppResult<T> {
        let mut guard = self
            .connection
            .lock()
            .map_err(|_| AppError::storage("sqlite connection lock was poisoned"))?;
        let transaction = guard.transaction()?;
        let result = operation(&transaction)?;
        transaction.commit()?;
        Ok(result)
    }
}

fn configure_connection(connection: &Connection) -> AppResult<()> {
    connection.execute_batch(
        "
        pragma foreign_keys = on;
        pragma busy_timeout = 5000;
        pragma journal_mode = wal;
        pragma synchronous = normal;
        pragma cache_size = -32000;
        pragma temp_store = memory;
        pragma mmap_size = 268435456;
        ",
    )?;
    Ok(())
}

pub(crate) fn conversion_error(column: usize, message: impl Into<String>) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        column,
        rusqlite::types::Type::Text,
        Box::new(AppError::storage(message.into())),
    )
}

pub(crate) fn encode_json<T: serde::Serialize>(value: &T) -> AppResult<String> {
    serde_json::to_string(value).map_err(|error| AppError::storage(error.to_string()))
}

pub(crate) fn encode_json_opt<T: serde::Serialize>(value: &Option<T>) -> AppResult<Option<String>> {
    value.as_ref().map(encode_json).transpose()
}

pub(crate) fn decode_json_col<T: serde::de::DeserializeOwned>(
    row: &rusqlite::Row<'_>,
    column: usize,
) -> rusqlite::Result<T> {
    let raw: String = row.get(column)?;
    serde_json::from_str(&raw).map_err(|error| conversion_error(column, error.to_string()))
}

pub(crate) fn decode_json_opt_col<T: serde::de::DeserializeOwned>(
    row: &rusqlite::Row<'_>,
    column: usize,
) -> rusqlite::Result<Option<T>> {
    let raw: Option<String> = row.get(column)?;
    raw.as_deref()
        .map(|json| {
            serde_json::from_str(json).map_err(|error| conversion_error(column, error.to_string()))
        })
        .transpose()
}

pub(crate) fn decode_enum_col<T>(
    row: &rusqlite::Row<'_>,
    column: usize,
    label: &str,
    parse: impl FnOnce(&str) -> Option<T>,
) -> rusqlite::Result<T> {
    let value: String = row.get(column)?;
    parse(&value).ok_or_else(|| conversion_error(column, format!("invalid {label}: {value}")))
}

pub(crate) fn decode_opt_enum_col<T>(
    row: &rusqlite::Row<'_>,
    column: usize,
    label: &str,
    parse: impl FnOnce(&str) -> Option<T>,
) -> rusqlite::Result<Option<T>> {
    let value: Option<String> = row.get(column)?;
    value
        .as_deref()
        .map(|raw| {
            parse(raw).ok_or_else(|| conversion_error(column, format!("invalid {label}: {raw}")))
        })
        .transpose()
}
