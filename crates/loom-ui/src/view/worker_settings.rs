//! Settings that belong to one worker.
//!
//! The values a worker acts on itself (parallel project agents, the run queue
//! timeout, auto-archive, automatic titles) are stored in that worker's own
//! workspace config, so they can differ between workers. The settings dialog is
//! scoped to one worker at a time; edits go to that worker alone. The shared
//! part of the config, the worker list, is still distributed to every worker
//! without touching these values.

use super::*;

/// The worker-side values of a workspace config.
fn copy_worker_settings(to: &mut WorkspaceConfig, from: &WorkspaceConfig) {
    to.project_agent_concurrency = from.project_agent_concurrency;
    to.run_admission_timeout_secs = from.run_admission_timeout_secs;
    to.auto_archive_completed_agents = from.auto_archive_completed_agents;
    to.auto_title_projects = from.auto_title_projects;
}

/// Prepares `shared` (the config being distributed) for a worker that already
/// holds `peer`: the worker keeps its own values, and the revision never goes
/// below the one it stores, which it would refuse as stale.
pub(super) fn overlay_worker_settings(shared: &mut WorkspaceConfig, peer: &WorkspaceConfig) {
    copy_worker_settings(shared, peer);
    shared.revision = shared.revision.max(peer.revision);
}

/// A config as it is written to a worker: ssh:// entries are deploy targets,
/// not worker endpoints, and are never shared.
fn outgoing(mut config: WorkspaceConfig) -> WorkspaceConfig {
    config
        .worker_nodes
        .retain(|node| !is_ssh_worker_url(&node.url));
    config
}

impl LoomView {
    /// The worker the settings dialog is scoped to.
    pub(crate) fn settings_node_id(&self) -> String {
        self.providers_node_id
            .clone()
            .filter(|node_id| self.node_backends.contains_key(node_id))
            .unwrap_or_else(|| self.default_backend_node_id.clone())
    }

    /// The connected workers the settings dialog can be scoped to: their row id,
    /// worker node id and display name.
    pub(crate) fn settings_scope_choices(&self) -> Vec<(u64, String, String)> {
        self.worker_nodes
            .iter()
            .filter(|node| self.node_backends.contains_key(&node.status.node_id))
            .map(|node| {
                (
                    node.id,
                    node.status.node_id.clone(),
                    worker_node_display_name(node),
                )
            })
            .collect()
    }

    /// The scoped worker's config, once it is known. The home worker's is
    /// always at hand; another worker's is fetched when the scope moves to it.
    pub(crate) fn scoped_workspace_config(&self) -> Option<&WorkspaceConfig> {
        let node_id = self.settings_node_id();
        if node_id == self.default_backend_node_id {
            Some(&self.workspace_config)
        } else {
            self.node_workspace_configs.get(&node_id)
        }
    }

    /// Where a worker's workspace config lives: its connection, and its
    /// workspace when the client already knows it.
    fn workspace_config_target(
        &self,
        node_id: &str,
    ) -> Option<(String, ClientConnection, Option<WorkspaceId>)> {
        if node_id == self.default_backend_node_id {
            let name = self
                .node_names
                .get(node_id)
                .cloned()
                .unwrap_or_else(|| node_id.to_owned());
            return Some((name, self.connection.clone(), Some(self.workspace_id)));
        }
        let node = self
            .worker_nodes
            .iter()
            .find(|node| node.status.node_id == node_id)?;
        let connection = node.connection.clone()?;
        let known = self
            .node_workspaces
            .get(node_id)
            .and_then(|workspaces| active_workspace(workspaces))
            .map(|workspace| workspace.id);
        Some((node.status.name.clone(), connection, known))
    }

