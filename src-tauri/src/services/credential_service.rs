// Author: Liz
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use uuid::Uuid;

use crate::{
    error::{AppError, AppResult},
    models::{
        credential::{CredentialDraft, CredentialRecord, CredentialTestResult},
        session::DeleteResult,
    },
    storage::{
        credentials::{
            delete_credential_record, get_credential_record, list_credentials,
            upsert_credential_record,
        },
        sqlite::SqliteStore,
    },
    validation::required_text,
};

pub const KEYRING_SERVICE: &str = "zTerm";

pub trait SecretStore: Send + Sync {
    fn set_secret(&self, credential_ref: &str, secret: &str) -> AppResult<()>;
    fn get_secret(&self, credential_ref: &str) -> AppResult<String>;
    fn delete_secret(&self, credential_ref: &str) -> AppResult<()>;
}

#[derive(Default)]
struct SecretCache {
    entries: Mutex<HashMap<String, String>>,
}

impl SecretCache {
    fn get(&self, credential_ref: &str) -> Option<String> {
        self.entries
            .lock()
            .ok()
            .and_then(|entries| entries.get(credential_ref).cloned())
    }

    fn insert(&self, credential_ref: String, secret: String) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.insert(credential_ref, secret);
        }
    }

    fn remove(&self, credential_ref: &str) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.remove(credential_ref);
        }
    }
}

impl Drop for SecretCache {
    fn drop(&mut self) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.clear();
        }
    }
}

#[derive(Clone)]
pub struct CredentialService {
    storage: Arc<SqliteStore>,
    secret_store: Arc<dyn SecretStore>,
    cache: Arc<SecretCache>,
}

impl CredentialService {
    pub fn new(storage: Arc<SqliteStore>) -> Self {
        Self::with_secret_store(storage, Arc::new(SystemSecretStore))
    }

    pub fn with_secret_store(
        storage: Arc<SqliteStore>,
        secret_store: Arc<dyn SecretStore>,
    ) -> Self {
        Self {
            storage,
            secret_store,
            cache: Arc::new(SecretCache::default()),
        }
    }

    pub fn list_credentials(&self) -> AppResult<Vec<CredentialRecord>> {
        list_credentials(self.storage.as_ref())
    }

    pub fn save_credential(&self, draft: CredentialDraft) -> AppResult<CredentialRecord> {
        let id = normalized_id(draft.id).unwrap_or_else(|| Uuid::new_v4().to_string());
        let name = required_text("凭据名称", draft.name)?;
        let secret = required_text("敏感值", draft.secret)?;
        let credential_ref = credential_ref_for_id(&id);
        let previous_secret = match get_credential_record(self.storage.as_ref(), &id) {
            Ok(record) if record.credential_ref == credential_ref => {
                match self.secret_store.get_secret(&record.credential_ref) {
                    Ok(secret) => Some(secret),
                    Err(AppError::NotFound(_)) => None,
                    Err(error) => return Err(error),
                }
            }
            Ok(_) | Err(AppError::NotFound(_)) => None,
            Err(error) => return Err(error),
        };

        self.secret_store.set_secret(&credential_ref, &secret)?;
        self.cache.remove(&credential_ref);
        let record = upsert_credential_record(
            self.storage.as_ref(),
            &id,
            &name,
            draft.kind,
            &credential_ref,
        );
        if record.is_err() {
            if let Some(previous_secret) = previous_secret {
                let _ = self
                    .secret_store
                    .set_secret(&credential_ref, &previous_secret);
            } else {
                let _ = self.secret_store.delete_secret(&credential_ref);
            }
            self.cache.remove(&credential_ref);
        } else {
            self.cache.insert(credential_ref, secret);
        }
        record
    }

    pub fn read_secret(&self, credential_ref: &str) -> AppResult<String> {
        let credential_ref = required_text("凭据引用", credential_ref)?;
        if let Some(cached) = self.cache.get(&credential_ref) {
            return Ok(cached);
        }
        let secret = self.secret_store.get_secret(&credential_ref)?;
        self.cache.insert(credential_ref, secret.clone());
        Ok(secret)
    }

