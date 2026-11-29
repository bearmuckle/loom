//! Client-side projections of backend state.
//!
//! Everything here is derived from protocol responses and events; the backend
//! stays authoritative.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use gpui_kit::assets::IconName as AssetIconName;
use gpui_kit::component::diff::{DiffFile, DiffState};
use gpui_kit::{AppContext, Entity};
use loom_core::{
    AgentSessionId, AgentSessionSnapshot, AgentSessionState, EventSequence, PolicyEvaluation,
    SupervisorPresetId, SupervisorProposalId, Timestamp, ToolCallId, UsageSnapshot, WorkspaceId,
};
use loom_model::{ProviderSummary, ProviderUsageSummary, UsageLimits};
use loom_protocol::{
    ActivityDetail, AgentPlanProgress, AgentRunState, FieldProvenance, GitDiff,
    GitRepositoryStatus, QuestionStrategy, SessionFilesystemChange, SessionFilesystemFile,
    SupervisorAllowlistCatalog, SupervisorDecisionRecord, SupervisorOverview, SupervisorPolicy,
    SupervisorPolicyField, SupervisorPolicyMeta, SupervisorPolicyOverrides,
    SupervisorPolicyProvenance, SupervisorPreset, SupervisorProposalRecord,
    SupervisorProposalStatus, SupervisorScope, WorkspaceEvent, derive_supervisor_proposal_id,
};
use serde::{Deserialize, Serialize};

use crate::MAX_TIMELINE_OUTPUT;

/// The active pane in the right-hand inspector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InspectorTab {
    Changes,
    /// The active run: status, plan progress, token usage, and context budget.
    Run,
    /// The session roster, access, run credential, and repository access.
    People,
    /// Built-in supervisor decision log, overview on return, and open proposals.
    Supervisor,
}

impl InspectorTab {
    pub(crate) const ALL: [Self; 4] = [Self::Changes, Self::Run, Self::People, Self::Supervisor];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Changes => "Changes",
            Self::Run => "Run",
            Self::People => "People",
            Self::Supervisor => "Supervisor",
        }
    }

    pub(crate) fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|candidate| *candidate == self)
            .unwrap_or(0)
    }
}

/// Which scope the Supervisor settings page is editing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SupervisorScopeChoice {
    #[default]
    Workspace,
    Project,
}

/// Draft state while creating or editing a global supervisor preset.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SupervisorPresetEditorDraft {
    pub(crate) preset_id: Option<SupervisorPresetId>,
    pub(crate) expected_version: u64,
    pub(crate) builtin: bool,
    pub(crate) name: String,
    pub(crate) bundle: SupervisorPolicy,
}

/// One turn of human-to-supervisor conversation in bot mode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SupervisorChatEntry {
    pub(crate) user: String,
    pub(crate) reply: String,
    pub(crate) model_id: Option<String>,
    pub(crate) used_fallback: bool,
    pub(crate) fallback_reason: Option<String>,
}

/// Client-side projection of supervisor policy, presets, provenance, decisions,
/// open proposals, and bot-mode conversation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SupervisorState {
    pub(crate) scope_choice: SupervisorScopeChoice,
    pub(crate) scope: Option<SupervisorScope>,
    pub(crate) version: u64,
    pub(crate) stored: bool,
    pub(crate) policy: SupervisorPolicy,
    pub(crate) catalog: SupervisorAllowlistCatalog,
    pub(crate) applied_preset_id: Option<SupervisorPresetId>,
    pub(crate) applied_preset_name: Option<String>,
    pub(crate) applied_preset_version: Option<u64>,
    pub(crate) overrides: SupervisorPolicyOverrides,
    pub(crate) provenance: SupervisorPolicyProvenance,
    pub(crate) presets: Vec<SupervisorPreset>,
    pub(crate) loading_presets: bool,
    pub(crate) saving_preset: bool,
    pub(crate) preset_error: Option<String>,
    pub(crate) preset_editor: Option<SupervisorPresetEditorDraft>,
    pub(crate) preset_editor_revision: u64,
    pub(crate) chat_messages: Vec<SupervisorChatEntry>,
    pub(crate) sending_chat: bool,
    pub(crate) chat_error: Option<String>,
    pub(crate) decisions_workspace_id: Option<WorkspaceId>,
    pub(crate) decisions: Vec<SupervisorDecisionRecord>,
    pub(crate) proposals: Vec<SupervisorProposalRecord>,
    pub(crate) loading_policy: bool,
    pub(crate) saving_policy: bool,
    pub(crate) updating_allowlist: bool,
    pub(crate) updating_model_preferences: bool,
    pub(crate) loading_decisions: bool,
    pub(crate) resolving_proposal: Option<SupervisorProposalId>,
    pub(crate) error: Option<String>,
    pub(crate) allowlist_error: Option<String>,
    pub(crate) model_pref_error: Option<String>,
    pub(crate) overview_since: Option<Timestamp>,
    pub(crate) last_viewed_at: Option<Timestamp>,
}

impl Default for SupervisorState {
    fn default() -> Self {
        Self {
            scope_choice: SupervisorScopeChoice::default(),
            scope: None,
            version: 0,
            stored: false,
            policy: SupervisorPolicy::default(),
            catalog: SupervisorAllowlistCatalog::current(),
            applied_preset_id: None,
            applied_preset_name: None,
            applied_preset_version: None,
            overrides: SupervisorPolicyOverrides::default(),
            provenance: SupervisorPolicyProvenance::default(),
            presets: Vec::new(),
            loading_presets: false,
            saving_preset: false,
            preset_error: None,
            preset_editor: None,
            preset_editor_revision: 0,
            chat_messages: Vec::new(),
            sending_chat: false,
            chat_error: None,
            decisions_workspace_id: None,
            decisions: Vec::new(),
            proposals: Vec::new(),
            loading_policy: false,
            saving_policy: false,
            updating_allowlist: false,
            updating_model_preferences: false,
            loading_decisions: false,
            resolving_proposal: None,
            error: None,
            allowlist_error: None,
            model_pref_error: None,
            overview_since: None,
            last_viewed_at: None,
        }
    }
}

pub(crate) fn policy_cycle_question_strategy(policy: &mut SupervisorPolicy) {
    policy.afk.question_strategy = match policy.afk.question_strategy {
        QuestionStrategy::Escalate => QuestionStrategy::Simplest,
        QuestionStrategy::Simplest => QuestionStrategy::Escalate,
    };
}

pub(crate) fn policy_adjust_deny_after_secs(policy: &mut SupervisorPolicy, delta: i64) {
    let next = (policy.afk.deny_after_secs as i64 + delta).clamp(1, 3600);
    policy.afk.deny_after_secs = next as u64;
}

pub(crate) fn policy_adjust_hung_threshold_secs(policy: &mut SupervisorPolicy, delta: i64) {
    let next = (policy.hung_watch.threshold_secs as i64 + delta).clamp(10, 7200);
    policy.hung_watch.threshold_secs = next as u64;
}

pub(crate) fn policy_adjust_usage_warn_pct(policy: &mut SupervisorPolicy, delta: i16) {
    let next = (i16::from(policy.usage_guard.warn_at_pct) + delta).clamp(1, 100);
    policy.usage_guard.warn_at_pct = next as u8;
}

