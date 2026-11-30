//! Storage-backed supervisor policy & preset cache and wake-up notifications.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use loom_core::{LoomError, Result, SupervisorPresetId, Timestamp};
use loom_persistence::Persistence;
use loom_supervisor::{
    StoredSupervisorPolicy, SupervisorPolicy, SupervisorPolicyDocument, SupervisorPolicyField,
    SupervisorPolicyOverrides, SupervisorPolicyProvenance, SupervisorPreset, SupervisorScope,
    compute_overrides_from_local, default_engineering_lead_preset, diff_effective_into_overrides,
    effective_policy, provenance, validate_preset_name,
};
use tokio::sync::Notify;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ResolvedSupervisorPolicy {
    pub scope: SupervisorScope,
    pub version: u64,
    pub stored: bool,
    pub policy: SupervisorPolicy,
    pub applied_preset_id: Option<SupervisorPresetId>,
    pub applied_preset_name: Option<String>,
    pub applied_preset_version: Option<u64>,
    pub overrides: SupervisorPolicyOverrides,
    pub provenance: SupervisorPolicyProvenance,
    pub updated_at: Option<Timestamp>,
}

struct SupervisorServiceInner {
    policies: BTreeMap<SupervisorScope, StoredSupervisorPolicy>,
    presets: BTreeMap<SupervisorPresetId, SupervisorPreset>,
}

pub(crate) struct SupervisorService {
    inner: Mutex<SupervisorServiceInner>,
    has_policies: Arc<AtomicBool>,
    has_model_preferences: Arc<AtomicBool>,
    policy_changed: Arc<Notify>,
    model_timeout_ms: AtomicU64,
}

impl Default for SupervisorService {
    fn default() -> Self {
        Self::new()
    }
}

impl SupervisorService {
    pub(crate) fn new() -> Self {
        let mut presets = BTreeMap::new();
        let builtin = default_engineering_lead_preset(Timestamp::now());
        presets.insert(builtin.id, builtin);
        Self {
            inner: Mutex::new(SupervisorServiceInner {
                policies: BTreeMap::new(),
                presets,
            }),
            has_policies: Arc::new(AtomicBool::new(false)),
            has_model_preferences: Arc::new(AtomicBool::new(false)),
            policy_changed: Arc::new(Notify::new()),
            model_timeout_ms: AtomicU64::new(
                crate::supervisor_model::DEFAULT_SUPERVISOR_MODEL_TIMEOUT.as_millis() as u64,
            ),
        }
    }