    pub fn delete_credential(&self, id: &str) -> AppResult<DeleteResult> {
        let record = get_credential_record(self.storage.as_ref(), id)?;
        self.cache.remove(&record.credential_ref);
        match self.secret_store.delete_secret(&record.credential_ref) {
            Ok(()) | Err(AppError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
        delete_credential_record(self.storage.as_ref(), id)
    }

    pub fn test_credential(&self, id: &str) -> AppResult<CredentialTestResult> {
        let record = get_credential_record(self.storage.as_ref(), id)?;
        // Always verify directly against the backing secret store, then refresh cache.
        self.cache.remove(&record.credential_ref);
        let secret = self.read_secret(&record.credential_ref)?;
        if secret.trim().is_empty() {
            return Err(AppError::credential("凭据内容为空"));
        }
        Ok(CredentialTestResult {
            ok: true,
            message: "凭据可从系统钥匙串读取".to_string(),
        })
    }
}

#[derive(Default)]
pub struct MemorySecretStore {
    values: Mutex<HashMap<String, String>>,
}

impl SecretStore for MemorySecretStore {
    fn set_secret(&self, credential_ref: &str, secret: &str) -> AppResult<()> {
        self.values
            .lock()
            .map_err(|_| AppError::credential("memory secret store lock was poisoned"))?
            .insert(credential_ref.to_string(), secret.to_string());
        Ok(())
    }

    fn get_secret(&self, credential_ref: &str) -> AppResult<String> {
        self.values
            .lock()
            .map_err(|_| AppError::credential("memory secret store lock was poisoned"))?
            .get(credential_ref)
            .cloned()
            .ok_or_else(|| {
                AppError::not_found(format!("credential secret not found: {credential_ref}"))
            })
    }

    fn delete_secret(&self, credential_ref: &str) -> AppResult<()> {
        self.values
            .lock()
            .map_err(|_| AppError::credential("memory secret store lock was poisoned"))?
            .remove(credential_ref);
        Ok(())
    }
}

pub struct SystemSecretStore;

impl SecretStore for SystemSecretStore {
    fn set_secret(&self, credential_ref: &str, secret: &str) -> AppResult<()> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, credential_ref).map_err(|error| {
            AppError::credential(format!("failed to open keyring entry: {error}"))
        })?;
        entry.set_password(secret).map_err(|error| {
            AppError::credential(format!("failed to write keyring entry: {error}"))
        })
    }

    fn get_secret(&self, credential_ref: &str) -> AppResult<String> {
        read_system_secret(credential_ref)
    }

    fn delete_secret(&self, credential_ref: &str) -> AppResult<()> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, credential_ref).map_err(|error| {
            AppError::credential(format!("failed to open keyring entry: {error}"))
        })?;
        entry.delete_credential().map_err(system_keyring_error)
    }
}

pub fn read_system_secret(credential_ref: &str) -> AppResult<String> {
    let credential_ref = required_text("凭据引用", credential_ref)?;
    let entry = keyring::Entry::new(KEYRING_SERVICE, &credential_ref)
        .map_err(|error| AppError::credential(format!("failed to open keyring entry: {error}")))?;
    entry.get_password().map_err(system_keyring_error)
}

fn system_keyring_error(error: keyring::Error) -> AppError {
    match error {
        keyring::Error::NoEntry => AppError::not_found("credential secret not found"),
        error => AppError::credential(format!("keyring operation failed: {error}")),
    }
}

fn credential_ref_for_id(id: &str) -> String {
    format!("credential:{id}")
}

fn normalized_id(id: Option<String>) -> Option<String> {
    id.and_then(|value| {
        let value = value.trim().to_string();
        if value.is_empty() {
            None
        } else {
            Some(value)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::credential::CredentialKind;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingSecretStore {
        inner: MemorySecretStore,
        get_calls: AtomicUsize,
    }

    impl CountingSecretStore {
        fn new() -> Self {
            Self {
                inner: MemorySecretStore::default(),
                get_calls: AtomicUsize::new(0),
            }
        }
    }

    impl SecretStore for CountingSecretStore {
        fn set_secret(&self, credential_ref: &str, secret: &str) -> AppResult<()> {
            self.inner.set_secret(credential_ref, secret)
        }

        fn get_secret(&self, credential_ref: &str) -> AppResult<String> {
            self.get_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.get_secret(credential_ref)
        }

        fn delete_secret(&self, credential_ref: &str) -> AppResult<()> {
            self.inner.delete_secret(credential_ref)
        }
    }

    #[test]
    fn secret_cache_avoids_repeated_backend_reads_and_invalidates_on_mutations() {
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        let backend = Arc::new(CountingSecretStore::new());
        let service = CredentialService::with_secret_store(store, backend.clone());

        let saved = service
            .save_credential(CredentialDraft {
                id: Some("cred-1".into()),
                name: "SSH".into(),
                kind: CredentialKind::SshPassword,
                secret: "first-secret".into(),
            })
            .unwrap();
        // Save populated the cache; repeated reads (even across clones) should hit memory.
        let cloned = service.clone();
        assert_eq!(
            service.read_secret(&saved.credential_ref).unwrap(),
            "first-secret"
        );
        assert_eq!(
            cloned.read_secret(&saved.credential_ref).unwrap(),
            "first-secret"
        );
        assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

        // Fresh service starts with cold cache -> reads backend once, then hits cache.
        let cold_service = CredentialService::with_secret_store(
            Arc::new(SqliteStore::open_in_memory().unwrap()),
            backend.clone(),
        );
        assert_eq!(
            cold_service.read_secret(&saved.credential_ref).unwrap(),
            "first-secret"
        );
        assert_eq!(
            cold_service.read_secret(&saved.credential_ref).unwrap(),
            "first-secret"
        );
        assert_eq!(backend.get_calls.load(Ordering::SeqCst), 1);

        // Delete invalidates cache.
        service.delete_credential(&saved.id).unwrap();
        assert!(service.read_secret(&saved.credential_ref).is_err());
    }
}