impl SupervisorState {
    /// Whether any policy load, full save, preset write, or fragment update is
    /// currently in flight for this supervisor view.
    pub(crate) fn policy_busy(&self) -> bool {
        self.loading_policy
            || self.saving_policy
            || self.updating_allowlist
            || self.updating_model_preferences
            || self.saving_preset
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn apply_policy(
        &mut self,
        scope: SupervisorScope,
        version: u64,
        stored: bool,
        policy: SupervisorPolicy,
        catalog: SupervisorAllowlistCatalog,
    ) {
        self.apply_policy_with_meta(
            scope,
            version,
            stored,
            policy,
            catalog,
            SupervisorPolicyMeta::default(),
        );
    }

    pub(crate) fn apply_policy_with_meta(
        &mut self,
        scope: SupervisorScope,
        version: u64,
        stored: bool,
        policy: SupervisorPolicy,
        catalog: SupervisorAllowlistCatalog,
        meta: SupervisorPolicyMeta,
    ) {
        self.scope = Some(scope);
        self.version = version;
        self.stored = stored;
        self.policy = policy;
        self.applied_preset_id = meta.applied_preset_id;
        self.applied_preset_name = meta.applied_preset_name;
        self.applied_preset_version = meta.applied_preset_version;
        self.overrides = meta.overrides;
        self.provenance = meta.provenance;
        if !catalog.builtin_read_only_tools.is_empty()
            || !catalog.builtin_read_only_commands.is_empty()
            || !catalog.forbidden_tools.is_empty()
            || !catalog.forbidden_commands.is_empty()
        {
            self.catalog = catalog;
        }
        self.loading_policy = false;
        self.saving_policy = false;
        self.updating_allowlist = false;
        self.updating_model_preferences = false;
        self.error = None;
    }

    /// Applies a server-side fragment merge response (allowlist or model
    /// preferences) without clobbering unsaved local edits to general policy
    /// fields (AFK toggles/thresholds, hung watch, usage guard, carry-on).
    ///
    /// Returns `true` if the response matched the currently loaded scope (so
    /// local general-policy edits and carry-on input were preserved), or
    /// `false` if the scope differed and a full [`Self::apply_policy_with_meta`]
    /// replace was performed instead.
    pub(crate) fn apply_merged_policy_fragments_with_meta(
        &mut self,
        scope: SupervisorScope,
        version: u64,
        stored: bool,
        policy: SupervisorPolicy,
        catalog: SupervisorAllowlistCatalog,
        meta: SupervisorPolicyMeta,
    ) -> bool {
        if self.scope != Some(scope) {
            self.apply_policy_with_meta(scope, version, stored, policy, catalog, meta);
            return false;
        }
        self.version = version;
        self.stored = stored;
        self.policy.afk.extra_read_only_tools = policy.afk.extra_read_only_tools;
        self.policy.afk.extra_read_only_commands = policy.afk.extra_read_only_commands;
        self.policy.model_preferences = policy.model_preferences;
        self.applied_preset_id = meta.applied_preset_id;
        self.applied_preset_name = meta.applied_preset_name;
        self.applied_preset_version = meta.applied_preset_version;
        self.overrides = meta.overrides;
        self.provenance = meta.provenance;
        if !catalog.builtin_read_only_tools.is_empty()
            || !catalog.builtin_read_only_commands.is_empty()
            || !catalog.forbidden_tools.is_empty()
            || !catalog.forbidden_commands.is_empty()
        {
            self.catalog = catalog;
        }
        self.loading_policy = false;
        self.saving_policy = false;
        self.updating_allowlist = false;
        self.updating_model_preferences = false;
        self.error = None;
        true
    }

    pub(crate) fn apply_presets(&mut self, presets: Vec<SupervisorPreset>) {
        self.presets = presets;
        self.loading_presets = false;
        self.preset_error = None;
    }

    pub(crate) fn apply_saved_preset(&mut self, saved: SupervisorPreset) {
        self.saving_preset = false;
        self.preset_error = None;
        if let Some(existing) = self.presets.iter_mut().find(|item| item.id == saved.id) {
            *existing = saved.clone();
        } else {
            self.presets.push(saved.clone());
        }
        if self.applied_preset_id == Some(saved.id) {
            self.applied_preset_name = Some(saved.name.clone());
            self.applied_preset_version = Some(saved.version);
        }
        self.preset_editor = None;
        self.preset_editor_revision = self.preset_editor_revision.saturating_add(1);
    }

    pub(crate) fn apply_deleted_preset(&mut self, preset_id: SupervisorPresetId) {
        self.saving_preset = false;
        self.preset_error = None;
        self.presets.retain(|item| item.id != preset_id);
        if self
            .preset_editor
            .as_ref()
            .is_some_and(|draft| draft.preset_id == Some(preset_id))
        {
            self.preset_editor = None;
            self.preset_editor_revision = self.preset_editor_revision.saturating_add(1);
        }
    }

    pub(crate) fn field_provenance(&self, field: &SupervisorPolicyField) -> FieldProvenance {
        if self.applied_preset_id.is_none() {
            return FieldProvenance::Local;
        }
        match field {
            SupervisorPolicyField::Instructions => self.provenance.instructions,
            SupervisorPolicyField::AfkEnabled => self.provenance.afk.enabled,
            SupervisorPolicyField::AfkReadOnlyAutoApprove => {
                self.provenance.afk.read_only_auto_approve
            }
            SupervisorPolicyField::AfkQuestionStrategy => self.provenance.afk.question_strategy,
            SupervisorPolicyField::AfkDenyAfterSecs => self.provenance.afk.deny_after_secs,
            SupervisorPolicyField::AfkCarryOnMessage => self.provenance.afk.carry_on_message,
            SupervisorPolicyField::AfkExtraReadOnlyTools => {
                self.provenance.afk.extra_read_only_tools
            }
            SupervisorPolicyField::AfkExtraReadOnlyCommands => {
                self.provenance.afk.extra_read_only_commands
            }
            SupervisorPolicyField::HungWatchEnabled => self.provenance.hung_watch.enabled,
            SupervisorPolicyField::HungWatchThresholdSecs => {
                self.provenance.hung_watch.threshold_secs
            }
            SupervisorPolicyField::UsageGuardEnabled => self.provenance.usage_guard.enabled,
            SupervisorPolicyField::UsageGuardWarnAtPct => self.provenance.usage_guard.warn_at_pct,
            SupervisorPolicyField::ModelPreference(Some(kind)) => self
                .provenance
                .model_preferences
                .get(kind)
                .copied()
                .unwrap_or(FieldProvenance::Preset),
            SupervisorPolicyField::ModelPreference(None) => {
                if self
                    .provenance
                    .model_preferences
                    .values()
                    .any(|prov| *prov == FieldProvenance::Override)
                {
                    FieldProvenance::Override
                } else {
                    FieldProvenance::Preset
                }
            }
        }
    }

    pub(crate) fn apply_decisions(
        &mut self,
        decisions: Vec<SupervisorDecisionRecord>,
        proposals: Vec<SupervisorProposalRecord>,
    ) {
        self.decisions = decisions;
        self.proposals = proposals;
        self.loading_decisions = false;
        self.error = None;
    }

    pub(crate) fn apply_decisions_for(
        &mut self,
        workspace_id: WorkspaceId,
        since: Option<Timestamp>,
        decisions: Vec<SupervisorDecisionRecord>,
        proposals: Vec<SupervisorProposalRecord>,
        viewed_at: Timestamp,
    ) {
        self.decisions_workspace_id = Some(workspace_id);
        self.overview_since = since;
        self.apply_decisions(decisions, proposals);
        self.last_viewed_at = Some(viewed_at);
    }

    pub(crate) fn reset_for_workspace_switch(&mut self) {
        self.decisions_workspace_id = None;
        self.decisions.clear();
        self.proposals.clear();
        self.overview_since = None;
        self.last_viewed_at = None;
        self.error = None;
        self.chat_messages.clear();
        self.chat_error = None;
        self.sending_chat = false;
    }

    pub(crate) fn apply_workspace_event(&mut self, event: &WorkspaceEvent) -> bool {
        match event {
            WorkspaceEvent::SupervisorDecision { decision } => {
                if self
                    .decisions_workspace_id
                    .is_some_and(|workspace_id| workspace_id != decision.workspace_id)
                {
                    return false;
                }
                if let Some(existing) = self
                    .decisions
                    .iter_mut()
                    .find(|entry| entry.id == decision.id)
                {
                    *existing = (**decision).clone();
                } else {
                    self.decisions.push((**decision).clone());
                }
                if decision.action.is_proposal() {
                    let proposal_id = derive_supervisor_proposal_id(decision.id);
                    if !self
                        .proposals
                        .iter()
                        .any(|proposal| proposal.id == proposal_id)
                    {
                        self.proposals.push(SupervisorProposalRecord {
                            id: proposal_id,
                            decision_id: decision.id,
                            scope: decision.scope,
                            workspace_id: decision.workspace_id,
                            session_id: decision.session_id,
                            action: decision.action.clone(),
                            status: SupervisorProposalStatus::Pending,
                            created_at: decision.created_at,
                            resolved_at: None,
                            resolution_outcome: None,
                        });
                    }
                }
                true
            }
            WorkspaceEvent::SupervisorProposalResolved { resolution } => {
                if let Some(existing) = self
                    .proposals
                    .iter_mut()
                    .find(|proposal| proposal.id == resolution.proposal_id)
                {
                    existing.status = if resolution.accepted {
                        SupervisorProposalStatus::Accepted
                    } else {
                        SupervisorProposalStatus::Rejected
                    };
                    existing.resolved_at = Some(resolution.resolved_at);
                    existing.resolution_outcome = resolution.outcome.clone();
                }
                true
            }
            WorkspaceEvent::Renamed { .. }
            | WorkspaceEvent::ConfigChanged { .. }
            | WorkspaceEvent::SupervisorPresetChanged { .. }
            | WorkspaceEvent::SupervisorEffectivePolicyChanged { .. } => false,
        }
    }

    pub(crate) fn apply_proposal_resolved(&mut self, updated: SupervisorProposalRecord) {
        self.resolving_proposal = None;
        self.error = None;
        if let Some(existing) = self
            .proposals
            .iter_mut()
            .find(|proposal| proposal.id == updated.id)
        {
            *existing = updated;
        } else {
            self.proposals.push(updated);
        }
    }

    pub(crate) fn open_proposals(&self) -> Vec<&SupervisorProposalRecord> {
        self.proposals
            .iter()
            .filter(|proposal| proposal.status == SupervisorProposalStatus::Pending)
            .collect()
    }

    pub(crate) fn overview(&self) -> SupervisorOverview {
        SupervisorOverview::from_records(&self.decisions, &self.proposals)
    }

    pub(crate) fn toggle_afk(&mut self) {
        self.policy.afk.enabled = !self.policy.afk.enabled;
    }

    pub(crate) fn toggle_read_only_auto_approve(&mut self) {
        self.policy.afk.read_only_auto_approve = !self.policy.afk.read_only_auto_approve;
    }

    pub(crate) fn cycle_question_strategy(&mut self) {
        policy_cycle_question_strategy(&mut self.policy);
    }

    pub(crate) fn adjust_deny_after_secs(&mut self, delta: i64) {
        policy_adjust_deny_after_secs(&mut self.policy, delta);
    }

    pub(crate) fn toggle_hung_watch(&mut self) {
        self.policy.hung_watch.enabled = !self.policy.hung_watch.enabled;
    }

    pub(crate) fn adjust_hung_threshold_secs(&mut self, delta: i64) {
        policy_adjust_hung_threshold_secs(&mut self.policy, delta);
    }

    pub(crate) fn toggle_usage_guard(&mut self) {
        self.policy.usage_guard.enabled = !self.policy.usage_guard.enabled;
    }

    pub(crate) fn adjust_usage_warn_pct(&mut self, delta: i16) {
        policy_adjust_usage_warn_pct(&mut self.policy, delta);
    }
}

/// Token and cost accounting surfaced by the Run tab. Session and run figures
/// are kept separately because only one may be current.
#[derive(Clone, Debug, Default)]
pub(crate) struct UsageState {
    pub(crate) session: Option<UsageSnapshot>,
    pub(crate) run: Option<UsageSnapshot>,
    pub(crate) session_provider: Option<ProviderUsageSummary>,
    pub(crate) run_provider: Option<ProviderUsageSummary>,
    /// The account plan limits a provider last reported. They belong to the
    /// account, not the session, so switching sessions keeps them.
    pub(crate) limits: Option<UsageLimits>,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
}

impl UsageState {
    /// The snapshot to show for the active run, falling back to the session.
    pub(crate) fn total(&self) -> Option<&UsageSnapshot> {
        self.run.as_ref().or(self.session.as_ref())
    }

