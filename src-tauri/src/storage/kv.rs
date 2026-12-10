// Author: Liz
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{de::DeserializeOwned, Serialize};

use crate::{
    error::{AppError, AppResult},
    storage::sqlite::SqliteStore,
    time::now_ms,
};

pub(crate) struct JsonKvRepo {
    pub table: &'static str,
    pub json_column: &'static str,
    pub has_created_at: bool,
}

impl JsonKvRepo {
    pub(crate) fn load_singleton<T: DeserializeOwned>(
        &self,
        store: &SqliteStore,
    ) -> AppResult<Option<T>> {
        store.with_connection(|connection| self.load_singleton_with_conn(connection))
    }

    pub(crate) fn load_singleton_with_conn<T: DeserializeOwned>(
        &self,
        connection: &Connection,
    ) -> AppResult<Option<T>> {
        let sql = format!(
            "select {} from {} where id = 1",
            self.json_column, self.table
        );
        let raw: Option<String> = connection
            .query_row(&sql, [], |row| row.get(0))
            .optional()?;
        raw.map(|value| {
            serde_json::from_str::<T>(&value).map_err(|error| AppError::storage(error.to_string()))
        })
        .transpose()
    }

    pub(crate) fn save_singleton<T: Serialize>(
        &self,
        store: &SqliteStore,
        value: &T,
    ) -> AppResult<()> {
        let json =
            serde_json::to_string(value).map_err(|error| AppError::storage(error.to_string()))?;
        store.write_transaction(|tx| self.save_singleton_json_in_tx(tx, &json))
    }

    pub(crate) fn save_singleton_json_in_tx(
        &self,
        tx: &Transaction<'_>,
        json: &str,
    ) -> AppResult<()> {
        let now = now_ms();
        if self.has_created_at {
            let select_sql = format!("select created_at_ms from {} where id = 1", self.table);
            let created_at_ms = tx
                .query_row(&select_sql, [], |row| row.get::<_, i64>(0))
                .optional()?
                .unwrap_or(now);
            let upsert_sql = format!(
                "insert into {} (id, {}, created_at_ms, updated_at_ms) values (1, ?1, ?2, ?3)
                 on conflict(id) do update set {} = excluded.{}, updated_at_ms = excluded.updated_at_ms",
                self.table, self.json_column, self.json_column, self.json_column
            );
            tx.execute(&upsert_sql, params![json, created_at_ms, now])?;
        } else {
            let upsert_sql = format!(
                "insert into {} (id, {}, updated_at_ms) values (1, ?1, ?2)
                 on conflict(id) do update set {} = excluded.{}, updated_at_ms = excluded.updated_at_ms",
                self.table, self.json_column, self.json_column, self.json_column
            );
            tx.execute(&upsert_sql, params![json, now])?;
        }
        Ok(())
    }

    pub(crate) fn load_by_key<T: DeserializeOwned>(
        &self,
        store: &SqliteStore,
        key_column: &str,
        key: &str,
        corrupt_error: &'static str,
    ) -> AppResult<Option<T>> {
        let sql = format!(
            "select {} from {} where {} = ?1",
            self.json_column, self.table, key_column
        );
        store.with_connection(|connection| {
            let raw: Option<String> = connection
                .query_row(&sql, [key], |row| row.get(0))
                .optional()?;
            raw.map(|json| {
                serde_json::from_str::<T>(&json).map_err(|_| AppError::storage(corrupt_error))
            })
            .transpose()
        })
    }
}
