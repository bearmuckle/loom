//! Cohesive sub-state structs extracted from [`LoomView`] to keep related UI
//! widget, fleet, and source-discovery fields grouped and default-initializable.

use super::*;

/// Replicated Fleet Mesh state last fetched from the connected worker.
#[derive(Default)]
pub(crate) struct FleetViewState {
    pub(crate) state: Option<loom_core::FleetState>,
    pub(crate) local_worker_id: Option<loom_core::WorkerId>,
    pub(crate) vault_summaries: Vec<loom_core::VaultSecretSummary>,
    pub(crate) devices: Vec<loom_core::DeviceRecord>,
    /// Most recently generated one-time worker join command (`install.sh ...`).
    pub(crate) join_command: Option<String>,
    /// Post-retirement secret rotation reminder banner.
    pub(crate) retire_notice: Option<String>,
}

/// One model-picker dropdown's GPUI widget state and choice mapping.
#[derive(Default)]
pub(crate) struct ModelSelectSlot {
    pub(crate) select: Option<Entity<ModelSelectState>>,
    pub(crate) subscription: Option<Subscription>,
    pub(crate) items: Vec<String>,
    pub(crate) value: Option<String>,
    pub(crate) choices: BTreeMap<String, ModelId>,
}

/// Active-session and default-model dropdown widget states.
#[derive(Default)]
pub(crate) struct ModelSelectWidgets {
    pub(crate) active: ModelSelectSlot,
    pub(crate) default: ModelSelectSlot,
}

/// Left-pane project list widget and last-synchronized snapshot metadata.
#[derive(Default)]
pub(crate) struct ProjectListWidgetState {
    pub(crate) state: Option<Entity<ListState<render::sidebar::ProjectListDelegate>>>,
    pub(crate) subscription: Option<Subscription>,
    pub(crate) view: Option<render::sidebar::ProjectListView>,
    pub(crate) active: Option<AgentSessionId>,
}

/// Source-dialog repository search and cloned-repository listing state.
#[derive(Default)]
pub(crate) struct SourceDiscoveryState {
    /// Repositories already cloned on the active worker node, shown in the
    /// source dialog without requiring a search.
    pub(crate) cloned_repositories: Vec<ClonedRepository>,
    pub(crate) cloned_repositories_loading: bool,
    /// Monotonic token that invalidates stale repository search responses.
    pub(crate) repository_search_generation: u64,
    /// The query text of the most recently issued search.
    pub(crate) repository_search_query: String,
    pub(crate) pending_source_path: Option<String>,
}

/// Modal dialogs, covering surfaces, and their transient text inputs.
#[derive(Default)]
pub(crate) struct DialogState {
    /// The one covering surface on screen, if any.
    pub(crate) covering_surface: Option<CoveringSurface>,
    pub(crate) rename: Option<RenameDialogState>,
    pub(crate) sub_project: Option<SubProjectDialogState>,
    pub(crate) migration: Option<migration::ProjectMigrationDialog>,
    pub(crate) project_delete: Option<ProjectDeleteDialogState>,
    pub(crate) archive_confirm: Option<(AgentSessionId, String)>,
    pub(crate) phone_pairing: Option<pairing::PhonePairing>,
    pub(crate) source: Option<SessionSourceDialog>,
    pub(crate) rename_input: Option<Entity<InputState>>,
    pub(crate) sub_project_input: Option<Entity<InputState>>,
    pub(crate) source_path_input: Option<Entity<InputState>>,
    pub(crate) repository_filter_input: Option<Entity<InputState>>,
}

/// Registered worker nodes, synthetic ID allocator, and active status polls.
#[derive(Default)]
pub(crate) struct WorkerNodesState {
    pub(crate) entries: Vec<WorkerNodeEntry>,
    pub(crate) next_id: u64,
    pub(crate) polls_scheduled: BTreeSet<u64>,
}

/// Reconnect state and offline prompt queue.
#[derive(Default)]
pub(crate) struct ConnectivityState {
    pub(crate) reconnecting: Option<Reconnecting>,
    pub(crate) offline_queue: offline::OfflineQueue,
    pub(crate) attempt_in_flight: bool,
    pub(crate) silent_reconnect_in_flight: bool,
    pub(crate) retry_generation: u64,
}

/// GitHub OAuth device-flow state and per-worker sign-in status.
pub(crate) struct GitHubAuthViewState {
    pub(crate) connected: bool,
    pub(crate) repository_connected: bool,
    pub(crate) write_access: bool,
    pub(crate) login: Option<GitHubLoginState>,
    pub(crate) login_kind: GitHubLoginKind,
    pub(crate) sign_in_available: bool,
    pub(crate) login_node_id: Option<String>,
}

impl Default for GitHubAuthViewState {
    fn default() -> Self {
        Self {
            connected: false,
            repository_connected: false,
            write_access: false,
            login: None,
            login_kind: GitHubLoginKind::Copilot,
            sign_in_available: false,
            login_node_id: None,
        }
    }
}