    pub(crate) fn model_timeout(&self) -> Duration {
        Duration::from_millis(self.model_timeout_ms.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    pub(crate) fn set_model_timeout(&self, timeout: Duration) {
        let millis = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
        self.model_timeout_ms.store(millis, Ordering::Relaxed);
    }

    pub(crate) fn load_from_persistence(&self, persistence: &dyn Persistence) -> Result<()> {
        persistence.seed_builtin_supervisor_presets(Timestamp::now())?;
        let presets = persistence.load_all_supervisor_presets()?;
        let rows = persistence.load_all_supervisor_policies()?;

        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.presets.clear();
        for preset in presets {
            guard.presets.insert(preset.id, preset);
        }
        guard.policies.clear();
        for row in rows {
            guard.policies.insert(row.scope, row);
        }
        let non_empty = self.refresh_atomic_flags_locked(&guard);
        drop(guard);
        if non_empty {
            self.policy_changed.notify_waiters();
        }
        Ok(())
    }

    fn refresh_atomic_flags_locked(&self, guard: &SupervisorServiceInner) -> bool {
        let non_empty = !guard.policies.is_empty();
        let any_model_prefs = guard.policies.keys().any(|scope| {
            resolve_scope_locked(guard, *scope)
                .map(|resolved| !resolved.policy.model_preferences.is_empty())
                .unwrap_or(false)
        });
        self.has_policies.store(non_empty, Ordering::SeqCst);
        self.has_model_preferences
            .store(any_model_prefs, Ordering::SeqCst);
        non_empty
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

    pub(crate) fn list_presets(&self) -> Vec<SupervisorPreset> {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mut presets: Vec<SupervisorPreset> = guard.presets.values().cloned().collect();
        presets.sort_by(|a, b| {
            b.builtin
                .cmp(&a.builtin)
                .then_with(|| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                })
                .then_with(|| a.id.cmp(&b.id))
        });
        presets
    }

    pub(crate) fn get_preset(&self, id: SupervisorPresetId) -> Option<SupervisorPreset> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .presets
            .get(&id)
            .cloned()
    }

    /// Creates (`expected_version == 0`) or updates a global supervisor preset,
    /// returning `(saved_preset, affected_scopes)` for live event journaling.
    pub(crate) fn save_preset(
        &self,
        persistence: Option<&Arc<dyn Persistence>>,
        id: SupervisorPresetId,
        expected_version: u64,
        name: &str,
        bundle: &SupervisorPolicy,
    ) -> Result<(SupervisorPreset, Vec<(SupervisorScope, u64)>)> {
        let valid_name = validate_preset_name(name)?.to_owned();
        let normalized_bundle = bundle.normalized()?;
        let now = Timestamp::now();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);

        if let Some(conflict) = guard
            .presets
            .values()
            .find(|existing| existing.id != id && existing.name.eq_ignore_ascii_case(&valid_name))
        {
            return Err(LoomError::conflict(format!(
                "a supervisor preset named '{}' already exists",
                conflict.name
            )));
        }

        let current_version = guard.presets.get(&id).map_or(0, |preset| preset.version);
        if current_version != expected_version {
            return Err(LoomError::conflict(format!(
                "supervisor preset version conflict for {id}: expected {expected_version}, current \
                 version is {current_version}"
            )));
        }

        // Fail closed before saving if any applied scope's merged overrides
        // would violate effective policy constraints (e.g. max kind count).
        let mut affected = Vec::new();
        for (scope, row) in &guard.policies {
            if row.applied_preset_id == Some(id) {
                effective_policy(&normalized_bundle, &row.overrides)?;
                affected.push((*scope, row.version));
            }
        }

        let builtin = guard.presets.get(&id).map_or_else(
            || id == loom_supervisor::ENGINEERING_LEAD_PRESET_ID,
            |existing| existing.builtin,
        );
        let created_at = guard
            .presets
            .get(&id)
            .map_or(now, |existing| existing.created_at);

        let saved = if let Some(persistence) = persistence {
            persistence.save_supervisor_preset(
                id,
                expected_version,
                &valid_name,
                &normalized_bundle,
                builtin,
                now,
            )?
        } else {
            let effective_now = if now < created_at { created_at } else { now };
            SupervisorPreset {
                id,
                name: valid_name,
                builtin,
                version: current_version.saturating_add(1),
                bundle: normalized_bundle,
                created_at,
                updated_at: effective_now,
            }
        };

        guard.presets.insert(saved.id, saved.clone());
        self.refresh_atomic_flags_locked(&guard);
        drop(guard);
        self.policy_changed.notify_waiters();
        Ok((saved, affected))
    }