    pub(crate) fn provider(&self) -> Option<&ProviderUsageSummary> {
        self.run_provider
            .as_ref()
            .or(self.session_provider.as_ref())
    }

    /// Shows the newest limits a backend kept for its providers, so the card
    /// has figures before the next run. Limits reported live since then are
    /// newer and stay.
    pub(crate) fn adopt_stored_limits(&mut self, providers: &[ProviderSummary]) {
        let Some(stored) = providers
            .iter()
            .filter_map(|provider| provider.usage_limits.as_ref())
            .max_by_key(|limits| limits.reported_at)
        else {
            return;
        };
        if self
            .limits
            .as_ref()
            .is_none_or(|current| current.reported_at < stored.reported_at)
        {
            self.limits = Some(stored.clone());
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub(crate) const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

/// How much agent activity the transcript shows.
///
/// The level is a display preference, not a provider setting: it never changes
/// what is sent to a provider. It does decide what the client asks the backend
/// to send, through [`Self::activity_detail`], so a level that renders less does
/// not download what it would not show. `Medium` is today's transcript, so the
/// default keeps the existing reading experience.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum OutputDetail {
    /// Only the agent's replies: no reasoning and no tool activity.
    Low,
    /// Tool activity collapsed behind one usage summary line.
    #[default]
    Medium,
    /// Reasoning and tool activity disclosed without a click.
    High,
}

impl OutputDetail {
    pub(crate) const ALL: [Self; 3] = [Self::Low, Self::Medium, Self::High];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
        }
    }

    /// The one-sentence summary of the level shown in the settings row.
    pub(crate) const fn description(self) -> &'static str {
        match self {
            Self::Low => "Only the agent's replies, without reasoning or tool activity",
            Self::Medium => "Tool activity collapsed behind one summary line",
            Self::High => "Reasoning and tool activity expanded without a click",
        }
    }

    /// Whether the level shows the agent's work at all: its reasoning and its
    /// tool activity. A run blocked on the user is shown at every level, because
    /// its approval and input controls have to stay reachable.
    pub(crate) const fn shows_activity(self) -> bool {
        matches!(self, Self::Medium | Self::High)
    }

    /// Whether the level opens disclosures that the user would otherwise open
    /// by clicking. It is a display default, not a lock: clicking a disclosure
    /// still records a preference.
    pub(crate) const fn expands_activity(self) -> bool {
        matches!(self, Self::High)
    }

    /// The activity content this level needs a read to carry.
    ///
    /// `Low` renders only the agent's replies, so it asks for `Replies`;
    /// `Medium` and `High` render the same tool activity and differ only in how
    /// much of it is open, so both ask for the same detail. Reasoning is part of
    /// what `High` renders, so it is only fetched while the user shows it.
    pub(crate) const fn activity_detail(self, show_reasoning: bool) -> ActivityDetail {
        match self {
            Self::Low => ActivityDetail::Replies,
            Self::Medium | Self::High if show_reasoning => ActivityDetail::Full,
            Self::Medium | Self::High => ActivityDetail::Activity,
        }
    }
}

/// Which inspector tabs hold content the user has not looked at yet.
///
/// The pane toggle shows a dot while either marker is set; each tab shows its
/// own indicator until that tab is viewed. The two markers track different
/// kinds of content:
///
/// * Plan is a live view fed by agent events and shown on the Run tab, so
///   viewing that tab counts as viewing everything that has arrived.
/// * Changes is a fetched snapshot. A fetch is only new content when it differs
///   from the snapshot the user last looked at, and a change event newer than
///   the fetched snapshot stays unviewed until the user refreshes the tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct UnreadState {
    pub(crate) changes: bool,
    pub(crate) plan: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ReviewState {
    pub(crate) open: bool,
    pub(crate) tab: InspectorTab,
    pub(crate) unread: UnreadState,
    /// Normalised content key of the review snapshot the user last looked at.
    ///
    /// It is what lets a fetched payload be compared with the content the user
    /// has already seen, so an unchanged refresh does not mark the tab again.
    changes_seen_key: Option<String>,
    pub(crate) changes: Vec<SessionFilesystemChange>,
    pub(crate) vcs: Option<GitRepositoryStatus>,
    pub(crate) repositories_loaded: bool,
    pub(crate) selected_file: Option<SessionFilesystemFile>,
    pub(crate) selected_path: Option<String>,
    pub(crate) selected_staged: bool,
    pub(crate) selection_revision: u64,
    pub(crate) selected_diff: Option<GitDiff>,
    /// The `gpui-kit` diff surface for [`Self::selected_diff`].
    ///
    /// It is rebuilt for every selection so a surface can never outlive the
    /// payload it was built from. `None` means the payload has nothing the
    /// surface can show: no retained hunks, or a patch the parser rejected. The
    /// pane keeps its own copy for those cases.
    pub(crate) diff_view: Option<Entity<DiffState>>,
    pub(crate) diff_error: Option<String>,
    pub(crate) loading_diff: bool,
    /// Whether diff and file previews soft-wrap instead of scrolling sideways.
    pub(crate) wrap_lines: bool,
    pub(crate) usage: UsageState,
}
impl ReviewState {
    /// Shows `diff` in the diff surface, replacing any previous selection.
    ///
    /// The patch the backend rendered is what the surface displays: it is
    /// already bounded to whole hunks, so it parses as sent and needs no
    /// rebuilding on this side.
    pub(crate) fn show_diff(&mut self, diff: GitDiff, cx: &mut impl AppContext) {
        let files = match DiffFile::parse(&diff.patch) {
            Ok(files) => files,
            Err(error) => {
                // The backend bounds a patch to whole hunks, so a patch that
                // does not parse is a defect to record, not something to put in
                // front of the reviewer.
                log::warn!("could not parse the rendered review patch: {error}");
                Vec::new()
            }
        };
        self.diff_view = (!files.is_empty()).then(|| cx.new(|cx| DiffState::new(files, cx)));
        self.selected_diff = Some(diff);
        self.loading_diff = false;
        self.diff_error = None;
    }

    /// Clears the selected diff and the surface showing it.
    pub(crate) fn clear_diff(&mut self) {
        self.selected_diff = None;
        self.diff_view = None;
    }

    /// Whether the given tab is currently displayed in an open pane.
    fn is_viewing(&self, tab: InspectorTab) -> bool {
        self.open && self.tab == tab
    }

    /// The normalised content key of the fetched review snapshot.
    ///
    /// The key covers only what the Changes tab renders: the fetched changes
    /// and, when present, the VCS status. `GitRepositoryStatus::captured_at` is
    /// deliberately excluded because it changes on every fetch, so including it
    /// would make an unchanged refresh look like new content. Fields within one
    /// record are separated by a unit separator so a path cannot fabricate
    /// another field. A `String` builder is used instead of a `DefaultHasher`
    /// because the key is deterministic, cannot collide, and reads directly in
    /// test failures.
    fn changes_content_key(&self) -> String {
        if self.changes.is_empty() && self.vcs.is_none() {
            return String::new();
        }
        let mut key = String::new();
        for change in &self.changes {
            let _ = writeln!(
                key,
                "change\u{1f}{}\u{1f}{:?}\u{1f}{:?}\u{1f}{}",
                change.path,
                change.kind,
                change.revision,
                change.sequence.value()
            );
        }
        if let Some(vcs) = &self.vcs {
            let _ = writeln!(
                key,
                "vcs\u{1f}{}\u{1f}{:?}\u{1f}{:?}\u{1f}{}\u{1f}{:?}",
                vcs.root, vcs.branch, vcs.head, vcs.clean, vcs.conflicts
            );
            for file in &vcs.files {
                let _ = writeln!(
                    key,
                    "vcs-file\u{1f}{}\u{1f}{:?}\u{1f}{:?}\u{1f}{:?}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
                    file.path,
                    file.original_path,
                    file.index,
                    file.worktree,
                    file.conflicted,
                    file.index_additions,
                    file.index_deletions,
                    file.worktree_additions,
                    file.worktree_deletions
                );
            }
        }
        key
    }

    /// Applies the fetched Changes snapshot to the unread marker.
    ///
    /// The Changes tab renders a fetched snapshot instead of a live view, so
    /// its marker tracks content rather than a viewing gate: viewing the tab
    /// records the snapshot the user is looking at, an empty snapshot clears a
    /// stale marker, and only content that differs from the recorded snapshot
    /// marks the tab. A `SessionFilesystemChanged` event uses
    /// [`Self::mark_changes_unread_from_event`] instead, because the rendered
    /// list is a snapshot that the event may be newer than.
    pub(crate) fn mark_changes_unread(&mut self) {
        let key = self.changes_content_key();
        if self.is_viewing(InspectorTab::Changes) {
            self.changes_seen_key = Some(key);
            self.unread.changes = false;
            return;
        }
        if key.is_empty() {
            self.unread.changes = false;
            return;
        }
        if self.changes_seen_key.as_deref() != Some(key.as_str()) {
            self.unread.changes = true;
        }
    }

    /// Whether a change event reports content newer than the fetched snapshot.
    ///
    /// With nothing fetched the snapshot is empty, so any event is newer.
    pub(crate) fn changes_newer_than_snapshot(&self, sequence: EventSequence) -> bool {
        match self.changes.iter().map(|change| change.sequence).max() {
            Some(newest) => sequence > newest,
            None => true,
        }
    }

    /// Marks the Changes tab for a change event newer than the snapshot.
    ///
    /// The event path intentionally skips the `is_viewing` gate used for
    /// fetched payloads: the tab is showing a snapshot, so a change the
    /// snapshot does not contain is unviewed even while the tab is displayed.
    pub(crate) fn mark_changes_unread_from_event(&mut self) {
        self.unread.changes = true;
    }

