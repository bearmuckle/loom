use std::sync::Arc;

use super::*;

pub trait CatalogRepository: Send + Sync {
    fn load_archive_retention_policy(&self) -> Result<Option<DurableArchiveRetentionPolicy>>;
    fn load_idempotency_records(&self) -> Result<BTreeMap<RequestId, DurableIdempotencyRecord>>;
    fn load_provider_configs(&self) -> Result<Vec<ProviderConfig>>;
    fn load_provider_health(&self) -> Result<BTreeMap<ProviderId, ProviderHealth>>;
    fn load_provider_usage_limits(&self) -> Result<BTreeMap<ProviderId, UsageLimits>>;
    fn load_provider_usage(&self) -> Result<UsageLedger>;
    fn load_workspace_configs(&self) -> Result<BTreeMap<WorkspaceId, WorkspaceConfig>>;
    fn load_workspaces(&self) -> Result<Option<WorkspaceManagerState>>;
    fn path(&self) -> &Path;
    fn prune_expired_idempotency_records(&self, now: Timestamp) -> Result<usize>;
    fn release_exclusive_writer(&self) -> Result<()>;
    /// Runs lightweight non-blocking maintenance (`PRAGMA optimize` and a
    /// passive WAL checkpoint). Default no-op for non-SQLite stores.
    fn run_maintenance(&self) -> Result<()> {
        Ok(())
    }
    fn save_state(&self, write: DurableStateWrite<'_>) -> Result<()>;
}

impl CatalogRepository for FilePersistence {
    fn load_archive_retention_policy(&self) -> Result<Option<DurableArchiveRetentionPolicy>> {
        FilePersistence::load_archive_retention_policy(self)
    }
    fn load_idempotency_records(&self) -> Result<BTreeMap<RequestId, DurableIdempotencyRecord>> {
        FilePersistence::load_idempotency_records(self)
    }
    fn load_provider_configs(&self) -> Result<Vec<ProviderConfig>> {
        FilePersistence::load_provider_configs(self)
    }
    fn load_provider_health(&self) -> Result<BTreeMap<ProviderId, ProviderHealth>> {
        FilePersistence::load_provider_health(self)
    }
    fn load_provider_usage_limits(&self) -> Result<BTreeMap<ProviderId, UsageLimits>> {
        FilePersistence::load_provider_usage_limits(self)
    }
    fn load_provider_usage(&self) -> Result<UsageLedger> {
        FilePersistence::load_provider_usage(self)
    }
    fn load_workspace_configs(&self) -> Result<BTreeMap<WorkspaceId, WorkspaceConfig>> {
        FilePersistence::load_workspace_configs(self)
    }
    fn load_workspaces(&self) -> Result<Option<WorkspaceManagerState>> {
        FilePersistence::load_workspaces(self)
    }
    fn path(&self) -> &Path {
        FilePersistence::path(self)
    }
    fn prune_expired_idempotency_records(&self, now: Timestamp) -> Result<usize> {
        FilePersistence::prune_expired_idempotency_records(self, now)
    }
    fn release_exclusive_writer(&self) -> Result<()> {
        FilePersistence::release_exclusive_writer(self)
    }
    fn run_maintenance(&self) -> Result<()> {
        FilePersistence::run_maintenance(self)
    }
    fn save_state(&self, write: DurableStateWrite<'_>) -> Result<()> {
        FilePersistence::save_state(self, write)
    }
}

impl<T: CatalogRepository + ?Sized> CatalogRepository for Arc<T> {
    fn load_archive_retention_policy(&self) -> Result<Option<DurableArchiveRetentionPolicy>> {
        (**self).load_archive_retention_policy()
    }
    fn load_idempotency_records(&self) -> Result<BTreeMap<RequestId, DurableIdempotencyRecord>> {
        (**self).load_idempotency_records()
    }
    fn load_provider_configs(&self) -> Result<Vec<ProviderConfig>> {
        (**self).load_provider_configs()
    }
    fn load_provider_health(&self) -> Result<BTreeMap<ProviderId, ProviderHealth>> {
        (**self).load_provider_health()
    }
    fn load_provider_usage_limits(&self) -> Result<BTreeMap<ProviderId, UsageLimits>> {
        (**self).load_provider_usage_limits()
    }
    fn load_provider_usage(&self) -> Result<UsageLedger> {
        (**self).load_provider_usage()
    }
    fn load_workspace_configs(&self) -> Result<BTreeMap<WorkspaceId, WorkspaceConfig>> {
        (**self).load_workspace_configs()
    }
    fn load_workspaces(&self) -> Result<Option<WorkspaceManagerState>> {
        (**self).load_workspaces()
    }
    fn path(&self) -> &Path {
        (**self).path()
    }
    fn prune_expired_idempotency_records(&self, now: Timestamp) -> Result<usize> {
        (**self).prune_expired_idempotency_records(now)
    }
    fn release_exclusive_writer(&self) -> Result<()> {
        (**self).release_exclusive_writer()
    }
    fn run_maintenance(&self) -> Result<()> {
        (**self).run_maintenance()
    }
    fn save_state(&self, write: DurableStateWrite<'_>) -> Result<()> {
        (**self).save_state(write)
    }
}

pub trait SessionRepository: Send + Sync {
    /// Permanently removes sessions and everything they own in one transaction.
    fn delete_sessions(&self, session_ids: &BTreeSet<AgentSessionId>) -> Result<usize>;
    fn load_latest_run_summary_for_session(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Option<DurableRunSummary>>;
    fn load_sessions(&self) -> Result<Option<SessionManagerState>>;
    fn load_session_settings(&self) -> Result<DurableSessionSettings>;
    /// Loads known participants and every stored session grant.
    fn load_session_access(&self) -> Result<(BTreeMap<ParticipantId, String>, Vec<SessionGrant>)>;
    /// Loads every pending session access request.
    fn load_access_requests(&self) -> Result<Vec<SessionAccessRequest>>;
    /// Loads the accepted-action count of every run that has one.
    fn load_run_action_sequences(&self) -> Result<BTreeMap<RunId, u64>>;
    /// Loads every stored person sign-in credential.
    fn load_person_tokens(&self) -> Result<Vec<StoredPersonToken>>;
    /// Stores one person credential, replacing the row with the same id.
    fn save_person_token(&self, token: &StoredPersonToken) -> Result<()>;
    /// Removes the credential with `token_id`, reporting whether one was stored.
    fn delete_person_token(&self, token_id: [u8; 16]) -> Result<bool>;
    fn load_session_usage(
        &self,
        session_id: AgentSessionId,
        excluded_runs: &BTreeSet<RunId>,
    ) -> Result<UsageSnapshot>;
}

impl SessionRepository for FilePersistence {
    fn delete_sessions(&self, session_ids: &BTreeSet<AgentSessionId>) -> Result<usize> {
        FilePersistence::delete_sessions(self, session_ids)
    }
    fn load_latest_run_summary_for_session(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Option<DurableRunSummary>> {
        FilePersistence::load_latest_run_summary_for_session(self, session_id)
    }
    fn load_sessions(&self) -> Result<Option<SessionManagerState>> {
        FilePersistence::load_sessions(self)
    }
    fn load_session_settings(&self) -> Result<DurableSessionSettings> {
        FilePersistence::load_session_settings(self)
    }
    fn load_session_access(&self) -> Result<(BTreeMap<ParticipantId, String>, Vec<SessionGrant>)> {
        FilePersistence::load_session_access(self)
    }
    fn load_access_requests(&self) -> Result<Vec<SessionAccessRequest>> {
        FilePersistence::load_access_requests(self)
    }
    fn load_run_action_sequences(&self) -> Result<BTreeMap<RunId, u64>> {
        FilePersistence::load_run_action_sequences(self)
    }
    fn load_person_tokens(&self) -> Result<Vec<StoredPersonToken>> {
        FilePersistence::load_person_tokens(self)
    }
    fn save_person_token(&self, token: &StoredPersonToken) -> Result<()> {
        FilePersistence::save_person_token(self, token)
    }
    fn delete_person_token(&self, token_id: [u8; 16]) -> Result<bool> {
        FilePersistence::delete_person_token(self, token_id)
    }
    fn load_session_usage(
        &self,
        session_id: AgentSessionId,
        excluded_runs: &BTreeSet<RunId>,
    ) -> Result<UsageSnapshot> {
        FilePersistence::load_session_usage(self, session_id, excluded_runs)
    }
}

impl<T: SessionRepository + ?Sized> SessionRepository for Arc<T> {
    fn delete_sessions(&self, session_ids: &BTreeSet<AgentSessionId>) -> Result<usize> {
        (**self).delete_sessions(session_ids)
    }
    fn load_latest_run_summary_for_session(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Option<DurableRunSummary>> {
        (**self).load_latest_run_summary_for_session(session_id)
    }
    fn load_sessions(&self) -> Result<Option<SessionManagerState>> {
        (**self).load_sessions()
    }
    fn load_session_settings(&self) -> Result<DurableSessionSettings> {
        (**self).load_session_settings()
    }
    fn load_session_access(&self) -> Result<(BTreeMap<ParticipantId, String>, Vec<SessionGrant>)> {
        (**self).load_session_access()
    }
    fn load_access_requests(&self) -> Result<Vec<SessionAccessRequest>> {
        (**self).load_access_requests()
    }
    fn load_run_action_sequences(&self) -> Result<BTreeMap<RunId, u64>> {
        (**self).load_run_action_sequences()
    }
    fn load_person_tokens(&self) -> Result<Vec<StoredPersonToken>> {
        (**self).load_person_tokens()
    }
    fn save_person_token(&self, token: &StoredPersonToken) -> Result<()> {
        (**self).save_person_token(token)
    }
    fn delete_person_token(&self, token_id: [u8; 16]) -> Result<bool> {
        (**self).delete_person_token(token_id)
    }
    fn load_session_usage(
        &self,
        session_id: AgentSessionId,
        excluded_runs: &BTreeSet<RunId>,
    ) -> Result<UsageSnapshot> {
        (**self).load_session_usage(session_id, excluded_runs)
    }
}

pub trait RunRepository: Send + Sync {
    /// Creates the streamed assistant row when needed and appends one fragment,
    /// reserving a timeline ordinal above every item the run already persisted
    /// so the row never claims the ordinal of another item.
    fn append_run_message_fragment(
        &self,
        run_id: RunId,
        session_id: AgentSessionId,
        message_ordinal: u64,
        fragment_ordinal: u64,
        byte_offset: u64,
        content: &[u8],
    ) -> Result<()>;
    fn load_active_run_summaries(&self) -> Result<BTreeMap<RunId, DurableRunSummary>>;
    fn load_run_message_page(
        &self,
        run_id: RunId,
        before_ordinal: Option<u64>,
        limit: usize,
    ) -> Result<Vec<DurableRunMessageHeader>>;
    fn load_run_activities(&self, run_id: RunId) -> Result<Vec<AgentActivityRecord>>;
    fn load_run_attempts(&self, run_id: RunId) -> Result<Vec<AgentRunAttemptRecord>>;
    fn load_run_context_checkpoint(
        &self,
        run_id: RunId,
    ) -> Result<Option<DurableRunContextCheckpoint>>;
    fn load_run_execution_state(&self, run_id: RunId) -> Result<Option<AgentExecutionStateRecord>>;
    fn enqueue_run_direction(
        &self,
        run_id: RunId,
        session_id: AgentSessionId,
        body: &str,
        created_at: Timestamp,
    ) -> Result<u64>;
    fn list_run_directions(
        &self,
        run_id: RunId,
        after: u64,
        limit: usize,
    ) -> Result<Vec<(u64, String)>>;
    fn load_run_interactions(&self, run_id: RunId) -> Result<Vec<AgentInteractionRecord>>;
    fn load_run_message_content_range(
        &self,
        run_id: RunId,
        message_ordinal: u64,
        byte_offset: u64,
        length: usize,
    ) -> Result<Vec<u8>>;
    fn load_run_messages(&self, run_id: RunId) -> Result<Vec<DurableRunMessage>>;
    fn load_run_plan(&self, run_id: RunId) -> Result<AgentPlan>;
    fn load_run_runtime_config(&self, run_id: RunId) -> Result<Option<DurableRunRuntimeConfig>>;
    fn load_run_summary(&self, run_id: RunId) -> Result<Option<DurableRunSummary>>;
    fn next_run_message_fragment_position(
        &self,
        run_id: RunId,
        message_ordinal: u64,
    ) -> Result<(u64, u64)>;
    fn save_recovery_updates(
        &self,
        summaries: &BTreeMap<RunId, DurableRunSummary>,
        feed: &DurableFeedState,
    ) -> Result<()>;
    fn save_run_checkpoint(&self, write: DurableRunCheckpointWrite<'_>) -> Result<()>;
    fn save_run_checkpoint_with_project_manager_wait(
        &self,
        write: DurableRunCheckpointWrite<'_>,
        wait: &ProjectManagerWaitRecord,
    ) -> Result<()>;
}

impl RunRepository for FilePersistence {
    fn append_run_message_fragment(
        &self,
        run_id: RunId,
        session_id: AgentSessionId,
        message_ordinal: u64,
        fragment_ordinal: u64,
        byte_offset: u64,
        content: &[u8],
    ) -> Result<()> {
        FilePersistence::append_run_message_fragment(
            self,
            run_id,
            session_id,
            message_ordinal,
            fragment_ordinal,
            byte_offset,
            content,
        )
    }
    fn load_active_run_summaries(&self) -> Result<BTreeMap<RunId, DurableRunSummary>> {
        FilePersistence::load_active_run_summaries(self)
    }
    fn load_run_message_page(
        &self,
        run_id: RunId,
        before_ordinal: Option<u64>,
        limit: usize,
    ) -> Result<Vec<DurableRunMessageHeader>> {
        FilePersistence::load_run_message_page(self, run_id, before_ordinal, limit)
    }
    fn load_run_activities(&self, run_id: RunId) -> Result<Vec<AgentActivityRecord>> {
        FilePersistence::load_run_activities(self, run_id)
    }
    fn load_run_attempts(&self, run_id: RunId) -> Result<Vec<AgentRunAttemptRecord>> {
        FilePersistence::load_run_attempts(self, run_id)
    }
    fn load_run_context_checkpoint(
        &self,
        run_id: RunId,
    ) -> Result<Option<DurableRunContextCheckpoint>> {
        FilePersistence::load_run_context_checkpoint(self, run_id)
    }
    fn load_run_execution_state(&self, run_id: RunId) -> Result<Option<AgentExecutionStateRecord>> {
        FilePersistence::load_run_execution_state(self, run_id)
    }
    fn enqueue_run_direction(
        &self,
        run_id: RunId,
        session_id: AgentSessionId,
        body: &str,
        created_at: Timestamp,
    ) -> Result<u64> {
        FilePersistence::enqueue_run_direction(self, run_id, session_id, body, created_at)
    }
    fn list_run_directions(
        &self,
        run_id: RunId,
        after: u64,
        limit: usize,
    ) -> Result<Vec<(u64, String)>> {
        FilePersistence::list_run_directions(self, run_id, after, limit)
    }
    fn load_run_interactions(&self, run_id: RunId) -> Result<Vec<AgentInteractionRecord>> {
        FilePersistence::load_run_interactions(self, run_id)
    }
    fn load_run_message_content_range(
        &self,
        run_id: RunId,
        message_ordinal: u64,
        byte_offset: u64,
        length: usize,
    ) -> Result<Vec<u8>> {
        FilePersistence::load_run_message_content_range(
            self,
            run_id,
            message_ordinal,
            byte_offset,
            length,
        )
    }
    fn load_run_messages(&self, run_id: RunId) -> Result<Vec<DurableRunMessage>> {
        FilePersistence::load_run_messages(self, run_id)
    }
    fn load_run_plan(&self, run_id: RunId) -> Result<AgentPlan> {
        FilePersistence::load_run_plan(self, run_id)
    }
    fn load_run_runtime_config(&self, run_id: RunId) -> Result<Option<DurableRunRuntimeConfig>> {
        FilePersistence::load_run_runtime_config(self, run_id)
    }
    fn load_run_summary(&self, run_id: RunId) -> Result<Option<DurableRunSummary>> {
        FilePersistence::load_run_summary(self, run_id)
    }
    fn next_run_message_fragment_position(
        &self,
        run_id: RunId,
        message_ordinal: u64,
    ) -> Result<(u64, u64)> {
        FilePersistence::next_run_message_fragment_position(self, run_id, message_ordinal)
    }
    fn save_recovery_updates(
        &self,
        summaries: &BTreeMap<RunId, DurableRunSummary>,
        feed: &DurableFeedState,
    ) -> Result<()> {
        FilePersistence::save_recovery_updates(self, summaries, feed)
    }
    fn save_run_checkpoint(&self, write: DurableRunCheckpointWrite<'_>) -> Result<()> {
        FilePersistence::save_run_checkpoint(self, write)
    }
    fn save_run_checkpoint_with_project_manager_wait(
        &self,
        write: DurableRunCheckpointWrite<'_>,
        wait: &ProjectManagerWaitRecord,
    ) -> Result<()> {
        FilePersistence::save_run_checkpoint_with_project_manager_wait(self, write, wait)
    }
}

impl<T: RunRepository + ?Sized> RunRepository for Arc<T> {
    fn append_run_message_fragment(
        &self,
        run_id: RunId,
        session_id: AgentSessionId,
        message_ordinal: u64,
        fragment_ordinal: u64,
        byte_offset: u64,
        content: &[u8],
    ) -> Result<()> {
        (**self).append_run_message_fragment(
            run_id,
            session_id,
            message_ordinal,
            fragment_ordinal,
            byte_offset,
            content,
        )
    }
    fn load_active_run_summaries(&self) -> Result<BTreeMap<RunId, DurableRunSummary>> {
        (**self).load_active_run_summaries()
    }
    fn load_run_message_page(
        &self,
        run_id: RunId,
        before_ordinal: Option<u64>,
        limit: usize,
    ) -> Result<Vec<DurableRunMessageHeader>> {
        (**self).load_run_message_page(run_id, before_ordinal, limit)
    }
    fn load_run_activities(&self, run_id: RunId) -> Result<Vec<AgentActivityRecord>> {
        (**self).load_run_activities(run_id)
    }
    fn load_run_attempts(&self, run_id: RunId) -> Result<Vec<AgentRunAttemptRecord>> {
        (**self).load_run_attempts(run_id)
    }
    fn load_run_context_checkpoint(
        &self,
        run_id: RunId,
    ) -> Result<Option<DurableRunContextCheckpoint>> {
        (**self).load_run_context_checkpoint(run_id)
    }
    fn load_run_execution_state(&self, run_id: RunId) -> Result<Option<AgentExecutionStateRecord>> {
        (**self).load_run_execution_state(run_id)
    }
    fn enqueue_run_direction(
        &self,
        run_id: RunId,
        session_id: AgentSessionId,
        body: &str,
        created_at: Timestamp,
    ) -> Result<u64> {
        (**self).enqueue_run_direction(run_id, session_id, body, created_at)
    }
    fn list_run_directions(
        &self,
        run_id: RunId,
        after: u64,
        limit: usize,
    ) -> Result<Vec<(u64, String)>> {
        (**self).list_run_directions(run_id, after, limit)
    }
    fn load_run_interactions(&self, run_id: RunId) -> Result<Vec<AgentInteractionRecord>> {
        (**self).load_run_interactions(run_id)
    }
    fn load_run_message_content_range(
        &self,
        run_id: RunId,
        message_ordinal: u64,
        byte_offset: u64,
        length: usize,
    ) -> Result<Vec<u8>> {
        (**self).load_run_message_content_range(run_id, message_ordinal, byte_offset, length)
    }
    fn load_run_messages(&self, run_id: RunId) -> Result<Vec<DurableRunMessage>> {
        (**self).load_run_messages(run_id)
    }
    fn load_run_plan(&self, run_id: RunId) -> Result<AgentPlan> {
        (**self).load_run_plan(run_id)
    }
    fn load_run_runtime_config(&self, run_id: RunId) -> Result<Option<DurableRunRuntimeConfig>> {
        (**self).load_run_runtime_config(run_id)
    }
    fn load_run_summary(&self, run_id: RunId) -> Result<Option<DurableRunSummary>> {
        (**self).load_run_summary(run_id)
    }
    fn next_run_message_fragment_position(
        &self,
        run_id: RunId,
        message_ordinal: u64,
    ) -> Result<(u64, u64)> {
        (**self).next_run_message_fragment_position(run_id, message_ordinal)
    }
    fn save_recovery_updates(
        &self,
        summaries: &BTreeMap<RunId, DurableRunSummary>,
        feed: &DurableFeedState,
    ) -> Result<()> {
        (**self).save_recovery_updates(summaries, feed)
    }
    fn save_run_checkpoint(&self, write: DurableRunCheckpointWrite<'_>) -> Result<()> {
        (**self).save_run_checkpoint(write)
    }
    fn save_run_checkpoint_with_project_manager_wait(
        &self,
        write: DurableRunCheckpointWrite<'_>,
        wait: &ProjectManagerWaitRecord,
    ) -> Result<()> {
        (**self).save_run_checkpoint_with_project_manager_wait(write, wait)
    }
}

pub trait FilesystemRepository: Send + Sync {
    fn list_filesystem_sessions(&self) -> Result<Vec<AgentSessionId>>;
    fn load_filesystem_changes_page(
        &self,
        session_id: AgentSessionId,
        after: Option<EventSequence>,
        limit: usize,
    ) -> Result<DurableFilesystemChangesPage>;
    fn load_filesystem_record(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Option<DurableFilesystemRecord>>;
    fn save_filesystem_changes(
        &self,
        session_id: AgentSessionId,
        next_sequence: EventSequence,
        changes: &[SessionFilesystemChange],
    ) -> Result<()>;
}

impl FilesystemRepository for FilePersistence {
    fn list_filesystem_sessions(&self) -> Result<Vec<AgentSessionId>> {
        FilePersistence::list_filesystem_sessions(self)
    }
    fn load_filesystem_changes_page(
        &self,
        session_id: AgentSessionId,
        after: Option<EventSequence>,
        limit: usize,
    ) -> Result<DurableFilesystemChangesPage> {
        FilePersistence::load_filesystem_changes_page(self, session_id, after, limit)
    }
    fn load_filesystem_record(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Option<DurableFilesystemRecord>> {
        FilePersistence::load_filesystem_record(self, session_id)
    }
    fn save_filesystem_changes(
        &self,
        session_id: AgentSessionId,
        next_sequence: EventSequence,
        changes: &[SessionFilesystemChange],
    ) -> Result<()> {
        FilePersistence::save_filesystem_changes(self, session_id, next_sequence, changes)
    }
}

impl<T: FilesystemRepository + ?Sized> FilesystemRepository for Arc<T> {
    fn list_filesystem_sessions(&self) -> Result<Vec<AgentSessionId>> {
        (**self).list_filesystem_sessions()
    }
    fn load_filesystem_changes_page(
        &self,
        session_id: AgentSessionId,
        after: Option<EventSequence>,
        limit: usize,
    ) -> Result<DurableFilesystemChangesPage> {
        (**self).load_filesystem_changes_page(session_id, after, limit)
    }
    fn load_filesystem_record(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Option<DurableFilesystemRecord>> {
        (**self).load_filesystem_record(session_id)
    }
    fn save_filesystem_changes(
        &self,
        session_id: AgentSessionId,
        next_sequence: EventSequence,
        changes: &[SessionFilesystemChange],
    ) -> Result<()> {
        (**self).save_filesystem_changes(session_id, next_sequence, changes)
    }
}

pub trait FeedRepository: Send + Sync {
    fn load_feed_events_since(
        &self,
        session_id: Option<AgentSessionId>,
        after_sequence: Option<EventSequence>,
    ) -> Result<Vec<ServerEventEnvelope>>;
    fn load_feed_events_since_limited(
        &self,
        session_id: Option<AgentSessionId>,
        after_sequence: Option<EventSequence>,
        limit: usize,
    ) -> Result<Vec<ServerEventEnvelope>>;
    fn load_feed_session_cursor(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Option<DurableFeedSessionCursor>>;
    fn load_feed_workspace_cursor(
        &self,
        workspace_id: WorkspaceId,
    ) -> Result<Option<DurableFeedWorkspaceCursor>>;
    fn load_feed_workspace_events_since(
        &self,
        workspace_id: WorkspaceId,
        after_sequence: Option<EventSequence>,
    ) -> Result<Vec<WorkspaceFeedEvent>>;
    fn load_feed_header(&self) -> Result<Option<DurableFeedHeader>>;
    fn load_recent_feed_events(
        &self,
        session_id: AgentSessionId,
        limit: usize,
    ) -> Result<Vec<ServerEventEnvelope>>;
}

impl FeedRepository for FilePersistence {
    fn load_feed_events_since(
        &self,
        session_id: Option<AgentSessionId>,
        after_sequence: Option<EventSequence>,
    ) -> Result<Vec<ServerEventEnvelope>> {
        FilePersistence::load_feed_events_since(self, session_id, after_sequence)
    }
    fn load_feed_events_since_limited(
        &self,
        session_id: Option<AgentSessionId>,
        after_sequence: Option<EventSequence>,
        limit: usize,
    ) -> Result<Vec<ServerEventEnvelope>> {
        FilePersistence::load_feed_events_since_limited(self, session_id, after_sequence, limit)
    }
    fn load_feed_session_cursor(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Option<DurableFeedSessionCursor>> {
        FilePersistence::load_feed_session_cursor(self, session_id)
    }
    fn load_feed_workspace_cursor(
        &self,
        workspace_id: WorkspaceId,
    ) -> Result<Option<DurableFeedWorkspaceCursor>> {
        FilePersistence::load_feed_workspace_cursor(self, workspace_id)
    }
    fn load_feed_workspace_events_since(
        &self,
        workspace_id: WorkspaceId,
        after_sequence: Option<EventSequence>,
    ) -> Result<Vec<WorkspaceFeedEvent>> {
        FilePersistence::load_feed_workspace_events_since(self, workspace_id, after_sequence)
    }
    fn load_feed_header(&self) -> Result<Option<DurableFeedHeader>> {
        FilePersistence::load_feed_header(self)
    }
    fn load_recent_feed_events(
        &self,
        session_id: AgentSessionId,
        limit: usize,
    ) -> Result<Vec<ServerEventEnvelope>> {
        FilePersistence::load_recent_feed_events(self, session_id, limit)
    }
}

impl<T: FeedRepository + ?Sized> FeedRepository for Arc<T> {
    fn load_feed_events_since(
        &self,
        session_id: Option<AgentSessionId>,
        after_sequence: Option<EventSequence>,
    ) -> Result<Vec<ServerEventEnvelope>> {
        (**self).load_feed_events_since(session_id, after_sequence)
    }
    fn load_feed_events_since_limited(
        &self,
        session_id: Option<AgentSessionId>,
        after_sequence: Option<EventSequence>,
        limit: usize,
    ) -> Result<Vec<ServerEventEnvelope>> {
        (**self).load_feed_events_since_limited(session_id, after_sequence, limit)
    }
    fn load_feed_session_cursor(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Option<DurableFeedSessionCursor>> {
        (**self).load_feed_session_cursor(session_id)
    }
    fn load_feed_workspace_cursor(
        &self,
        workspace_id: WorkspaceId,
    ) -> Result<Option<DurableFeedWorkspaceCursor>> {
        (**self).load_feed_workspace_cursor(workspace_id)
    }
    fn load_feed_workspace_events_since(
        &self,
        workspace_id: WorkspaceId,
        after_sequence: Option<EventSequence>,
    ) -> Result<Vec<WorkspaceFeedEvent>> {
        (**self).load_feed_workspace_events_since(workspace_id, after_sequence)
    }
    fn load_feed_header(&self) -> Result<Option<DurableFeedHeader>> {
        (**self).load_feed_header()
    }
    fn load_recent_feed_events(
        &self,
        session_id: AgentSessionId,
        limit: usize,
    ) -> Result<Vec<ServerEventEnvelope>> {
        (**self).load_recent_feed_events(session_id, limit)
    }
}

pub trait ProjectRepository: Send + Sync {
    fn accept_agent_message(
        &self,
        request_id: RequestId,
        draft: &AgentMessageDraft,
    ) -> Result<loom_core::AgentMessageRecord>;
    fn begin_project_cancellation_cascade(
        &self,
        cascade: &ProjectCancellationCascadeRecord,
    ) -> Result<ProjectCancellationCascadeRecord>;
    fn claim_project_manager_wait(
        &self,
        wait_id: ProjectManagerWaitId,
        updated_at: Timestamp,
    ) -> Result<bool>;
    fn complete_project_cancellation_cascade(
        &self,
        project_id: ProjectId,
        root_task_id: TaskId,
    ) -> Result<bool>;
    fn create_project_child(
        &self,
        request_id: RequestId,
        child_snapshot: &AgentSessionSnapshot,
        session_next_sequence: EventSequence,
        task: &DelegatedTaskRecord,
    ) -> Result<DelegatedTaskRecord>;
    fn create_project_child_with_worktree(
        &self,
        request_id: RequestId,
        child_snapshot: &AgentSessionSnapshot,
        session_next_sequence: EventSequence,
        task: &DelegatedTaskRecord,
        worktree: &ProjectWorktreeRecord,
    ) -> Result<DelegatedTaskRecord>;
    fn create_sub_project(
        &self,
        session: &AgentSessionSnapshot,
        parent_project_id: ProjectId,
        session_next_sequence: EventSequence,
    ) -> Result<()>;
    fn has_pending_project_cancellation_cascade(&self, project_id: ProjectId) -> Result<bool>;
    fn list_agent_messages(
        &self,
        project_id: ProjectId,
        session_id: AgentSessionId,
        after: u64,
        limit: usize,
    ) -> Result<Vec<loom_core::AgentMessageRecord>>;
    fn list_pending_project_cancellation_cascades(
        &self,
    ) -> Result<Vec<ProjectCancellationCascadeRecord>>;
    fn list_project_tasks(&self, project_id: ProjectId) -> Result<Vec<DelegatedTaskRecord>>;
    fn list_project_manager_waits_by_child(
        &self,
        child_task_id: TaskId,
    ) -> Result<Vec<ProjectManagerWaitRecord>>;
    fn list_unfinished_project_manager_waits(&self) -> Result<Vec<ProjectManagerWaitRecord>>;
    fn load_delegated_task(&self, task_id: TaskId) -> Result<Option<DelegatedTaskRecord>>;
    fn load_delegated_task_for_target(
        &self,
        target_session_id: AgentSessionId,
    ) -> Result<Option<DelegatedTaskRecord>>;
    fn load_agent_message_by_request(
        &self,
        request_id: RequestId,
    ) -> Result<Option<loom_core::AgentMessageRecord>>;
    fn replace_archived_project_members(
        &self,
        root_session_id: AgentSessionId,
        members: &[(AgentSessionId, u8)],
    ) -> Result<()>;
    fn load_archived_project_members(
        &self,
        root_session_id: AgentSessionId,
    ) -> Result<Vec<(AgentSessionId, u8)>>;
    fn clear_archived_project_members(&self, root_session_id: AgentSessionId) -> Result<()>;
    /// Loads the child model policy a project root stores; empty when none.
    fn load_project_child_model_policy(
        &self,
        project_id: ProjectId,
    ) -> Result<loom_core::ProjectChildModelPolicy>;
    /// Replaces the child model policy a project root stores.
    fn replace_project_child_model_policy(
        &self,
        project_id: ProjectId,
        policy: &loom_core::ProjectChildModelPolicy,
    ) -> Result<()>;
    fn load_project_child_by_request(
        &self,
        request_id: RequestId,
        expected_project_id: ProjectId,
        expected_requester: AgentSessionId,
        child_name: &str,
        spec: &DelegatedTaskSpec,
    ) -> Result<Option<DelegatedTaskRecord>>;
    fn load_project_manager_wait(
        &self,
        wait_id: ProjectManagerWaitId,
    ) -> Result<Option<ProjectManagerWaitRecord>>;
    /// Loads the latest result a delegated task reported to its manager.
    ///
    /// The result is the child's own `result` message addressed to the manager
    /// session, so it stays readable after the task completes even when the
    /// manager's run never consumed its inbox.
    fn load_project_task_result(
        &self,
        task_id: TaskId,
        target_session_id: AgentSessionId,
    ) -> Result<Option<loom_core::AgentMessageRecord>>;
    fn load_project_snapshot(&self, project_id: ProjectId) -> Result<Option<ProjectSnapshot>>;
    fn load_project_snapshot_for_session(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Option<ProjectSnapshot>>;
    /// Reads a project's stored state for a move to another worker.
    fn export_project(&self, project_id: AgentSessionId) -> Result<crate::ProjectBundle>;
    /// Stores an exported project under `workspace_id`.
    fn import_project(
        &self,
        bundle: &crate::ProjectBundle,
        workspace_id: WorkspaceId,
    ) -> Result<crate::ProjectImportReport>;
    fn load_project_worktree_by_task(
        &self,
        task_id: TaskId,
    ) -> Result<Option<ProjectWorktreeRecord>>;
    fn load_session_projection_read(
        &self,
        session_id: AgentSessionId,
    ) -> Result<DurableSessionProjectionRead>;
    fn load_session_projection_read_with_activity_limit(
        &self,
        session_id: AgentSessionId,
        activity_limit: Option<usize>,
    ) -> Result<DurableSessionProjectionRead>;
    fn load_run_activities_page(
        &self,
        run_id: RunId,
        before_timeline_ordinal: Option<u64>,
        limit: usize,
    ) -> Result<(Vec<AgentActivityRecord>, Option<u64>)>;
    fn load_run_tool_activity(
        &self,
        run_id: RunId,
        tool_call_id: loom_core::ToolCallId,
    ) -> Result<Option<AgentActivityRecord>>;
    fn save_project_worktree(&self, worktree: &ProjectWorktreeRecord) -> Result<()>;
    fn transition_project_manager_wait(
        &self,
        wait_id: ProjectManagerWaitId,
        expected_status: ProjectManagerWaitStatus,
        next_status: ProjectManagerWaitStatus,
        result_summary: Option<&str>,
        updated_at: Timestamp,
    ) -> Result<bool>;
    fn update_delegated_task_status(
        &self,
        task_id: TaskId,
        status: DelegatedTaskStatus,
        updated_at: Timestamp,
    ) -> Result<bool>;
    fn update_delegated_task_status_if_queued(
        &self,
        task_id: TaskId,
        status: DelegatedTaskStatus,
        updated_at: Timestamp,
    ) -> Result<bool>;
}

impl ProjectRepository for FilePersistence {
    fn accept_agent_message(
        &self,
        request_id: RequestId,
        draft: &AgentMessageDraft,
    ) -> Result<loom_core::AgentMessageRecord> {
        FilePersistence::accept_agent_message(self, request_id, draft)
    }
    fn begin_project_cancellation_cascade(
        &self,
        cascade: &ProjectCancellationCascadeRecord,
    ) -> Result<ProjectCancellationCascadeRecord> {
        FilePersistence::begin_project_cancellation_cascade(self, cascade)
    }
    fn claim_project_manager_wait(
        &self,
        wait_id: ProjectManagerWaitId,
        updated_at: Timestamp,
    ) -> Result<bool> {
        FilePersistence::claim_project_manager_wait(self, wait_id, updated_at)
    }
    fn complete_project_cancellation_cascade(
        &self,
        project_id: ProjectId,
        root_task_id: TaskId,
    ) -> Result<bool> {
        FilePersistence::complete_project_cancellation_cascade(self, project_id, root_task_id)
    }
    fn create_project_child(
        &self,
        request_id: RequestId,
        child_snapshot: &AgentSessionSnapshot,
        session_next_sequence: EventSequence,
        task: &DelegatedTaskRecord,
    ) -> Result<DelegatedTaskRecord> {
        FilePersistence::create_project_child(
            self,
            request_id,
            child_snapshot,
            session_next_sequence,
            task,
        )
    }
    fn create_project_child_with_worktree(
        &self,
        request_id: RequestId,
        child_snapshot: &AgentSessionSnapshot,
        session_next_sequence: EventSequence,
        task: &DelegatedTaskRecord,
        worktree: &ProjectWorktreeRecord,
    ) -> Result<DelegatedTaskRecord> {
        FilePersistence::create_project_child_with_worktree(
            self,
            request_id,
            child_snapshot,
            session_next_sequence,
            task,
            worktree,
        )
    }
    fn create_sub_project(
        &self,
        session: &AgentSessionSnapshot,
        parent_project_id: ProjectId,
        session_next_sequence: EventSequence,
    ) -> Result<()> {
        FilePersistence::create_sub_project(self, session, parent_project_id, session_next_sequence)
    }
    fn has_pending_project_cancellation_cascade(&self, project_id: ProjectId) -> Result<bool> {
        FilePersistence::has_pending_project_cancellation_cascade(self, project_id)
    }
    fn list_agent_messages(
        &self,
        project_id: ProjectId,
        session_id: AgentSessionId,
        after: u64,
        limit: usize,
    ) -> Result<Vec<loom_core::AgentMessageRecord>> {
        FilePersistence::list_agent_messages(self, project_id, session_id, after, limit)
    }
    fn list_pending_project_cancellation_cascades(
        &self,
    ) -> Result<Vec<ProjectCancellationCascadeRecord>> {
        FilePersistence::list_pending_project_cancellation_cascades(self)
    }
    fn list_project_tasks(&self, project_id: ProjectId) -> Result<Vec<DelegatedTaskRecord>> {
        FilePersistence::list_project_tasks(self, project_id)
    }
    fn list_project_manager_waits_by_child(
        &self,
        child_task_id: TaskId,
    ) -> Result<Vec<ProjectManagerWaitRecord>> {
        FilePersistence::list_project_manager_waits_by_child(self, child_task_id)
    }
    fn list_unfinished_project_manager_waits(&self) -> Result<Vec<ProjectManagerWaitRecord>> {
        FilePersistence::list_unfinished_project_manager_waits(self)
    }
    fn load_delegated_task(&self, task_id: TaskId) -> Result<Option<DelegatedTaskRecord>> {
        FilePersistence::load_delegated_task(self, task_id)
    }
    fn load_delegated_task_for_target(
        &self,
        target_session_id: AgentSessionId,
    ) -> Result<Option<DelegatedTaskRecord>> {
        FilePersistence::load_delegated_task_for_target(self, target_session_id)
    }
    fn load_agent_message_by_request(
        &self,
        request_id: RequestId,
    ) -> Result<Option<loom_core::AgentMessageRecord>> {
        FilePersistence::load_agent_message_by_request(self, request_id)
    }
    fn replace_archived_project_members(
        &self,
        root_session_id: AgentSessionId,
        members: &[(AgentSessionId, u8)],
    ) -> Result<()> {
        FilePersistence::replace_archived_project_members(self, root_session_id, members)
    }
    fn load_archived_project_members(
        &self,
        root_session_id: AgentSessionId,
    ) -> Result<Vec<(AgentSessionId, u8)>> {
        FilePersistence::load_archived_project_members(self, root_session_id)
    }
    fn clear_archived_project_members(&self, root_session_id: AgentSessionId) -> Result<()> {
        FilePersistence::clear_archived_project_members(self, root_session_id)
    }
    fn load_project_child_model_policy(
        &self,
        project_id: ProjectId,
    ) -> Result<loom_core::ProjectChildModelPolicy> {
        FilePersistence::load_project_child_model_policy(self, project_id)
    }
    fn replace_project_child_model_policy(
        &self,
        project_id: ProjectId,
        policy: &loom_core::ProjectChildModelPolicy,
    ) -> Result<()> {
        FilePersistence::replace_project_child_model_policy(self, project_id, policy)
    }
    fn load_project_child_by_request(
        &self,
        request_id: RequestId,
        expected_project_id: ProjectId,
        expected_requester: AgentSessionId,
        child_name: &str,
        spec: &DelegatedTaskSpec,
    ) -> Result<Option<DelegatedTaskRecord>> {
        FilePersistence::load_project_child_by_request(
            self,
            request_id,
            expected_project_id,
            expected_requester,
            child_name,
            spec,
        )
    }
    fn load_project_manager_wait(
        &self,
        wait_id: ProjectManagerWaitId,
    ) -> Result<Option<ProjectManagerWaitRecord>> {
        FilePersistence::load_project_manager_wait(self, wait_id)
    }
    fn load_project_task_result(
        &self,
        task_id: TaskId,
        target_session_id: AgentSessionId,
    ) -> Result<Option<loom_core::AgentMessageRecord>> {
        FilePersistence::load_project_task_result(self, task_id, target_session_id)
    }
    fn load_project_snapshot(&self, project_id: ProjectId) -> Result<Option<ProjectSnapshot>> {
        FilePersistence::load_project_snapshot(self, project_id)
    }
    fn load_project_snapshot_for_session(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Option<ProjectSnapshot>> {
        FilePersistence::load_project_snapshot_for_session(self, session_id)
    }
    fn export_project(&self, project_id: AgentSessionId) -> Result<crate::ProjectBundle> {
        FilePersistence::export_project(self, project_id)
    }
    fn import_project(
        &self,
        bundle: &crate::ProjectBundle,
        workspace_id: WorkspaceId,
    ) -> Result<crate::ProjectImportReport> {
        FilePersistence::import_project(self, bundle, workspace_id)
    }
    fn load_project_worktree_by_task(
        &self,
        task_id: TaskId,
    ) -> Result<Option<ProjectWorktreeRecord>> {
        FilePersistence::load_project_worktree_by_task(self, task_id)
    }
    fn load_session_projection_read(
        &self,
        session_id: AgentSessionId,
    ) -> Result<DurableSessionProjectionRead> {
        FilePersistence::load_session_projection_read(self, session_id)
    }
    fn load_session_projection_read_with_activity_limit(
        &self,
        session_id: AgentSessionId,
        activity_limit: Option<usize>,
    ) -> Result<DurableSessionProjectionRead> {
        FilePersistence::load_session_projection_read_with_activity_limit(
            self,
            session_id,
            activity_limit,
        )
    }
    fn load_run_activities_page(
        &self,
        run_id: RunId,
        before_timeline_ordinal: Option<u64>,
        limit: usize,
    ) -> Result<(Vec<AgentActivityRecord>, Option<u64>)> {
        FilePersistence::load_run_activities_page(self, run_id, before_timeline_ordinal, limit)
    }
    fn load_run_tool_activity(
        &self,
        run_id: RunId,
        tool_call_id: loom_core::ToolCallId,
    ) -> Result<Option<AgentActivityRecord>> {
        FilePersistence::load_run_tool_activity(self, run_id, tool_call_id)
    }
    fn save_project_worktree(&self, worktree: &ProjectWorktreeRecord) -> Result<()> {
        FilePersistence::save_project_worktree(self, worktree)
    }
    fn transition_project_manager_wait(
        &self,
        wait_id: ProjectManagerWaitId,
        expected_status: ProjectManagerWaitStatus,
        next_status: ProjectManagerWaitStatus,
        result_summary: Option<&str>,
        updated_at: Timestamp,
    ) -> Result<bool> {
        FilePersistence::transition_project_manager_wait(
            self,
            wait_id,
            expected_status,
            next_status,
            result_summary,
            updated_at,
        )
    }
    fn update_delegated_task_status(
        &self,
        task_id: TaskId,
        status: DelegatedTaskStatus,
        updated_at: Timestamp,
    ) -> Result<bool> {
        FilePersistence::update_delegated_task_status(self, task_id, status, updated_at)
    }
    fn update_delegated_task_status_if_queued(
        &self,
        task_id: TaskId,
        status: DelegatedTaskStatus,
        updated_at: Timestamp,
    ) -> Result<bool> {
        FilePersistence::update_delegated_task_status_if_queued(self, task_id, status, updated_at)
    }
}

impl<T: ProjectRepository + ?Sized> ProjectRepository for Arc<T> {
    fn accept_agent_message(
        &self,
        request_id: RequestId,
        draft: &AgentMessageDraft,
    ) -> Result<loom_core::AgentMessageRecord> {
        (**self).accept_agent_message(request_id, draft)
    }
    fn begin_project_cancellation_cascade(
        &self,
        cascade: &ProjectCancellationCascadeRecord,
    ) -> Result<ProjectCancellationCascadeRecord> {
        (**self).begin_project_cancellation_cascade(cascade)
    }
    fn claim_project_manager_wait(
        &self,
        wait_id: ProjectManagerWaitId,
        updated_at: Timestamp,
    ) -> Result<bool> {
        (**self).claim_project_manager_wait(wait_id, updated_at)
    }
    fn complete_project_cancellation_cascade(
        &self,
        project_id: ProjectId,
        root_task_id: TaskId,
    ) -> Result<bool> {
        (**self).complete_project_cancellation_cascade(project_id, root_task_id)
    }
    fn create_project_child(
        &self,
        request_id: RequestId,
        child_snapshot: &AgentSessionSnapshot,
        session_next_sequence: EventSequence,
        task: &DelegatedTaskRecord,
    ) -> Result<DelegatedTaskRecord> {
        (**self).create_project_child(request_id, child_snapshot, session_next_sequence, task)
    }
    fn create_project_child_with_worktree(
        &self,
        request_id: RequestId,
        child_snapshot: &AgentSessionSnapshot,
        session_next_sequence: EventSequence,
        task: &DelegatedTaskRecord,
        worktree: &ProjectWorktreeRecord,
    ) -> Result<DelegatedTaskRecord> {
        (**self).create_project_child_with_worktree(
            request_id,
            child_snapshot,
            session_next_sequence,
            task,
            worktree,
        )
    }
    fn create_sub_project(
        &self,
        session: &AgentSessionSnapshot,
        parent_project_id: ProjectId,
        session_next_sequence: EventSequence,
    ) -> Result<()> {
        (**self).create_sub_project(session, parent_project_id, session_next_sequence)
    }
    fn has_pending_project_cancellation_cascade(&self, project_id: ProjectId) -> Result<bool> {
        (**self).has_pending_project_cancellation_cascade(project_id)
    }
    fn list_agent_messages(
        &self,
        project_id: ProjectId,
        session_id: AgentSessionId,
        after: u64,
        limit: usize,
    ) -> Result<Vec<loom_core::AgentMessageRecord>> {
        (**self).list_agent_messages(project_id, session_id, after, limit)
    }
    fn list_pending_project_cancellation_cascades(
        &self,
    ) -> Result<Vec<ProjectCancellationCascadeRecord>> {
        (**self).list_pending_project_cancellation_cascades()
    }
    fn list_project_tasks(&self, project_id: ProjectId) -> Result<Vec<DelegatedTaskRecord>> {
        (**self).list_project_tasks(project_id)
    }
    fn list_project_manager_waits_by_child(
        &self,
        child_task_id: TaskId,
    ) -> Result<Vec<ProjectManagerWaitRecord>> {
        (**self).list_project_manager_waits_by_child(child_task_id)
    }
    fn list_unfinished_project_manager_waits(&self) -> Result<Vec<ProjectManagerWaitRecord>> {
        (**self).list_unfinished_project_manager_waits()
    }
    fn load_delegated_task(&self, task_id: TaskId) -> Result<Option<DelegatedTaskRecord>> {
        (**self).load_delegated_task(task_id)
    }
    fn load_delegated_task_for_target(
        &self,
        target_session_id: AgentSessionId,
    ) -> Result<Option<DelegatedTaskRecord>> {
        (**self).load_delegated_task_for_target(target_session_id)
    }
    fn load_agent_message_by_request(
        &self,
        request_id: RequestId,
    ) -> Result<Option<loom_core::AgentMessageRecord>> {
        (**self).load_agent_message_by_request(request_id)
    }
    fn replace_archived_project_members(
        &self,
        root_session_id: AgentSessionId,
        members: &[(AgentSessionId, u8)],
    ) -> Result<()> {
        (**self).replace_archived_project_members(root_session_id, members)
    }
    fn load_archived_project_members(
        &self,
        root_session_id: AgentSessionId,
    ) -> Result<Vec<(AgentSessionId, u8)>> {
        (**self).load_archived_project_members(root_session_id)
    }
    fn clear_archived_project_members(&self, root_session_id: AgentSessionId) -> Result<()> {
        (**self).clear_archived_project_members(root_session_id)
    }
    fn load_project_child_model_policy(
        &self,
        project_id: ProjectId,
    ) -> Result<loom_core::ProjectChildModelPolicy> {
        (**self).load_project_child_model_policy(project_id)
    }
    fn replace_project_child_model_policy(
        &self,
        project_id: ProjectId,
        policy: &loom_core::ProjectChildModelPolicy,
    ) -> Result<()> {
        (**self).replace_project_child_model_policy(project_id, policy)
    }
    fn load_project_child_by_request(
        &self,
        request_id: RequestId,
        expected_project_id: ProjectId,
        expected_requester: AgentSessionId,
        child_name: &str,
        spec: &DelegatedTaskSpec,
    ) -> Result<Option<DelegatedTaskRecord>> {
        (**self).load_project_child_by_request(
            request_id,
            expected_project_id,
            expected_requester,
            child_name,
            spec,
        )
    }
    fn load_project_manager_wait(
        &self,
        wait_id: ProjectManagerWaitId,
    ) -> Result<Option<ProjectManagerWaitRecord>> {
        (**self).load_project_manager_wait(wait_id)
    }
    fn load_project_task_result(
        &self,
        task_id: TaskId,
        target_session_id: AgentSessionId,
    ) -> Result<Option<loom_core::AgentMessageRecord>> {
        (**self).load_project_task_result(task_id, target_session_id)
    }
    fn load_project_snapshot(&self, project_id: ProjectId) -> Result<Option<ProjectSnapshot>> {
        (**self).load_project_snapshot(project_id)
    }
    fn load_project_snapshot_for_session(
        &self,
        session_id: AgentSessionId,
    ) -> Result<Option<ProjectSnapshot>> {
        (**self).load_project_snapshot_for_session(session_id)
    }
    fn export_project(&self, project_id: AgentSessionId) -> Result<crate::ProjectBundle> {
        (**self).export_project(project_id)
    }
    fn import_project(
        &self,
        bundle: &crate::ProjectBundle,
        workspace_id: WorkspaceId,
    ) -> Result<crate::ProjectImportReport> {
        (**self).import_project(bundle, workspace_id)
    }
    fn load_project_worktree_by_task(
        &self,
        task_id: TaskId,
    ) -> Result<Option<ProjectWorktreeRecord>> {
        (**self).load_project_worktree_by_task(task_id)
    }
    fn load_session_projection_read(
        &self,
        session_id: AgentSessionId,
    ) -> Result<DurableSessionProjectionRead> {
        (**self).load_session_projection_read(session_id)
    }
    fn load_session_projection_read_with_activity_limit(
        &self,
        session_id: AgentSessionId,
        activity_limit: Option<usize>,
    ) -> Result<DurableSessionProjectionRead> {
        (**self).load_session_projection_read_with_activity_limit(session_id, activity_limit)
    }
    fn load_run_activities_page(
        &self,
        run_id: RunId,
        before_timeline_ordinal: Option<u64>,
        limit: usize,
    ) -> Result<(Vec<AgentActivityRecord>, Option<u64>)> {
        (**self).load_run_activities_page(run_id, before_timeline_ordinal, limit)
    }
    fn load_run_tool_activity(
        &self,
        run_id: RunId,
        tool_call_id: loom_core::ToolCallId,
    ) -> Result<Option<AgentActivityRecord>> {
        (**self).load_run_tool_activity(run_id, tool_call_id)
    }
    fn save_project_worktree(&self, worktree: &ProjectWorktreeRecord) -> Result<()> {
        (**self).save_project_worktree(worktree)
    }
    fn transition_project_manager_wait(
        &self,
        wait_id: ProjectManagerWaitId,
        expected_status: ProjectManagerWaitStatus,
        next_status: ProjectManagerWaitStatus,
        result_summary: Option<&str>,
        updated_at: Timestamp,
    ) -> Result<bool> {
        (**self).transition_project_manager_wait(
            wait_id,
            expected_status,
            next_status,
            result_summary,
            updated_at,
        )
    }
    fn update_delegated_task_status(
        &self,
        task_id: TaskId,
        status: DelegatedTaskStatus,
        updated_at: Timestamp,
    ) -> Result<bool> {
        (**self).update_delegated_task_status(task_id, status, updated_at)
    }
    fn update_delegated_task_status_if_queued(
        &self,
        task_id: TaskId,
        status: DelegatedTaskStatus,
        updated_at: Timestamp,
    ) -> Result<bool> {
        (**self).update_delegated_task_status_if_queued(task_id, status, updated_at)
    }
}

pub trait FleetRepository: Send + Sync {
    fn load_fleet_state(&self) -> Result<Option<(loom_core::WorkerId, loom_core::FleetState)>>;
    fn save_fleet_state(
        &self,
        local_worker_id: loom_core::WorkerId,
        state: &loom_core::FleetState,
    ) -> Result<()>;
    fn save_fleet_enrollment(&self, record: &loom_core::FleetEnrollmentRecord) -> Result<()>;
    fn consume_fleet_enrollment(
        &self,
        code_sha256: &[u8; 32],
        now: Timestamp,
    ) -> Result<Option<loom_core::FleetEnrollmentRecord>>;
    fn prune_expired_fleet_enrollments(&self, now: Timestamp) -> Result<usize>;
}

impl FleetRepository for FilePersistence {
    fn load_fleet_state(&self) -> Result<Option<(loom_core::WorkerId, loom_core::FleetState)>> {
        FilePersistence::load_fleet_state(self)
    }
    fn save_fleet_state(
        &self,
        local_worker_id: loom_core::WorkerId,
        state: &loom_core::FleetState,
    ) -> Result<()> {
        FilePersistence::save_fleet_state(self, local_worker_id, state)
    }
    fn save_fleet_enrollment(&self, record: &loom_core::FleetEnrollmentRecord) -> Result<()> {
        FilePersistence::save_fleet_enrollment(self, record)
    }
    fn consume_fleet_enrollment(
        &self,
        code_sha256: &[u8; 32],
        now: Timestamp,
    ) -> Result<Option<loom_core::FleetEnrollmentRecord>> {
        FilePersistence::consume_fleet_enrollment(self, code_sha256, now)
    }
    fn prune_expired_fleet_enrollments(&self, now: Timestamp) -> Result<usize> {
        FilePersistence::prune_expired_fleet_enrollments(self, now)
    }
}

impl<T: FleetRepository + ?Sized> FleetRepository for Arc<T> {
    fn load_fleet_state(&self) -> Result<Option<(loom_core::WorkerId, loom_core::FleetState)>> {
        (**self).load_fleet_state()
    }
    fn save_fleet_state(
        &self,
        local_worker_id: loom_core::WorkerId,
        state: &loom_core::FleetState,
    ) -> Result<()> {
        (**self).save_fleet_state(local_worker_id, state)
    }
    fn save_fleet_enrollment(&self, record: &loom_core::FleetEnrollmentRecord) -> Result<()> {
        (**self).save_fleet_enrollment(record)
    }
    fn consume_fleet_enrollment(
        &self,
        code_sha256: &[u8; 32],
        now: Timestamp,
    ) -> Result<Option<loom_core::FleetEnrollmentRecord>> {
        (**self).consume_fleet_enrollment(code_sha256, now)
    }
    fn prune_expired_fleet_enrollments(&self, now: Timestamp) -> Result<usize> {
        (**self).prune_expired_fleet_enrollments(now)
    }
}

pub trait Persistence:
    CatalogRepository
    + SessionRepository
    + RunRepository
    + FilesystemRepository
    + FeedRepository
    + ProjectRepository
    + FleetRepository
{
}
impl<
    T: CatalogRepository
        + SessionRepository
        + RunRepository
        + FilesystemRepository
        + FeedRepository
        + ProjectRepository
        + FleetRepository,
> Persistence for T
{
}
