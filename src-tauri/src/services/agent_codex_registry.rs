use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::{
    error::{AppError, AppResult},
    models::{ai::AiApprovalMode, terminal::RuntimeSessionInfo},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentCli {
    #[default]
    Codex,
    Claude,
    Antigravity,
}

impl AgentCli {
    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex CLI",
            Self::Claude => "Claude Code CLI",
            Self::Antigravity => "Antigravity CLI",
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct AgentCodexSession {
    pub agent_session_id: String,
    pub cli: AgentCli,
    pub target_runtime_session_id: String,
    pub target_saved_session_id: Option<String>,
    pub target_label: String,
    pub approval_mode: AiApprovalMode,
    pub runtime: RuntimeSessionInfo,
}

type SessionSlot = Arc<AsyncMutex<Option<AgentCodexSession>>>;

/// A launch/close gate per connection; independent connections can start concurrently.
#[derive(Default)]
pub struct AgentCodexRegistry {
    slots: Mutex<HashMap<String, SessionSlot>>,
}

pub fn connection_key(saved_session_id: Option<&str>, runtime_session_id: &str) -> String {
    match saved_session_id {
        Some(id) => format!("connection:{id}"),
        None => format!("runtime:{runtime_session_id}"),
    }
}

fn prune_empty_slots(slots: &mut HashMap<String, SessionSlot>) {
    slots.retain(|_, slot| {
        if Arc::strong_count(slot) > 1 {
            return true;
        }
        match slot.try_lock() {
            Ok(guard) => guard.is_some(),
            Err(_) => true,
        }
    });
}

impl AgentCodexRegistry {
    pub async fn clear(&self, key: &str, agent_session_id: &str) -> AppResult<()> {
        {
            let mut slot = self.lock(key).await?;
            if slot
                .as_ref()
                .is_some_and(|session| session.agent_session_id == agent_session_id)
            {
                *slot = None;
            }
        }
        if let Ok(mut slots) = self.slots.lock() {
            prune_empty_slots(&mut slots);
        }
        Ok(())
    }

    pub async fn lock(&self, key: &str) -> AppResult<OwnedMutexGuard<Option<AgentCodexSession>>> {
        let slot = {
            let mut slots = self
                .slots
                .lock()
                .map_err(|_| AppError::ai("Agent 会话锁已损坏"))?;
            prune_empty_slots(&mut slots);
            slots.entry(key.to_string()).or_default().clone()
        };
        Ok(slot.lock_owned().await)
    }

    pub async fn find(
        &self,
        agent_session_id: &str,
    ) -> AppResult<Option<OwnedMutexGuard<Option<AgentCodexSession>>>> {
        let slots = {
            let mut slots = self
                .slots
                .lock()
                .map_err(|_| AppError::ai("Agent 会话锁已损坏"))?;
            prune_empty_slots(&mut slots);
            slots.values().cloned().collect::<Vec<_>>()
        };
        let mut contended = Vec::new();
        for slot in slots {
            match slot.clone().try_lock_owned() {
                Ok(guard) => {
                    if guard
                        .as_ref()
                        .is_some_and(|session| session.agent_session_id == agent_session_id)
                    {
                        return Ok(Some(guard));
                    }
                }
                Err(_) => contended.push(slot),
            }
        }
        for slot in contended {
            let guard = slot.lock_owned().await;
            if guard
                .as_ref()
                .is_some_and(|session| session.agent_session_id == agent_session_id)
            {
                return Ok(Some(guard));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::terminal::RuntimeSessionKind;

    fn session() -> AgentCodexSession {
        AgentCodexSession {
            agent_session_id: "agent-a".into(),
            cli: AgentCli::Codex,
            target_runtime_session_id: "ssh-tab-a".into(),
            target_saved_session_id: Some("ssh-a".into()),
            target_label: "SSH A".into(),
            approval_mode: AiApprovalMode::Safe,
            runtime: RuntimeSessionInfo {
                runtime_session_id: "codex-pty-a".into(),
                saved_session_id: None,
                history_scope_kind: None,
                history_scope_id: None,
                pane_id: "agent:connection:ssh-a".into(),
                title: "Codex".into(),
                kind: RuntimeSessionKind::Local,
                initial_cwd: None,
                cols: 80,
                rows: 30,
            },
        }
    }

    #[tokio::test]
    async fn queued_tab_observes_published_process_and_close_clears_shared_slot() {
        let registry = Arc::new(AgentCodexRegistry::default());
        let mut first = registry.lock("connection:ssh-a").await.unwrap();
        let queued_registry = registry.clone();
        let queued = tokio::spawn(async move {
            queued_registry
                .lock("connection:ssh-a")
                .await
                .unwrap()
                .clone()
        });
        *first = Some(session());
        drop(first);
        let reused = queued.await.unwrap().unwrap();
        assert_eq!(reused.runtime.runtime_session_id, "codex-pty-a");
        assert_eq!(reused.target_runtime_session_id, "ssh-tab-a");
        assert!(registry.find("unrelated-agent").await.unwrap().is_none());
        let mut closing = registry.find("agent-a").await.unwrap().unwrap();
        *closing = None;
        drop(closing);
        assert!(registry.lock("connection:ssh-a").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn late_exit_cleanup_does_not_remove_a_replacement_process() {
        let registry = AgentCodexRegistry::default();
        *registry.lock("connection:ssh-a").await.unwrap() = Some(session());
        registry
            .clear("connection:ssh-a", "previous-agent")
            .await
            .unwrap();
        assert!(registry.find("agent-a").await.unwrap().is_some());
        registry.clear("connection:ssh-a", "agent-a").await.unwrap();
        assert!(registry.find("agent-a").await.unwrap().is_none());
    }

    #[test]
    fn identity_is_connection_scoped_and_transient_runtimes_stay_isolated() {
        assert_eq!(
            connection_key(Some("ssh-1"), "tab-a"),
            connection_key(Some("ssh-1"), "tab-b")
        );
        assert_ne!(
            connection_key(Some("ssh-1"), "a"),
            connection_key(Some("ssh-2"), "a")
        );
        assert_ne!(connection_key(None, "a"), connection_key(None, "b"));
        assert_ne!(connection_key(None, "a"), connection_key(Some("a"), "a"));
    }

    #[tokio::test]
    async fn concurrent_opens_share_gate_without_blocking_other_connections() {
        let registry = Arc::new(AgentCodexRegistry::default());
        let first = registry.lock("connection:a").await.unwrap();
        let pending_registry = registry.clone();
        let mut pending =
            tokio::spawn(async move { pending_registry.lock("connection:a").await.unwrap() });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut pending)
                .await
                .is_err()
        );
        let other = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            registry.lock("connection:b"),
        )
        .await
        .unwrap()
        .unwrap();
        drop(other);
        drop(first);
        assert!(pending.await.is_ok());
    }

    #[tokio::test]
    async fn find_does_not_wait_on_unrelated_locked_connection_and_clear_prunes_slots() {
        let registry = Arc::new(AgentCodexRegistry::default());
        {
            let mut slot_a = registry.lock("connection:ssh-a").await.unwrap();
            *slot_a = Some(session());
        }
        // Hold an unrelated connection lock (e.g. slow probe in progress).
        let _unrelated_lock = registry.lock("connection:ssh-slow").await.unwrap();

        let found = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            registry.find("agent-a"),
        )
        .await
        .expect("finding unlocked session must not block on unrelated locked slot")
        .unwrap();
        assert!(found.is_some());
        drop(found);

        registry.clear("connection:ssh-a", "agent-a").await.unwrap();
        drop(_unrelated_lock);
        registry.clear("connection:ssh-slow", "none").await.unwrap();
        assert!(
            registry.slots.lock().unwrap().is_empty(),
            "cleared idle slots should be pruned to prevent leaks"
        );
    }
}