    /// Deletes a non-built-in preset iff no scope currently applies it.
    pub(crate) fn delete_preset(
        &self,
        persistence: Option<&Arc<dyn Persistence>>,
        id: SupervisorPresetId,
    ) -> Result<()> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(existing) = guard.presets.get(&id) else {
            return Err(LoomError::not_found("supervisor preset", id));
        };
        if existing.builtin {
            return Err(LoomError::invalid_request(
                "built-in supervisor preset cannot be deleted; edit it instead",
            ));
        }
        if let Some((scope, _)) = guard
            .policies
            .iter()
            .find(|(_, row)| row.applied_preset_id == Some(id))
        {
            return Err(LoomError::conflict(format!(
                "supervisor preset {id} is still applied to {scope}; detach it before deleting"
            )));
        }
        if let Some(persistence) = persistence {
            persistence.delete_supervisor_preset(id)?;
        }
        guard.presets.remove(&id);
        Ok(())
    }

    /// Resolves the live effective policy, preset metadata, overrides, and
    /// provenance for `scope`. Returns dormant default if no policy is stored.
    pub(crate) fn get_effective_policy(
        &self,
        scope: SupervisorScope,
    ) -> Result<ResolvedSupervisorPolicy> {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        resolve_scope_locked(&guard, scope)
    }

    pub(crate) fn set_policy(
        &self,
        persistence: Option<&Arc<dyn Persistence>>,
        scope: SupervisorScope,
        expected_version: u64,
        policy: &SupervisorPolicy,
    ) -> Result<ResolvedSupervisorPolicy> {
        let normalized = policy.normalized()?;
        let now = Timestamp::now();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let current_version = guard.policies.get(&scope).map_or(0, |row| row.version);
        if current_version != expected_version {
            return Err(LoomError::conflict(format!(
                "supervisor policy version conflict for {scope}: expected {expected_version}, \
                 current version is {current_version}"
            )));
        }

        let document = match guard.policies.get(&scope) {
            Some(existing) if existing.applied_preset_id.is_some() => {
                let preset_id = existing.applied_preset_id.expect("checked Some");
                let preset = guard
                    .presets
                    .get(&preset_id)
                    .ok_or_else(|| LoomError::not_found("supervisor preset", preset_id))?;
                let current_effective = effective_policy(&preset.bundle, &existing.overrides)?;
                let next_overrides = diff_effective_into_overrides(
                    &preset.bundle,
                    &current_effective,
                    &existing.overrides,
                    &normalized,
                )?;
                SupervisorPolicyDocument {
                    policy: SupervisorPolicy::default(),
                    applied_preset_id: Some(preset_id),
                    overrides: next_overrides,
                }
            }
            _ => SupervisorPolicyDocument {
                policy: normalized,
                applied_preset_id: None,
                overrides: SupervisorPolicyOverrides::default(),
            },
        };

        let stored = persist_policy_document(persistence, scope, expected_version, &document, now)?;
        guard.policies.insert(scope, stored);
        self.refresh_atomic_flags_locked(&guard);
        let resolved = resolve_scope_locked(&guard, scope)?;
        drop(guard);
        self.policy_changed.notify_waiters();
        Ok(resolved)
    }

    /// Atomically merges an incremental policy mutation against the effective
    /// policy for `scope` under optimistic concurrency. If a preset is applied,
    /// the diff is stored in field-level `overrides` without altering the
    /// global preset or breaking the live link.
    pub(crate) fn update_policy(
        &self,
        persistence: Option<&Arc<dyn Persistence>>,
        scope: SupervisorScope,
        expected_version: u64,
        mutate: impl FnOnce(&mut SupervisorPolicy) -> Result<()>,
    ) -> Result<ResolvedSupervisorPolicy> {
        let now = Timestamp::now();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let current_version = guard.policies.get(&scope).map_or(0, |row| row.version);
        if current_version != expected_version {
            return Err(LoomError::conflict(format!(
                "supervisor policy version conflict for {scope}: expected {expected_version}, \
                 current version is {current_version}"
            )));
        }

        let current_resolved = resolve_scope_locked(&guard, scope)?;
        let before_effective = current_resolved.policy;
        let mut next_effective = before_effective.clone();
        mutate(&mut next_effective)?;
        let normalized_next = next_effective.normalized()?;

        let document = if let Some(preset_id) = current_resolved.applied_preset_id {
            let preset = guard
                .presets
                .get(&preset_id)
                .ok_or_else(|| LoomError::not_found("supervisor preset", preset_id))?;
            let next_overrides = diff_effective_into_overrides(
                &preset.bundle,
                &before_effective,
                &current_resolved.overrides,
                &normalized_next,
            )?;
            SupervisorPolicyDocument {
                policy: SupervisorPolicy::default(),
                applied_preset_id: Some(preset_id),
                overrides: next_overrides,
            }
        } else {
            SupervisorPolicyDocument {
                policy: normalized_next,
                applied_preset_id: None,
                overrides: SupervisorPolicyOverrides::default(),
            }
        };

        let stored = persist_policy_document(persistence, scope, expected_version, &document, now)?;
        guard.policies.insert(scope, stored);
        self.refresh_atomic_flags_locked(&guard);
        let resolved = resolve_scope_locked(&guard, scope)?;
        drop(guard);
        self.policy_changed.notify_waiters();
        Ok(resolved)
    }

    /// Applies `preset_id` to `scope` under optimistic concurrency. If `scope`
    /// already had a local policy, fields differing from the preset are
    /// pre-filled as overrides so existing settings are not silently wiped.
    pub(crate) fn apply_preset(
        &self,
        persistence: Option<&Arc<dyn Persistence>>,
        scope: SupervisorScope,
        preset_id: SupervisorPresetId,
        expected_version: u64,
    ) -> Result<ResolvedSupervisorPolicy> {
        let now = Timestamp::now();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(preset) = guard.presets.get(&preset_id).cloned() else {
            return Err(LoomError::not_found("supervisor preset", preset_id));
        };
        let current_version = guard.policies.get(&scope).map_or(0, |row| row.version);
        if current_version != expected_version {
            return Err(LoomError::conflict(format!(
                "supervisor policy version conflict for {scope}: expected {expected_version}, \
                 current version is {current_version}"
            )));
        }

        let overrides = match guard.policies.get(&scope) {
            None => SupervisorPolicyOverrides::default(),
            Some(existing) if existing.applied_preset_id.is_none() => {
                compute_overrides_from_local(&preset.bundle, &existing.policy)?
            }
            Some(existing) => existing.overrides.clone(),
        };
        // Validate effective policy before persisting.
        effective_policy(&preset.bundle, &overrides)?;

        let document = SupervisorPolicyDocument {
            policy: SupervisorPolicy::default(),
            applied_preset_id: Some(preset_id),
            overrides,
        };
        let stored = persist_policy_document(persistence, scope, expected_version, &document, now)?;
        guard.policies.insert(scope, stored);
        self.refresh_atomic_flags_locked(&guard);
        let resolved = resolve_scope_locked(&guard, scope)?;
        drop(guard);
        self.policy_changed.notify_waiters();
        Ok(resolved)
    }

    /// Detaches the applied preset from `scope`, materializing the current
    /// effective policy as a full standalone local policy.
    pub(crate) fn detach_preset(
        &self,
        persistence: Option<&Arc<dyn Persistence>>,
        scope: SupervisorScope,
        expected_version: u64,
    ) -> Result<ResolvedSupervisorPolicy> {
        let now = Timestamp::now();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let current_version = guard.policies.get(&scope).map_or(0, |row| row.version);
        if current_version != expected_version {
            return Err(LoomError::conflict(format!(
                "supervisor policy version conflict for {scope}: expected {expected_version}, \
                 current version is {current_version}"
            )));
        }
        let current = resolve_scope_locked(&guard, scope)?;
        if current.applied_preset_id.is_none() {
            return Err(LoomError::invalid_request(format!(
                "supervisor policy for {scope} has no applied preset to detach"
            )));
        }

        let document = SupervisorPolicyDocument {
            policy: current.policy,
            applied_preset_id: None,
            overrides: SupervisorPolicyOverrides::default(),
        };
        let stored = persist_policy_document(persistence, scope, expected_version, &document, now)?;
        guard.policies.insert(scope, stored);
        self.refresh_atomic_flags_locked(&guard);
        let resolved = resolve_scope_locked(&guard, scope)?;
        drop(guard);
        self.policy_changed.notify_waiters();
        Ok(resolved)
    }

    /// Merges explicit field-level overrides on a preset-linked `scope`.
    pub(crate) fn set_override(
        &self,
        persistence: Option<&Arc<dyn Persistence>>,
        scope: SupervisorScope,
        expected_version: u64,
        patch: &SupervisorPolicyOverrides,
    ) -> Result<ResolvedSupervisorPolicy> {
        let now = Timestamp::now();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let current_version = guard.policies.get(&scope).map_or(0, |row| row.version);
        if current_version != expected_version {
            return Err(LoomError::conflict(format!(
                "supervisor policy version conflict for {scope}: expected {expected_version}, \
                 current version is {current_version}"
            )));
        }
        let Some(existing) = guard.policies.get(&scope).cloned() else {
            return Err(LoomError::invalid_request(format!(
                "supervisor policy for {scope} has no applied preset to override"
            )));
        };
        let Some(preset_id) = existing.applied_preset_id else {
            return Err(LoomError::invalid_request(format!(
                "supervisor policy for {scope} has no applied preset to override"
            )));
        };
        let preset = guard
            .presets
            .get(&preset_id)
            .ok_or_else(|| LoomError::not_found("supervisor preset", preset_id))?;

        let mut next_overrides = existing.overrides;
        next_overrides.merge_from(patch)?;
        effective_policy(&preset.bundle, &next_overrides)?;

        let document = SupervisorPolicyDocument {
            policy: SupervisorPolicy::default(),
            applied_preset_id: Some(preset_id),
            overrides: next_overrides,
        };
        let stored = persist_policy_document(persistence, scope, expected_version, &document, now)?;
        guard.policies.insert(scope, stored);
        self.refresh_atomic_flags_locked(&guard);
        let resolved = resolve_scope_locked(&guard, scope)?;
        drop(guard);
        self.policy_changed.notify_waiters();
        Ok(resolved)
    }

    /// Clears a single field-level override on a preset-linked `scope`,
    /// restoring the preset's live value for that field.
    pub(crate) fn clear_override(
        &self,
        persistence: Option<&Arc<dyn Persistence>>,
        scope: SupervisorScope,
        expected_version: u64,
        field: &SupervisorPolicyField,
    ) -> Result<ResolvedSupervisorPolicy> {
        let now = Timestamp::now();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let current_version = guard.policies.get(&scope).map_or(0, |row| row.version);
        if current_version != expected_version {
            return Err(LoomError::conflict(format!(
                "supervisor policy version conflict for {scope}: expected {expected_version}, \
                 current version is {current_version}"
            )));
        }
        let Some(existing) = guard.policies.get(&scope).cloned() else {
            return Err(LoomError::invalid_request(format!(
                "supervisor policy for {scope} has no applied preset"
            )));
        };
        let Some(preset_id) = existing.applied_preset_id else {
            return Err(LoomError::invalid_request(format!(
                "supervisor policy for {scope} has no applied preset"
            )));
        };
        let preset = guard
            .presets
            .get(&preset_id)
            .ok_or_else(|| LoomError::not_found("supervisor preset", preset_id))?;

        let mut next_overrides = existing.overrides;
        next_overrides.clear_field(field)?;
        effective_policy(&preset.bundle, &next_overrides)?;

        let document = SupervisorPolicyDocument {
            policy: SupervisorPolicy::default(),
            applied_preset_id: Some(preset_id),
            overrides: next_overrides,
        };
        let stored = persist_policy_document(persistence, scope, expected_version, &document, now)?;
        guard.policies.insert(scope, stored);
        self.refresh_atomic_flags_locked(&guard);
        let resolved = resolve_scope_locked(&guard, scope)?;
        drop(guard);
        self.policy_changed.notify_waiters();
        Ok(resolved)
    }
}