    /// Forgets the fetched Changes snapshot, e.g. when the session changes.
    ///
    /// Another session's content must not be treated as already viewed, so the
    /// recorded key is dropped along with the marker.
    pub(crate) fn reset_changes_unread(&mut self) {
        self.unread.changes = false;
        self.changes_seen_key = None;
    }

    /// Marks the Run tab unread unless it is already being viewed.
    pub(crate) fn mark_plan_unread(&mut self) {
        if !self.is_viewing(InspectorTab::Run) {
            self.unread.plan = true;
        }
    }

    /// Clears the unread marker for a tab that is now being viewed.
    ///
    /// Viewing the Changes tab also records the snapshot it is showing, so the
    /// same content does not mark the tab again.
    pub(crate) fn clear_unread(&mut self, tab: InspectorTab) {
        match tab {
            InspectorTab::Changes => {
                self.unread.changes = false;
                self.changes_seen_key = Some(self.changes_content_key());
            }
            InspectorTab::Run => self.unread.plan = false,
            InspectorTab::People | InspectorTab::Supervisor => {}
        }
    }

    /// Whether any inspector tab has unviewed content, for the pane toggle dot.
    pub(crate) fn has_unread(&self) -> bool {
        self.unread.changes || self.unread.plan
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RenameDialogState {
    pub(crate) session: AgentSessionSnapshot,
    pub(crate) input: String,
    pub(crate) is_project: bool,
}

/// The sub project being branched out of the project on screen.
///
/// A sub project inherits the parent project's sources and model and is a
/// project of its own once created, so the dialog has one field: the name of
/// the branch.
#[derive(Clone, Debug)]
pub(crate) struct SubProjectDialogState {
    /// The root session of the project the branch is created from.
    pub(crate) parent_session_id: AgentSessionId,
    /// The parent project's name, so the dialog says what it branches from.
    pub(crate) parent_name: String,
}

/// The confirmation a project deletion goes through before it is submitted.
///
/// A project deletion cascades to every session in the tree, so it is never
/// submitted from the row that opens this: the dialog holds everything the
/// request needs and keeps the backend's refusal for a retry.
#[derive(Clone, Debug)]
pub(crate) struct ProjectDeleteDialogState {
    /// The project root the deletion targets.
    pub(crate) session_id: AgentSessionId,
    /// The name the dialog and the request are about.
    pub(crate) name: String,
    /// How many sessions the deletion removes, the root included.
    pub(crate) session_count: usize,
    /// The worker that owns the tree, so the request goes to its owner.
    pub(crate) node_id: String,
    /// Whether the deletion may discard a worktree with changes or a lock.
    pub(crate) force: bool,
    /// A request in flight, which disables both actions.
    pub(crate) in_flight: bool,
    /// The last refusal and the backend's reason, which keeps the dialog open.
    pub(crate) refusal: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum GitHubLoginState {
    Starting,
    Awaiting {
        verification_uri: String,
        user_code: String,
        expires_in: u64,
    },
    Success,
    Error(String),
}

/// Which GitHub device-login flow is acquiring what.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GitHubLoginKind {
    /// Copilot model access, obtained from the Copilot app.
    Copilot,
    /// Repository access for clone, push, and pull requests, obtained from the
    /// GitHub CLI OAuth app.
    Repository,
    /// This client's own identity on the connected worker: the person is bound
    /// to the connection instead of a credential being stored.
    Identity,
}

impl GitHubLoginKind {
    /// The error shown when the worker connection is not secure enough to send
    /// a GitHub token over it.
    pub(crate) fn secure_connection_message(self) -> &'static str {
        match self {
            Self::Copilot => {
                "GitHub Copilot sign-in requires a secure worker connection (wss:// or loopback ws://)."
            }
            Self::Repository => {
                "GitHub repository sign-in requires a secure worker connection (wss:// or loopback ws://)."
            }
            Self::Identity => {
                "Signing in requires a secure worker connection (wss:// or loopback ws://)."
            }
        }
    }

    /// The pane heading for this kind of flow.
    pub(crate) fn pane_title(self) -> &'static str {
        match self {
            Self::Copilot => "Sign in to GitHub Copilot",
            Self::Repository => "Authorize GitHub repository access",
            Self::Identity => "Sign in to this worker",
        }
    }

    /// The one-line intro under the pane heading: what this flow acquires, and
    /// what it deliberately does not.
    pub(crate) fn intro(self) -> &'static str {
        match self {
            Self::Copilot => {
                "Lets this worker use GitHub Copilot as a model provider. It does not sign you \
                 in to the worker."
            }
            Self::Repository => {
                "Lets this worker clone, push, and open pull requests. It does not sign you \
                 in to the worker."
            }
            Self::Identity => {
                "Signs you in to this worker on this device, so a reload signs you in again. Signing \
                 out forgets the sign-in. It grants no repository or model access."
            }
        }
    }

    /// The line the pane shows once this flow completes.
    pub(crate) fn success_message(self) -> &'static str {
        match self {
            Self::Copilot => {
                "GitHub Copilot is connected. This worker can use it as a model provider."
            }
            Self::Repository => {
                "Repository access is authorized. Cloning, pushing, and pull requests are \
                 available."
            }
            Self::Identity => "You are signed in to this worker on this device.",
        }
    }
}

impl Default for ReviewState {
    fn default() -> Self {
        Self {
            open: false,
            tab: InspectorTab::Changes,
            unread: UnreadState::default(),
            changes_seen_key: None,
            changes: Vec::new(),
            vcs: None,
            repositories_loaded: false,
            selected_file: None,
            selected_path: None,
            selected_staged: false,
            selection_revision: 0,
            selected_diff: None,
            diff_view: None,
            diff_error: None,
            loading_diff: false,
            wrap_lines: false,
            usage: UsageState::default(),
        }
    }
}

/// Client-side transcript model. The backend's run/activity state is projected
/// into a conversation: each assistant response is a turn made of ordered
/// parts, and each tool call is exactly one part rather than a lifecycle of
/// separate rows.
#[derive(Clone, Debug)]
pub(crate) enum TimelineItem {
    User(String),
    Assistant(AssistantTurn),
    System(SystemNote),
    /// An attributed entry that is not a message to the agent: peer chat, a
    /// run control action, or an access change. Agent-directed messages stay
    /// `User` rows and are attributed through the collaboration state.
    Collaboration(Box<loom_core::CollaborationEntry>),
}

/// Live progress for the active run's plan.
///
/// A plan is run-scoped status rather than a conversation message, so it is
/// kept out of the timeline and rendered in the inspector's Run tab.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PlanState {
    pub(crate) steps: Vec<String>,
    pub(crate) completed: BTreeSet<u32>,
    pub(crate) active: Option<u32>,
}

impl PlanState {
    pub(crate) fn new(steps: Vec<String>) -> Self {
        Self {
            steps,
            completed: BTreeSet::new(),
            active: None,
        }
    }