    /// Applies `change` to the scoped worker's own settings and stores them on
    /// that worker alone. `change` reports whether it altered anything.
    pub(crate) fn edit_worker_settings(
        &mut self,
        change: impl FnOnce(&mut WorkspaceConfig) -> bool,
        cx: &mut Context<Self>,
    ) {
        let node_id = self.settings_node_id();
        let Some(mut config) = self.scoped_workspace_config().cloned() else {
            return;
        };
        if !change(&mut config) {
            return;
        }
        config.revision = config.revision.saturating_add(1);
        if node_id == self.default_backend_node_id {
            self.workspace_config = config.clone();
        } else {
            self.node_workspace_configs
                .insert(node_id.clone(), config.clone());
        }
        self.store_node_workspace_config(node_id, config, cx);
        cx.notify();
    }

    /// Writes `config` to `node_id`'s own workspace. A refusal reloads what the
    /// worker holds, so the dialog shows the value in effect.
    fn store_node_workspace_config(
        &self,
        node_id: String,
        config: WorkspaceConfig,
        cx: &mut Context<Self>,
    ) {
        let Some((name, connection, known)) = self.workspace_config_target(&node_id) else {
            return;
        };
        let config = outgoing(config);
        #[cfg(not(target_family = "wasm"))]
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    let workspace_id = match known {
                        Some(workspace_id) => workspace_id,
                        None => providers::resolve_workspace_id(&connection)?,
                    };
                    set_workspace_config(&connection, workspace_id, config)
                })
                .await;
            view.update(cx, |view, cx| {
                if let Err(error) = result {
                    view.record_backend_error(&format!("save settings on {name}"), error);
                    view.load_node_workspace_config(node_id, cx);
                }
            })
            .ok();
        })
        .detach();
        #[cfg(target_family = "wasm")]
        cx.spawn(async move |view, cx| {
            let result = async {
                let workspace_id = match known {
                    Some(workspace_id) => workspace_id,
                    None => providers::resolve_workspace_id_async(&connection).await?,
                };
                set_workspace_config_async(&connection, workspace_id, config).await
            }
            .await;
            view.update(cx, |view, cx| {
                if let Err(error) = result {
                    view.record_backend_error(&format!("save settings on {name}"), error);
                    view.load_node_workspace_config(node_id, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Fetches a non-home worker's own config into the cache the dialog reads.
    pub(crate) fn load_node_workspace_config(&mut self, node_id: String, cx: &mut Context<Self>) {
        if node_id == self.default_backend_node_id {
            return;
        }
        self.node_workspace_configs.remove(&node_id);
        let Some((name, connection, known)) = self.workspace_config_target(&node_id) else {
            return;
        };
        #[cfg(not(target_family = "wasm"))]
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    let workspace_id = match known {
                        Some(workspace_id) => workspace_id,
                        None => providers::resolve_workspace_id(&connection)?,
                    };
                    workspace_config(&connection, workspace_id)
                })
                .await;
            view.update(cx, |view, cx| {
                view.adopt_node_workspace_config(node_id, &name, result, cx)
            })
            .ok();
        })
        .detach();
        #[cfg(target_family = "wasm")]
        cx.spawn(async move |view, cx| {
            let result = async {
                let workspace_id = match known {
                    Some(workspace_id) => workspace_id,
                    None => providers::resolve_workspace_id_async(&connection).await?,
                };
                workspace_config_async(&connection, workspace_id).await
            }
            .await;
            view.update(cx, |view, cx| {
                view.adopt_node_workspace_config(node_id, &name, result, cx)
            })
            .ok();
        })
        .detach();
    }

    fn adopt_node_workspace_config(
        &mut self,
        node_id: String,
        name: &str,
        result: Result<WorkspaceConfig, LoomError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(config) => {
                self.node_workspace_configs.insert(node_id, config);
            }
            Err(error) => self.record_backend_error(&format!("read settings of {name}"), error),
        }
        cx.notify();
    }

    /// Scopes the settings dialog to `node_id` without changing the page: the
    /// worker's providers, GitHub access and own settings are loaded for it.
    pub(crate) fn select_settings_node(&mut self, node_id: String, cx: &mut Context<Self>) {
        if !self.node_backends.contains_key(&node_id) {
            return;
        }
        self.refresh_github_write_access(node_id.clone(), cx);
        self.refresh_github_repository_access(node_id.clone(), cx);
        self.load_provider_scope(node_id, cx);
        cx.notify();
    }
}