fn persist_policy_document(
    persistence: Option<&Arc<dyn Persistence>>,
    scope: SupervisorScope,
    expected_version: u64,
    document: &SupervisorPolicyDocument,
    now: Timestamp,
) -> Result<StoredSupervisorPolicy> {
    let normalized_doc = document.normalized()?;
    if let Some(persistence) = persistence {
        persistence.save_supervisor_policy_document(scope, expected_version, &normalized_doc, now)
    } else {
        Ok(StoredSupervisorPolicy {
            scope,
            version: expected_version.saturating_add(1),
            policy: normalized_doc.policy,
            applied_preset_id: normalized_doc.applied_preset_id,
            overrides: normalized_doc.overrides,
            updated_at: now,
        })
    }
}

fn resolve_scope_locked(
    guard: &SupervisorServiceInner,
    scope: SupervisorScope,
) -> Result<ResolvedSupervisorPolicy> {
    let Some(stored) = guard.policies.get(&scope) else {
        let policy = SupervisorPolicy::default();
        let overrides = SupervisorPolicyOverrides::default();
        return Ok(ResolvedSupervisorPolicy {
            scope,
            version: 0,
            stored: false,
            provenance: provenance(false, &policy, &overrides),
            policy,
            applied_preset_id: None,
            applied_preset_name: None,
            applied_preset_version: None,
            overrides,
            updated_at: None,
        });
    };

    if let Some(preset_id) = stored.applied_preset_id {
        let Some(preset) = guard.presets.get(&preset_id) else {
            return Err(LoomError::not_found("supervisor preset", preset_id));
        };
        let effective = effective_policy(&preset.bundle, &stored.overrides)?;
        let prov = provenance(true, &effective, &stored.overrides);
        return Ok(ResolvedSupervisorPolicy {
            scope,
            version: stored.version,
            stored: true,
            policy: effective,
            applied_preset_id: Some(preset_id),
            applied_preset_name: Some(preset.name.clone()),
            applied_preset_version: Some(preset.version),
            overrides: stored.overrides.clone(),
            provenance: prov,
            updated_at: Some(stored.updated_at),
        });
    }

    let prov = provenance(false, &stored.policy, &stored.overrides);
    Ok(ResolvedSupervisorPolicy {
        scope,
        version: stored.version,
        stored: true,
        policy: stored.policy.clone(),
        applied_preset_id: None,
        applied_preset_name: None,
        applied_preset_version: None,
        overrides: SupervisorPolicyOverrides::default(),
        provenance: prov,
        updated_at: Some(stored.updated_at),
    })
}
