use super::*;

pub(crate) fn assigned_node_id(
    session_node_ids: &BTreeMap<AgentSessionId, String>,
    session_id: AgentSessionId,
) -> Result<&str, LoomError> {
    session_node_ids
        .get(&session_id)
        .map(String::as_str)
        .ok_or_else(|| {
            LoomError::new(
                ErrorCode::NotFound,
                format!("session {session_id} has no assigned worker node"),
                false,
            )
        })
}

/// Resolve legacy raw IDs only when exactly one provider offers the model.
/// Explicit provider selections never fall back to another provider.
pub(crate) fn resolve_model_choice(models: &[ModelId], model: &ModelId) -> Option<ModelId> {
    if models.contains(model) {
        return Some(model.clone());
    }
    if model.provider_model().is_some() {
        return None;
    }
    let mut matches = models.iter().filter(|candidate| {
        candidate
            .provider_model()
            .is_some_and(|(_, raw)| raw == *model)
    });
    let first = matches.next()?;
    matches.next().is_none().then(|| first.clone())
}

/// Preserve unavailable explicit selections and ambiguous legacy IDs so they
/// cannot silently switch providers. Only an absent legacy default may reset.
pub(crate) fn preferred_model_choice(models: &[ModelId], model: &ModelId) -> ModelId {
    resolve_model_choice(models, model).unwrap_or_else(|| {
        if model.provider_model().is_some()
            || models.iter().any(|candidate| {
                candidate
                    .provider_model()
                    .is_some_and(|(_, raw)| raw == *model)
            })
        {
            model.clone()
        } else {
            models.first().cloned().unwrap_or_else(|| model.clone())
        }
    })
}

pub(crate) fn validate_model_for_node(
    node_model_catalogs: &BTreeMap<String, Vec<ModelId>>,
    node_id: &str,
    model: &ModelId,
) -> Result<(), String> {
    let Some(models) = node_model_catalogs.get(node_id) else {
        return Err("model availability has not been checked".to_owned());
    };
    if resolve_model_choice(models, model).is_some() {
        Ok(())
    } else {
        Err(format!(
            "model '{}' is not configured or is ambiguous; select a provider",
            model.as_str()
        ))
    }
}

/// The human-readable provider label for `model`.
pub(crate) fn model_provider_label(
    model: &ModelId,
    provider_names: Option<&BTreeMap<ModelId, String>>,
) -> String {
    let provider = provider_names.and_then(|names| names.get(model));
    if let Some((provider_id, _)) = model.provider_model() {
        provider
            .cloned()
            .unwrap_or_else(|| crate::connection::provider_name_for_id(provider_id.as_str()))
    } else {
        provider.cloned().unwrap_or_else(|| "Provider".to_owned())
    }
}

/// The short model name shown in compact surfaces like the prompt composer,
/// stripping redundant provider/harness prefixes (e.g. `antigravity:`,
/// `claude-code:`, `github-copilot/`, `openai/`) that are only needed while
/// choosing a provider in the dropdown.
pub(crate) fn model_short_label(
    model: &ModelId,
    provider_names: Option<&BTreeMap<ModelId, String>>,
) -> String {
    let provider_model = model.provider_model();
    let provider_id = provider_model
        .as_ref()
        .map(|(provider, _)| provider.as_str().to_owned());
    let raw_owned = provider_model
        .map(|(_, raw)| raw.as_str().to_owned())
        .unwrap_or_else(|| model.as_str().to_owned());
    let mut raw = raw_owned.trim();
    if let Some(pid) = provider_id.as_deref() {
        let colon_prefix = format!("{pid}:");
        if let Some(rest) = raw.strip_prefix(&colon_prefix) {
            raw = rest.trim();
        }
    }
    if let Some(rest) = raw.strip_prefix("antigravity:") {
        if rest.trim() == "default" || rest.trim().is_empty() {
            return "Antigravity (default)".to_owned();
        }
        return rest.trim().to_owned();
    }
    if let Some(rest) = raw.strip_prefix("claude-code:") {
        if rest.trim() == "default" || rest.trim().is_empty() {
            return "Claude Code (default)".to_owned();
        }
        return rest.trim().to_owned();
    }
    if let Some((_, rest)) = raw.rsplit_once('/')
        && !rest.trim().is_empty()
    {
        raw = rest.trim();
    }
    if raw == "default" || raw.is_empty() {
        return format!("{} (default)", model_provider_label(model, provider_names));
    }
    raw.to_owned()
}

/// Keep the provider visible in both Select options and the selected value.
/// Model IDs remain untouched because they carry provider-specific routing.
pub(crate) fn model_choice_label(
    model: &ModelId,
    provider_names: Option<&BTreeMap<ModelId, String>>,
) -> String {
    let provider = model_provider_label(model, provider_names);
    if let Some((_, raw_model)) = model.provider_model() {
        format!("{provider} · {}", raw_model.as_str())
    } else {
        format!("{provider} · {}", model.as_str())
    }
}

pub(crate) fn model_choice_labels(
    models: &[ModelId],
    provider_names: Option<&BTreeMap<ModelId, String>>,
) -> BTreeMap<String, ModelId> {
    models
        .iter()
        .map(|model| (model_choice_label(model, provider_names), model.clone()))
        .collect()
}
