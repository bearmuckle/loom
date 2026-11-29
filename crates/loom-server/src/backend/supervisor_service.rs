//! Storage-backed supervisor policy cache and wake-up notifications.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use loom_core::{LoomError, Result, Timestamp};
use loom_persistence::Persistence;
use loom_supervisor::{StoredSupervisorPolicy, SupervisorPolicy, SupervisorScope};
use tokio::sync::Notify;

pub(crate) struct SupervisorService {
    policies: Mutex<BTreeMap<SupervisorScope, StoredSupervisorPolicy>>,
    has_policies: Arc<AtomicBool>,
    has_model_preferences: Arc<AtomicBool>,
    policy_changed: Arc<Notify>,
}

impl Default for SupervisorService {
    fn default() -> Self {
        Self::new()
    }
}

impl SupervisorService {
    pub(crate) fn new() -> Self {
        Self {
            policies: Mutex::new(BTreeMap::new()),
            has_policies: Arc::new(AtomicBool::new(false)),
            has_model_preferences: Arc::new(AtomicBool::new(false)),
            policy_changed: Arc::new(Notify::new()),
        }
    }

    pub(crate) fn load_from_persistence(&self, persistence: &dyn Persistence) -> Result<()> {
        let rows = persistence.load_all_supervisor_policies()?;
        let mut guard = self.policies.lock().unwrap_or_else(PoisonError::into_inner);
        guard.clear();
        for row in rows {
            guard.insert(row.scope, row);
        }
        let non_empty = !guard.is_empty();
        let any_model_prefs = guard
            .values()
            .any(|row| !row.policy.model_preferences.is_empty());
        self.has_policies.store(non_empty, Ordering::SeqCst);
        self.has_model_preferences
            .store(any_model_prefs, Ordering::SeqCst);
        if non_empty {
            self.policy_changed.notify_waiters();
        }
        Ok(())
    }

    pub(crate) fn has_policies_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.has_policies)
    }

    pub(crate) fn has_model_preferences_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.has_model_preferences)
    }

    pub(crate) fn policy_changed_notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.policy_changed)
    }

    pub(crate) fn get_policy(&self, scope: SupervisorScope) -> Option<StoredSupervisorPolicy> {
        self.policies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&scope)
            .cloned()
    }

    pub(crate) fn set_policy(
        &self,
        persistence: Option<&Arc<dyn Persistence>>,
        scope: SupervisorScope,
        expected_version: u64,
        policy: &SupervisorPolicy,
    ) -> Result<StoredSupervisorPolicy> {
        let normalized = policy.normalized()?;
        let now = Timestamp::now();
        let mut guard = self.policies.lock().unwrap_or_else(PoisonError::into_inner);
        let stored = if let Some(persistence) = persistence {
            persistence.save_supervisor_policy(scope, expected_version, &normalized, now)?
        } else {
            let current_version = guard.get(&scope).map_or(0, |row| row.version);
            if current_version != expected_version {
                return Err(LoomError::conflict(format!(
                    "supervisor policy version conflict for {scope}: expected {expected_version}, \
                     current version is {current_version}"
                )));
            }
            StoredSupervisorPolicy {
                scope,
                version: current_version.saturating_add(1),
                policy: normalized,
                updated_at: now,
            }
        };
        guard.insert(scope, stored.clone());
        let any_model_prefs = guard
            .values()
            .any(|row| !row.policy.model_preferences.is_empty());
        self.has_policies.store(true, Ordering::SeqCst);
        self.has_model_preferences
            .store(any_model_prefs, Ordering::SeqCst);
        drop(guard);
        self.policy_changed.notify_waiters();
        Ok(stored)
    }

    /// Atomically merges an incremental policy mutation against the currently
    /// stored policy (or [`SupervisorPolicy::default`] when none is stored yet)
    /// under optimistic concurrency without replacing unrelated fields.
    pub(crate) fn update_policy(
        &self,
        persistence: Option<&Arc<dyn Persistence>>,
        scope: SupervisorScope,
        expected_version: u64,
        mutate: impl FnOnce(&mut SupervisorPolicy) -> Result<()>,
    ) -> Result<StoredSupervisorPolicy> {
        let now = Timestamp::now();
        let mut guard = self.policies.lock().unwrap_or_else(PoisonError::into_inner);
        let current_version = guard.get(&scope).map_or(0, |row| row.version);
        if current_version != expected_version {
            return Err(LoomError::conflict(format!(
                "supervisor policy version conflict for {scope}: expected {expected_version}, \
                 current version is {current_version}"
            )));
        }
        let mut policy = guard
            .get(&scope)
            .map(|row| row.policy.clone())
            .unwrap_or_default();
        mutate(&mut policy)?;
        let normalized = policy.normalized()?;
        let stored = if let Some(persistence) = persistence {
            persistence.save_supervisor_policy(scope, expected_version, &normalized, now)?
        } else {
            StoredSupervisorPolicy {
                scope,
                version: current_version.saturating_add(1),
                policy: normalized,
                updated_at: now,
            }
        };
        guard.insert(scope, stored.clone());
        let any_model_prefs = guard
            .values()
            .any(|row| !row.policy.model_preferences.is_empty());
        self.has_policies.store(true, Ordering::SeqCst);
        self.has_model_preferences
            .store(any_model_prefs, Ordering::SeqCst);
        drop(guard);
        self.policy_changed.notify_waiters();
        Ok(stored)
    }
}