    /// Rebuilds plan progress sent by the backend, which derives it from the
    /// run's persisted step events. Returns `None` when the run has no plan.
    pub(crate) fn from_projection(
        steps: Vec<String>,
        progress: &AgentPlanProgress,
    ) -> Option<Self> {
        if steps.is_empty() {
            return None;
        }
        Some(Self {
            steps,
            completed: progress.completed.iter().copied().collect(),
            active: progress.active,
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub(crate) fn total(&self) -> usize {
        self.steps.len()
    }

    pub(crate) fn done_count(&self) -> usize {
        let total = self.steps.len();
        self.completed
            .iter()
            .filter(|index| usize::try_from(**index).is_ok_and(|index| index < total))
            .count()
    }

    pub(crate) fn status(&self, index: u32) -> PlanStepStatus {
        if self.completed.contains(&index) {
            PlanStepStatus::Done
        } else if self.active == Some(index) {
            PlanStepStatus::Active
        } else {
            PlanStepStatus::Pending
        }
    }

    pub(crate) fn active_step(&self) -> Option<&str> {
        self.active
            .and_then(|index| self.steps.get(index as usize))
            .map(String::as_str)
    }

    /// The completed fraction in `0.0..=1.0`, used by the progress bars.
    pub(crate) fn fraction(&self) -> f32 {
        if self.steps.is_empty() {
            0.0
        } else {
            self.done_count() as f32 / self.steps.len() as f32
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PlanStepStatus {
    Done,
    Active,
    Pending,
}

impl PlanStepStatus {
    /// The icon shown beside a plan step for its status.
    ///
    /// Status is drawn with icons rather than Unicode glyphs because the
    /// browser build's text system cannot fall back to a font that covers
    /// geometric marks, so `○`/`▶`/`✓` would render blank in wasm.
    pub(crate) fn icon(self) -> AssetIconName {
        match self {
            Self::Done => AssetIconName::Check,
            Self::Active => AssetIconName::Play,
            Self::Pending => AssetIconName::Circle,
        }
    }
}

/// One assistant response, rendered as an ordered list of parts. A response is
/// usually text followed by one or more tool calls; the next response begins
/// once the tool results return.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct AssistantTurn {
    pub(crate) parts: Vec<AssistantPart>,
    pub(crate) streaming: bool,
}

impl AssistantTurn {
    pub(crate) fn text(text: impl Into<String>) -> Self {
        Self {
            parts: vec![AssistantPart::Text(text.into())],
            streaming: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AssistantPart {
    Reasoning(String),
    Text(String),
    Tool(Box<ToolPart>),
    Evidence(Vec<EvidenceText>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EvidenceText {
    pub(crate) label: String,
    pub(crate) uri: String,
}

/// A single tool invocation presented as one collapsible block.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToolPart {
    pub(crate) id: ToolCallId,
    pub(crate) name: String,
    pub(crate) title: String,
    pub(crate) status: ToolPartStatus,
    pub(crate) detail: Option<String>,
    pub(crate) output: Option<String>,
    pub(crate) elapsed_ms: Option<u64>,
    pub(crate) approval_pending: bool,
    /// The workspace policy's decision for this call, when the event stream
    /// carried one.
    ///
    /// A denial is reported from the decision rather than inferred from the
    /// failed result the backend journals for the same call, so a policy
    /// refusal stays distinct from an operational failure and keeps the action
    /// kind it was evaluated under.
    pub(crate) policy: Option<PolicyEvaluation>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ToolPartStatus {
    Queued,
    Running,
    AwaitingApproval,
    AwaitingInput,
    Completed,
    Failed,
    /// The workspace policy denied the call. It is a decision rather than a
    /// failure, so it is labelled, coloured and counted separately.
    Denied,
    Cancelled,
}

impl ToolPartStatus {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::AwaitingApproval => "approval required",
            Self::AwaitingInput => "waiting for input",
            Self::Completed => "done",
            Self::Failed => "failed",
            Self::Denied => "denied by policy",
            Self::Cancelled => "cancelled",
        }
    }
}

/// The tool that asks the user a question, and therefore renders as a question
/// instead of as tool activity.
pub(crate) const ASK_USER_TOOL: &str = "ask_user";

/// The read-only decision tool, which is backed by Jev. Its calls are marked with
/// the model's name so a decide call is never mistaken for ordinary tool work.
pub(crate) const DECIDE_TOOL: &str = "decide";

/// How many choices a question keeps. A model that offers more would flood the
/// question, so the surplus is dropped.
pub(crate) const MAX_QUESTION_CHOICES: usize = 6;

/// The longest choice a question keeps. A choice is the answer text one click
/// sends, so a choice over this bound is dropped rather than truncated: a
/// shortened choice would send a different answer than the one asked about.
pub(crate) const MAX_QUESTION_CHOICE_BYTES: usize = 200;

/// The clarification question an `ask_user` call asks.
///
/// The question comes from the call's own arguments, so the transcript renders
/// it from the call that asked it rather than from a second copy in a note. It
/// therefore reads the same when it arrives, after a reload, and in history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AgentQuestion {
    pub(crate) prompt: String,
    /// The answers one click can send, in the order the call offered them.
    pub(crate) choices: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SystemTone {
    Neutral,
    Error,
}

/// A non-conversational note: status or an error.
#[derive(Clone, Debug)]
pub(crate) struct SystemNote {
    pub(crate) tone: SystemTone,
    pub(crate) heading: Option<String>,
    pub(crate) text: String,
    /// The raw code and message, shown only behind the note's details
    /// affordance. A connectivity failure is described in plain language in
    /// `text`, and this keeps the internal detail one disclosure away instead
    /// of in the headline.
    pub(crate) details: Option<String>,
    /// Progress copy for work the client is doing about the note, such as the
    /// attempt indicator of the reconnecting state.
    pub(crate) progress: Option<String>,
    /// Whether a real retry control is attached to this note. A note that only
    /// promises a retry in a sentence is the bug this replaces, so the flag is
    /// set by whoever can also offer the control.
    pub(crate) retryable: bool,
}

impl SystemNote {
    pub(crate) fn status(text: impl Into<String>) -> Self {
        Self {
            tone: SystemTone::Neutral,
            heading: None,
            text: text.into(),
            details: None,
            progress: None,
            retryable: false,
        }
    }
}

/// Appends streamed assistant text. The model's tool-using cycles belong to one
/// agent response, so text after a tool call continues the same turn; only a
/// different timeline item (a user message, plan, or system note) starts a new
/// one.
pub(crate) fn push_assistant_text(timeline: &mut Vec<TimelineItem>, text: &str) {
    if text.is_empty() {
        return;
    }
    let starts_new_turn = !matches!(
        timeline.last(),
        Some(TimelineItem::Assistant(turn))
            if matches!(
                turn.parts.last(),
                None | Some(AssistantPart::Text(_))
                    | Some(AssistantPart::Reasoning(_))
                    | Some(AssistantPart::Tool(_))
            )
    );
    if starts_new_turn {
        timeline.push(TimelineItem::Assistant(AssistantTurn::default()));
    }
    let Some(TimelineItem::Assistant(turn)) = timeline.last_mut() else {
        return;
    };
    turn.streaming = true;
    match turn.parts.last_mut() {
        Some(AssistantPart::Text(existing)) => existing.push_str(text),
        _ => turn.parts.push(AssistantPart::Text(text.to_owned())),
    }
}

/// Appends streamed reasoning text to the active assistant turn. Reasoning is
/// presentation-only and never becomes part of the provider transcript.
pub(crate) fn push_assistant_reasoning(timeline: &mut Vec<TimelineItem>, text: &str) {
    if text.is_empty() {
        return;
    }
    let starts_new_turn = !matches!(
        timeline.last(),
        Some(TimelineItem::Assistant(turn))
            if matches!(
                turn.parts.last(),
                None | Some(AssistantPart::Text(_))
                    | Some(AssistantPart::Reasoning(_))
                    | Some(AssistantPart::Tool(_))
            )
    );
    if starts_new_turn {
        timeline.push(TimelineItem::Assistant(AssistantTurn::default()));
    }
    let Some(TimelineItem::Assistant(turn)) = timeline.last_mut() else {
        return;
    };
    turn.streaming = true;
    match turn.parts.last_mut() {
        Some(AssistantPart::Reasoning(existing)) => existing.push_str(text),
        _ => turn.parts.push(AssistantPart::Reasoning(text.to_owned())),
    }
}

pub(crate) fn finish_assistant_turn(timeline: &mut [TimelineItem]) {
    if let Some(TimelineItem::Assistant(turn)) = timeline.last_mut() {
        turn.streaming = false;
    }
}

pub(crate) fn push_assistant_evidence(
    timeline: &mut Vec<TimelineItem>,
    evidence: Vec<EvidenceText>,
) {
    if evidence.is_empty() {
        return;
    }
    if !matches!(timeline.last(), Some(TimelineItem::Assistant(_))) {
        timeline.push(TimelineItem::Assistant(AssistantTurn::default()));
    }
    if let Some(TimelineItem::Assistant(turn)) = timeline.last_mut() {
        turn.streaming = false;
        turn.parts.push(AssistantPart::Evidence(evidence));
    }
}

/// Inserts or updates a tool part, keyed by tool call ID. Updates find the
/// existing block wherever it landed so late results stay in place.
pub(crate) fn upsert_tool_part(timeline: &mut Vec<TimelineItem>, part: ToolPart) {
    for item in timeline.iter_mut().rev() {
        if let TimelineItem::Assistant(turn) = item
            && let Some(AssistantPart::Tool(existing)) = turn.parts.iter_mut().find(
                |candidate| matches!(candidate, AssistantPart::Tool(tool) if tool.id == part.id),
            )
        {
            merge_tool_part(existing, part);
            turn.streaming = false;
            return;
        }
    }
    if !matches!(timeline.last(), Some(TimelineItem::Assistant(_))) {
        timeline.push(TimelineItem::Assistant(AssistantTurn::default()));
    }
    if let Some(TimelineItem::Assistant(turn)) = timeline.last_mut() {
        turn.streaming = false;
        turn.parts.push(AssistantPart::Tool(Box::new(part)));
    }
}

/// The status of the tool block for `id`, when one is already present.
pub(crate) fn tool_part_status(
    timeline: &[TimelineItem],
    id: ToolCallId,
) -> Option<ToolPartStatus> {
    timeline.iter().rev().find_map(|item| match item {
        TimelineItem::Assistant(turn) => turn.parts.iter().find_map(|part| match part {
            AssistantPart::Tool(tool) if tool.id == id => Some(tool.status),
            _ => None,
        }),
        _ => None,
    })
}

fn merge_tool_part(target: &mut ToolPart, update: ToolPart) {
    if !update.title.is_empty() {
        target.title = update.title;
    }
    if !update.name.is_empty() {
        target.name = update.name;
    }
    // A denial is terminal: the backend completes the denied call as a failed
    // tool result carrying the same reason, and that result must not turn the
    // row back into an operational failure.
    if target.status != ToolPartStatus::Denied {
        target.status = update.status;
    }
    if update.detail.is_some() {
        target.detail = update.detail;
    }
    if update.output.is_some() {
        target.output = update.output;
    }
    if update.elapsed_ms.is_some() {
        target.elapsed_ms = update.elapsed_ms;
    }
    if update.policy.is_some() {
        target.policy = update.policy;
    }
    target.approval_pending = update.approval_pending;
}

pub(crate) fn bounded(value: &str) -> String {
    bounded_to(value, MAX_TIMELINE_OUTPUT)
}

pub(crate) fn bounded_to(value: &str, limit: usize) -> String {
    if value.len() <= limit {
        return value.to_owned();
    }
    let end = value
        .char_indices()
        .map(|(index, character)| (index, index + character.len_utf8()))
        .take_while(|(_, end)| *end <= limit)
        .map(|(_, end)| end)
        .last()
        .unwrap_or_default();
    let mut result = value[..end].to_owned();
    result.push_str("\n...[output truncated]");
    result
}

pub(crate) fn session_state_for_run(state: AgentRunState) -> AgentSessionState {
    match state {
        AgentRunState::Planning => AgentSessionState::Planning,
        AgentRunState::Executing => AgentSessionState::Executing,
        AgentRunState::AwaitingApproval => AgentSessionState::AwaitingApproval,
        AgentRunState::Paused => AgentSessionState::Paused,
        AgentRunState::NeedsInput => AgentSessionState::NeedsInput,
        AgentRunState::Evaluating => AgentSessionState::Evaluating,
        AgentRunState::Completed => AgentSessionState::Completed,
        AgentRunState::Failed => AgentSessionState::Failed,
        AgentRunState::Cancelled => AgentSessionState::Cancelled,
    }
}

pub(crate) fn run_state_for_session(state: AgentSessionState) -> Option<AgentRunState> {
    match state {
        AgentSessionState::Planning => Some(AgentRunState::Planning),
        AgentSessionState::Executing => Some(AgentRunState::Executing),
        AgentSessionState::AwaitingApproval => Some(AgentRunState::AwaitingApproval),
        AgentSessionState::Paused => Some(AgentRunState::Paused),
        AgentSessionState::NeedsInput => Some(AgentRunState::NeedsInput),
        AgentSessionState::Evaluating => Some(AgentRunState::Evaluating),
        AgentSessionState::Completed => Some(AgentRunState::Completed),
        AgentSessionState::Failed => Some(AgentRunState::Failed),
        AgentSessionState::Cancelled => Some(AgentRunState::Cancelled),
        AgentSessionState::Idle | AgentSessionState::Queued | AgentSessionState::Archived => None,
    }
}

pub(crate) fn run_state_is_active(state: AgentRunState) -> bool {
    matches!(
        state,
        AgentRunState::Planning | AgentRunState::Executing | AgentRunState::Evaluating
    )
}

pub(crate) fn run_state_is_terminal(state: AgentRunState) -> bool {
    matches!(
        state,
        AgentRunState::Completed | AgentRunState::Failed | AgentRunState::Cancelled
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;
    use loom_core::ToolCallId;
    use loom_protocol::{GitFileStatus, GitFileStatusKind, WorkspaceChangeKind};

    fn review_change(sequence: u64) -> SessionFilesystemChange {
        SessionFilesystemChange {
            sequence: EventSequence::new(sequence),
            session_id: loom_core::AgentSessionId::new(),
            path: format!("src/file-{}.rs", sequence % 2),
            kind: WorkspaceChangeKind::Modified,
            revision: Some(format!("rev-{sequence}")),
        }
    }

    fn vcs_status(captured_at: u64) -> GitRepositoryStatus {
        GitRepositoryStatus {
            root: "/workspace".to_owned(),
            branch: Some("main".to_owned()),
            head: Some("abc123".to_owned()),
            files: vec![GitFileStatus {
                path: "src/lib.rs".to_owned(),
                original_path: None,
                index: GitFileStatusKind::Modified,
                worktree: GitFileStatusKind::Modified,
                conflicted: false,
                index_additions: 1,
                index_deletions: 0,
                worktree_additions: 2,
                worktree_deletions: 1,
            }],
            conflicts: Vec::new(),
            clean: false,
            captured_at: loom_core::Timestamp::from_unix_millis(captured_at),
        }
    }

    #[test]
    fn inspector_tabs_report_stable_labels_and_indexes() {
        assert_eq!(
            InspectorTab::ALL.map(InspectorTab::label),
            ["Changes", "Run", "People", "Supervisor"]
        );
        for (index, tab) in InspectorTab::ALL.into_iter().enumerate() {
            assert_eq!(tab.index(), index);
        }
    }

    #[test]
    fn supervisor_state_tracks_toggles_thresholds_decisions_and_proposals() {
        let mut state = SupervisorState::default();
        assert!(!state.stored);
        assert_eq!(state.version, 0);
        assert!(!state.policy.afk.enabled);
        assert!(state.policy.hung_watch.enabled);
        assert!(state.policy.usage_guard.enabled);

        state.toggle_afk();
        assert!(state.policy.afk.enabled);
        state.toggle_read_only_auto_approve();
        assert!(!state.policy.afk.read_only_auto_approve);
        state.cycle_question_strategy();
        assert_eq!(
            state.policy.afk.question_strategy,
            QuestionStrategy::Simplest
        );
        state.adjust_deny_after_secs(-10_000);
        assert_eq!(state.policy.afk.deny_after_secs, 1);
        state.adjust_hung_threshold_secs(100_000);
        assert_eq!(state.policy.hung_watch.threshold_secs, 7200);
        state.toggle_hung_watch();
        assert!(!state.policy.hung_watch.enabled);
        state.toggle_usage_guard();
        assert!(!state.policy.usage_guard.enabled);
        state.adjust_usage_warn_pct(50);
        assert_eq!(state.policy.usage_guard.warn_at_pct, 100);
        state.adjust_usage_warn_pct(-200);
        assert_eq!(state.policy.usage_guard.warn_at_pct, 1);

        let ws_id = loom_core::WorkspaceId::new();
        let session_id = AgentSessionId::new();
        let scope = SupervisorScope::Workspace(ws_id);
        let decision_id = loom_core::SupervisorDecisionId::new();
        let proposal_id = SupervisorProposalId::new();

        state.apply_policy(
            scope,
            2,
            true,
            SupervisorPolicy::default(),
            SupervisorAllowlistCatalog::current(),
        );
        assert_eq!(state.scope, Some(scope));
        assert_eq!(state.version, 2);
        assert!(state.stored);

        let decisions = vec![SupervisorDecisionRecord {
            id: decision_id,
            scope,
            workspace_id: ws_id,
            project_id: None,
            session_id: Some(session_id),
            run_id: None,
            tool_call_id: None,
            policy_version: 2,
            action: loom_protocol::SupervisorAction::ProposeArchive {
                session_id,
                reason: "done".to_owned(),
            },
            outcome: loom_protocol::SupervisorDecisionOutcome::Recorded,
            dedupe_key: None,
            created_at: Timestamp::from_unix_millis(1000),
        }];
        let proposals = vec![SupervisorProposalRecord {
            id: proposal_id,
            decision_id,
            scope,
            workspace_id: ws_id,
            session_id: Some(session_id),
            action: loom_protocol::SupervisorAction::ProposeArchive {
                session_id,
                reason: "done".to_owned(),
            },
            status: SupervisorProposalStatus::Pending,
            created_at: Timestamp::from_unix_millis(1000),
            resolved_at: None,
            resolution_outcome: None,
        }];
        state.apply_decisions(decisions, proposals.clone());
        assert_eq!(state.open_proposals().len(), 1);
        assert_eq!(state.overview().open_proposals_count, 1);

        let mut accepted = proposals[0].clone();
        accepted.status = SupervisorProposalStatus::Accepted;
        accepted.resolved_at = Some(Timestamp::from_unix_millis(2000));
        state.apply_proposal_resolved(accepted);
        assert!(state.open_proposals().is_empty());
        assert_eq!(state.overview().open_proposals_count, 0);

        // Overview on return tracks workspace, since filter, and last_viewed_at.
        state.apply_decisions_for(
            ws_id,
            Some(Timestamp::from_unix_millis(500)),
            Vec::new(),
            Vec::new(),
            Timestamp::from_unix_millis(3000),
        );
        assert_eq!(state.decisions_workspace_id, Some(ws_id));
        assert_eq!(state.overview_since, Some(Timestamp::from_unix_millis(500)));
        assert_eq!(
            state.last_viewed_at,
            Some(Timestamp::from_unix_millis(3000))
        );

        // Live WorkspaceEvent::SupervisorDecision + SupervisorProposalResolved update state.
        let live_decision_id = loom_core::SupervisorDecisionId::new();
        let live_proposal_id = derive_supervisor_proposal_id(live_decision_id);
        let live_decision = SupervisorDecisionRecord {
            id: live_decision_id,
            scope,
            workspace_id: ws_id,
            project_id: None,
            session_id: Some(session_id),
            run_id: None,
            tool_call_id: None,
            policy_version: 2,
            action: loom_protocol::SupervisorAction::ProposeArchive {
                session_id,
                reason: "live".to_owned(),
            },
            outcome: loom_protocol::SupervisorDecisionOutcome::Recorded,
            dedupe_key: None,
            created_at: Timestamp::from_unix_millis(4000),
        };
        assert!(
            state.apply_workspace_event(&WorkspaceEvent::SupervisorDecision {
                decision: Box::new(live_decision),
            })
        );
        assert_eq!(state.decisions.len(), 1);
        assert_eq!(state.open_proposals().len(), 1);
        assert_eq!(state.open_proposals()[0].id, live_proposal_id);

        assert!(
            state.apply_workspace_event(&WorkspaceEvent::SupervisorProposalResolved {
                resolution: loom_protocol::SupervisorProposalResolution {
                    proposal_id: live_proposal_id,
                    accepted: false,
                    resolved_at: Timestamp::from_unix_millis(5000),
                    outcome: None,
                },
            })
        );
        assert!(state.open_proposals().is_empty());

        // Switching workspaces clears stale decisions and last_viewed_at.
        state.reset_for_workspace_switch();
        assert!(state.decisions.is_empty());
        assert!(state.proposals.is_empty());
        assert_eq!(state.last_viewed_at, None);
        assert_eq!(state.overview_since, None);
        assert_eq!(state.decisions_workspace_id, None);
        assert!(state.chat_messages.is_empty());
    }

    #[test]
    fn supervisor_state_tracks_preset_provenance_and_editor_lifecycle() {
        let mut state = SupervisorState::default();
        let preset_id = SupervisorPresetId::new();
        let ws_id = loom_core::WorkspaceId::new();
        let scope = SupervisorScope::Workspace(ws_id);

        assert_eq!(
            state.field_provenance(&SupervisorPolicyField::Instructions),
            FieldProvenance::Local
        );

        let mut meta = SupervisorPolicyMeta {
            applied_preset_id: Some(preset_id),
            applied_preset_name: Some("Engineering lead".to_owned()),
            applied_preset_version: Some(1),
            overrides: SupervisorPolicyOverrides::default(),
            provenance: SupervisorPolicyProvenance::default(),
        };
        meta.provenance.instructions = FieldProvenance::Preset;
        meta.provenance.afk.deny_after_secs = FieldProvenance::Override;
        state.apply_policy_with_meta(
            scope,
            3,
            true,
            SupervisorPolicy::default(),
            SupervisorAllowlistCatalog::current(),
            meta,
        );
        assert_eq!(state.applied_preset_id, Some(preset_id));
        assert_eq!(
            state.field_provenance(&SupervisorPolicyField::Instructions),
            FieldProvenance::Preset
        );
        assert_eq!(
            state.field_provenance(&SupervisorPolicyField::AfkDenyAfterSecs),
            FieldProvenance::Override
        );

        let saved = SupervisorPreset {
            id: preset_id,
            name: "Principal lead".to_owned(),
            builtin: false,
            version: 2,
            bundle: SupervisorPolicy::default(),
            created_at: Timestamp::from_unix_millis(1_000),
            updated_at: Timestamp::from_unix_millis(2_000),
        };
        state.apply_saved_preset(saved.clone());
        assert_eq!(state.presets.len(), 1);
        assert_eq!(state.applied_preset_name.as_deref(), Some("Principal lead"));
        assert_eq!(state.applied_preset_version, Some(2));

        state.apply_deleted_preset(preset_id);
        assert!(state.presets.is_empty());
    }

    #[test]
    fn unread_markers_track_viewed_tabs() {
        let mut review = ReviewState::default();
        assert!(!review.has_unread());

        // An empty review payload has nothing to look at, so it never marks.
        review.mark_changes_unread();
        assert!(!review.unread.changes);

        review.changes = vec![review_change(1)];
        review.mark_changes_unread();
        review.mark_plan_unread();
        assert!(review.has_unread());

        review.clear_unread(InspectorTab::Changes);
        assert!(!review.unread.changes);
        assert!(review.unread.plan);
        assert!(review.has_unread());

        // Content that arrives while its tab is already displayed counts as
        // viewed, so it does not re-mark the tab unread.
        review.open = true;
        review.tab = InspectorTab::Run;
        review.clear_unread(InspectorTab::Run);
        review.mark_plan_unread();
        assert!(!review.unread.plan);

        // A tab that is not currently displayed becomes unread once its
        // content differs from the snapshot that was viewed.
        review.changes.push(review_change(3));
        review.mark_changes_unread();
        assert!(review.unread.changes);

        // Clearing an unrelated tab leaves the remaining markers alone.
        review.clear_unread(InspectorTab::People);
        assert!(review.unread.changes);
    }

    /// The P1 rule: a refresh that fetches the content the user already looked
    /// at must not re-mark the tab, while changed content must.
    #[test]
    fn fetched_review_content_only_marks_when_it_differs_from_the_seen_snapshot() {
        let mut review = ReviewState {
            open: true,
            tab: InspectorTab::Changes,
            changes: vec![review_change(4)],
            ..ReviewState::default()
        };
        // Viewing the tab records the snapshot it shows.
        review.mark_changes_unread();
        assert!(!review.unread.changes);

        // The pane moves to the Run tab and the same snapshot is fetched
        // again; identical content is not new.
        review.tab = InspectorTab::Run;
        review.mark_changes_unread();
        assert!(!review.unread.changes);

        // Changed content is new again, even for the same path.
        review.changes = vec![review_change(6)];
        review.mark_changes_unread();
        assert!(review.unread.changes);

        // A longer snapshot is a different key as well.
        review.clear_unread(InspectorTab::Changes);
        review.changes.push(review_change(9));
        review.mark_changes_unread();
        assert!(review.unread.changes);
    }

    #[test]
    fn a_vcs_status_that_only_moved_its_capture_time_does_not_mark() {
        let mut review = ReviewState {
            open: true,
            tab: InspectorTab::Changes,
            vcs: Some(vcs_status(1)),
            ..ReviewState::default()
        };
        review.mark_changes_unread();
        assert!(!review.unread.changes);

        // `captured_at` changes on every fetch, so it is excluded from the key.
        review.tab = InspectorTab::Run;
        review.vcs = Some(vcs_status(2));
        review.mark_changes_unread();
        assert!(!review.unread.changes);

        // A real status change still marks.
        let mut status = vcs_status(3);
        status.files[0].worktree = GitFileStatusKind::Deleted;
        review.vcs = Some(status);
        review.mark_changes_unread();
        assert!(review.unread.changes);
    }

    #[test]
    fn empty_review_content_neither_marks_nor_keeps_a_stale_marker() {
        let mut review = ReviewState::default();
        review.unread.changes = true;
        review.mark_changes_unread();
        assert!(!review.unread.changes);

        // A stale marker is dropped even when the tab is not displayed.
        review.open = true;
        review.tab = InspectorTab::Run;
        review.unread.changes = true;
        review.mark_changes_unread();
        assert!(!review.unread.changes);
    }

    #[test]
    fn change_events_are_newer_only_than_the_fetched_snapshot() {
        let mut review = ReviewState::default();
        // Nothing fetched yet: the snapshot is empty, so any event is newer.
        assert!(review.changes_newer_than_snapshot(EventSequence::new(1)));

        review.changes = vec![review_change(5), review_change(3)];
        assert!(!review.changes_newer_than_snapshot(EventSequence::new(4)));
        assert!(!review.changes_newer_than_snapshot(EventSequence::new(5)));
        assert!(review.changes_newer_than_snapshot(EventSequence::new(6)));
    }

    #[test]
    fn a_change_event_marks_even_while_the_changes_tab_is_displayed() {
        let mut review = ReviewState {
            open: true,
            tab: InspectorTab::Changes,
            changes: vec![review_change(2)],
            ..ReviewState::default()
        };
        review.mark_changes_unread();
        assert!(!review.unread.changes);

        // The event path bypasses the viewing gate: the tab renders a snapshot
        // that does not contain the new change yet.
        review.mark_changes_unread_from_event();
        assert!(review.unread.changes);
    }

    #[test]
    fn switching_sessions_forgets_the_seen_review_snapshot() {
        let mut review = ReviewState {
            open: true,
            tab: InspectorTab::Changes,
            changes: vec![review_change(2)],
            ..ReviewState::default()
        };
        review.mark_changes_unread();
        assert!(!review.unread.changes);

        review.reset_changes_unread();
        assert!(!review.unread.changes);

        // Another session's identical-looking content is not already viewed.
        review.open = false;
        review.mark_changes_unread();
        assert!(review.unread.changes);
    }

    #[test]
    fn plan_state_tracks_step_status_and_progress() {
        let mut plan = PlanState::new(vec![
            "Inspect".to_owned(),
            "Edit".to_owned(),
            "Verify".to_owned(),
        ]);
        assert!(!plan.is_empty());
        assert_eq!(plan.total(), 3);
        assert_eq!(plan.done_count(), 0);
        assert_eq!(plan.fraction(), 0.0);
        assert_eq!(plan.active_step(), None);
        assert_eq!(plan.status(0), PlanStepStatus::Pending);

        plan.active = Some(1);
        assert_eq!(plan.active_step(), Some("Edit"));
        assert_eq!(plan.status(1), PlanStepStatus::Active);
        assert_eq!(plan.status(1).icon(), AssetIconName::Play);

        plan.completed.insert(0);
        plan.completed.insert(1);
        plan.active = None;
        assert_eq!(plan.done_count(), 2);
        assert!((plan.fraction() - 2.0 / 3.0).abs() < 1e-6);
        assert_eq!(plan.status(0), PlanStepStatus::Done);
        assert_eq!(plan.status(0).icon(), AssetIconName::Check);
        assert_eq!(plan.status(2), PlanStepStatus::Pending);
        assert_eq!(plan.status(2).icon(), AssetIconName::Circle);

        let empty = PlanState::default();
        assert!(empty.is_empty());
        assert_eq!(empty.total(), 0);
        assert_eq!(empty.fraction(), 0.0);
        assert_eq!(empty.active_step(), None);
    }

    #[test]
    fn usage_state_prefers_run_over_session() {
        let mut usage = UsageState::default();
        assert!(usage.total().is_none());
        assert!(usage.provider().is_none());
        usage.session = Some(UsageSnapshot {
            input_tokens: 10,
            ..UsageSnapshot::default()
        });
        usage.session_provider = Some(ProviderUsageSummary {
            requests: 1,
            ..ProviderUsageSummary::default()
        });
        assert_eq!(usage.total().unwrap().input_tokens, 10);
        assert_eq!(usage.provider().unwrap().requests, 1);
        usage.run = Some(UsageSnapshot {
            input_tokens: 20,
            ..UsageSnapshot::default()
        });
        usage.run_provider = Some(ProviderUsageSummary {
            requests: 2,
            ..ProviderUsageSummary::default()
        });
        assert_eq!(usage.total().unwrap().input_tokens, 20);
        assert_eq!(usage.provider().unwrap().requests, 2);
    }

    #[gpui_kit::test]
    fn show_diff_renders_the_patch_the_backend_rendered(cx: &mut TestAppContext) {
        let mut review = ReviewState::default();
        review.show_diff(
            GitDiff {
                path: Some("src/lib.rs".to_owned()),
                staged: false,
                patch: "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n same\n"
                    .to_owned(),
                binary: false,
                truncated: false,
                // The typed hunks are protocol data; the pane shows the patch.
                hunks: Vec::new(),
            },
            cx,
        );
        let files = review
            .diff_view
            .as_ref()
            .expect("the rendered patch builds a surface")
            .read_with(cx, |state, _| {
                state
                    .files()
                    .iter()
                    .map(|file| (file.path().to_string(), file.additions(), file.deletions()))
                    .collect::<Vec<_>>()
            });
        assert_eq!(files, vec![("src/lib.rs".to_owned(), 1, 1)]);

        // A whole-checkout patch names its own files, so the surface keeps them
        // apart and each one resolves on its own.
        review.show_diff(
            GitDiff {
                path: None,
                staged: false,
                patch: "--- a/first.rs\n+++ b/first.rs\n@@ -1,1 +1,1 @@\n-old first\n+new first\n\
                        --- a/second.rs\n+++ b/second.rs\n@@ -1,1 +1,1 @@\n-old second\n+new second\n"
                    .to_owned(),
                binary: false,
                truncated: false,
                hunks: Vec::new(),
            },
            cx,
        );
        let files = review
            .diff_view
            .as_ref()
            .expect("a whole-checkout patch parses")
            .read_with(cx, |state, _| {
                state
                    .files()
                    .iter()
                    .map(|file| file.path().to_string())
                    .collect::<Vec<_>>()
            });
        assert_eq!(files, vec!["first.rs".to_owned(), "second.rs".to_owned()]);

        // A diff with no patch has nothing to show, and that is not an error:
        // the pane keeps its own copy for the empty case.
        review.show_diff(
            GitDiff {
                path: Some("src/lib.rs".to_owned()),
                staged: false,
                patch: String::new(),
                binary: false,
                truncated: false,
                hunks: Vec::new(),
            },
            cx,
        );
        assert!(review.diff_view.is_none());
        assert!(review.selected_diff.is_some());
        assert!(review.diff_error.is_none());
        review.clear_diff();
        assert!(review.diff_view.is_none());
        assert!(review.selected_diff.is_none());
    }

    #[gpui_kit::test]
    fn show_diff_stays_quiet_about_a_patch_it_cannot_read(cx: &mut TestAppContext) {
        let mut review = ReviewState::default();
        // A body that stops short of the counts its header declares is not a
        // patch, so there is no surface to build from it.
        review.show_diff(
            GitDiff {
                path: Some("src/lib.rs".to_owned()),
                staged: false,
                patch: "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-only\n".to_owned(),
                binary: false,
                truncated: false,
                hunks: Vec::new(),
            },
            cx,
        );
        // The pane keeps its own copy for a diff with nothing to show, and the
        // reason stays in the log rather than in front of the reviewer.
        assert!(review.diff_view.is_none());
        assert!(review.selected_diff.is_some());
        assert!(review.diff_error.is_none());
    }

    #[test]
    fn bounded_projection_is_explicit() {
        let value = bounded_to("abcdef", 3);
        assert_eq!(value, "abc\n...[output truncated]");
        assert!(bounded_to("😀😀", 4).starts_with('😀'));
    }

    fn tool(id: ToolCallId, name: &str, status: ToolPartStatus) -> ToolPart {
        ToolPart {
            id,
            name: name.to_owned(),
            title: name.to_owned(),
            status,
            detail: None,
            output: None,
            elapsed_ms: None,
            approval_pending: false,
            policy: None,
        }
    }

    #[test]
    fn assistant_deltas_merge_across_a_tool_part() {
        let mut timeline = Vec::new();
        push_assistant_text(&mut timeline, "Hello ");
        push_assistant_text(&mut timeline, "world");
        assert_eq!(timeline.len(), 1);
        {
            let TimelineItem::Assistant(turn) = &timeline[0] else {
                panic!("expected assistant turn");
            };
            assert!(turn.streaming);
            assert_eq!(
                turn.parts,
                vec![AssistantPart::Text("Hello world".to_owned())]
            );
        }

        upsert_tool_part(
            &mut timeline,
            tool(ToolCallId::new(), "read_file", ToolPartStatus::Queued),
        );
        push_assistant_text(&mut timeline, "Next response");
        // A tool-using response stays one agent entry, so text after a tool
        // continues the same turn instead of opening a new one.
        assert_eq!(timeline.len(), 1);
        let TimelineItem::Assistant(turn) = &timeline[0] else {
            panic!("expected one assistant turn");
        };
        assert_eq!(turn.parts.len(), 3);
        assert!(matches!(turn.parts[0], AssistantPart::Text(ref text) if text == "Hello world"));
        assert!(matches!(turn.parts[1], AssistantPart::Tool(_)));
        assert!(matches!(turn.parts[2], AssistantPart::Text(ref text) if text == "Next response"));
        assert!(turn.streaming);
    }

    #[test]
    fn activity_detail_follows_the_level_and_the_reasoning_setting() {
        // Low renders only replies, so it never asks for reasoning.
        assert_eq!(
            OutputDetail::Low.activity_detail(false),
            ActivityDetail::Replies
        );
        assert_eq!(
            OutputDetail::Low.activity_detail(true),
            ActivityDetail::Replies
        );
        // Medium and High render the same data and differ in the display only.
        assert_eq!(
            OutputDetail::Medium.activity_detail(false),
            ActivityDetail::Activity
        );
        assert_eq!(
            OutputDetail::High.activity_detail(false),
            ActivityDetail::Activity
        );
        assert_eq!(
            OutputDetail::Medium.activity_detail(true),
            ActivityDetail::Full
        );
        assert_eq!(
            OutputDetail::High.activity_detail(true),
            ActivityDetail::Full
        );
    }

    #[test]
    fn tool_updates_find_the_existing_part_within_one_turn() {
        let id = ToolCallId::new();
        let mut timeline = Vec::new();
        upsert_tool_part(&mut timeline, tool(id, "read_file", ToolPartStatus::Queued));
        push_assistant_text(&mut timeline, "Working on it");
        let mut completed = tool(id, "read_file", ToolPartStatus::Completed);
        completed.output = Some("file contents".to_owned());
        completed.elapsed_ms = Some(12);
        upsert_tool_part(&mut timeline, completed.clone());
        assert_eq!(timeline.len(), 1);

        let parts = timeline
            .iter()
            .flat_map(|item| match item {
                TimelineItem::Assistant(turn) => turn.parts.as_slice(),
                _ => &[],
            })
            .collect::<Vec<_>>();
        assert_eq!(parts.len(), 2);
        let AssistantPart::Tool(part) = parts[0] else {
            panic!("expected tool part first");
        };
        assert_eq!(part.status, ToolPartStatus::Completed);
        assert_eq!(part.output.as_deref(), Some("file contents"));
        assert_eq!(part.elapsed_ms, Some(12));
        assert!(matches!(parts[1], AssistantPart::Text(text) if text == "Working on it"));
    }

    #[test]
    fn reasoning_deltas_merge_into_one_part_before_text() {
        let mut timeline = Vec::new();
        push_assistant_reasoning(&mut timeline, "Considering ");
        push_assistant_reasoning(&mut timeline, "options.");
        push_assistant_text(&mut timeline, "Here is the answer.");
        assert_eq!(timeline.len(), 1);
        let TimelineItem::Assistant(turn) = &timeline[0] else {
            panic!("expected assistant turn");
        };
        assert_eq!(
            turn.parts,
            vec![
                AssistantPart::Reasoning("Considering options.".to_owned()),
                AssistantPart::Text("Here is the answer.".to_owned()),
            ]
        );
    }

    #[test]
    fn reasoning_after_a_tool_continues_the_same_turn() {
        let mut timeline = Vec::new();
        push_assistant_reasoning(&mut timeline, "first thought");
        upsert_tool_part(
            &mut timeline,
            tool(ToolCallId::new(), "read_file", ToolPartStatus::Completed),
        );
        push_assistant_reasoning(&mut timeline, "second thought");
        assert_eq!(timeline.len(), 1);
        let TimelineItem::Assistant(turn) = &timeline[0] else {
            panic!("expected one assistant turn");
        };
        assert_eq!(turn.parts.len(), 3);
        assert!(
            matches!(turn.parts[0], AssistantPart::Reasoning(ref text) if text == "first thought")
        );
        assert!(matches!(turn.parts[1], AssistantPart::Tool(_)));
        assert!(
            matches!(turn.parts[2], AssistantPart::Reasoning(ref text) if text == "second thought")
        );
    }

    #[test]
    fn evidence_appends_to_the_last_assistant_turn() {
        let mut timeline = Vec::new();
        push_assistant_text(&mut timeline, "Done");
        push_assistant_evidence(
            &mut timeline,
            vec![EvidenceText {
                label: "PR".to_owned(),
                uri: "https://example.com/pr/1".to_owned(),
            }],
        );
        let TimelineItem::Assistant(turn) = &timeline[0] else {
            panic!("expected assistant turn");
        };
        assert!(!turn.streaming);
        assert_eq!(turn.parts.len(), 2);
        assert!(matches!(turn.parts[1], AssistantPart::Evidence(ref links) if links.len() == 1));
    }

    #[test]
    fn tool_part_status_labels_cover_every_state() {
        for (status, label) in [
            (ToolPartStatus::Queued, "queued"),
            (ToolPartStatus::Running, "running"),
            (ToolPartStatus::AwaitingApproval, "approval required"),
            (ToolPartStatus::AwaitingInput, "waiting for input"),
            (ToolPartStatus::Completed, "done"),
            (ToolPartStatus::Failed, "failed"),
            (ToolPartStatus::Denied, "denied by policy"),
            (ToolPartStatus::Cancelled, "cancelled"),
        ] {
            assert_eq!(status.label(), label);
        }
    }

    #[test]
    fn a_policy_denial_survives_the_failed_result_it_completes_with() {
        let id = ToolCallId::new();
        let evaluation = PolicyEvaluation {
            action: loom_core::ActionKind::Destructive,
            decision: loom_core::PolicyDecision::Deny,
            reason: "github_push_branch is denied by the workspace policy".to_owned(),
        };
        let mut denied = tool(id, "github_push_branch", ToolPartStatus::Denied);
        denied.policy = Some(evaluation.clone());
        let mut timeline = Vec::new();
        upsert_tool_part(&mut timeline, denied);

        let mut failed = tool(id, "github_push_branch", ToolPartStatus::Failed);
        failed.output = Some(evaluation.reason.clone());
        upsert_tool_part(&mut timeline, failed);

        let TimelineItem::Assistant(turn) = &timeline[0] else {
            panic!("expected the tool block in an assistant turn");
        };
        let AssistantPart::Tool(part) = &turn.parts[0] else {
            panic!("expected a tool part");
        };
        assert_eq!(part.status, ToolPartStatus::Denied);
        assert_eq!(part.policy.as_ref(), Some(&evaluation));
        assert_eq!(part.output.as_deref(), Some(evaluation.reason.as_str()));
    }
}
