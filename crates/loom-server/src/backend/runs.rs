use super::*;

impl InProcessBackend {
    /// Journals one agent event and keeps the session state in step with it.
    pub(crate) fn record_agent_event(
        self: &Arc<Self>,
        session_id: AgentSessionId,
        event: AgentEvent,
    ) -> Result<()> {
        let state = session_state_for_event(&event);
        self.journal()?.append_agent(session_id, event);
        if let Some(state) = state {
            let current = self.sessions()?.get(session_id)?.state;
            if current != state {
                let (_, record) = self.sessions()?.transition(session_id, state)?;
                self.journal()?.append_session(record);
            }
        }
        Ok(())
    }

    pub(crate) fn notify_run_settled(&self) {
        let mut seq = self
            .run_settled_signal
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *seq = seq.wrapping_add(1);
        self.run_settled_signal.1.notify_all();
    }

    pub(crate) fn after_run_checkpoint(self: &Arc<Self>, handle: &RunHandle) -> Result<()> {
        let state = handle.state().run.state;
        let session_id = handle.session_id;
        let session_state = session_state_for_run_state(state);
        if !project_agent_slot_released(session_state) {
            return Ok(());
        }
        self.notify_run_settled();
        self.update_project_task_for_session_state(session_id, session_state)?;
        self.acp_mcp.notify_waiters();
        if self.shutting_down.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.reconcile_project_tasks_and_resume_queued(false)?;
        self.notify_parent_of_child_activity(session_id)
    }

    /// Observer installed on every runtime so events are journaled as they are
    /// produced rather than after the run finishes.
    pub(crate) fn run_observer(
        self: &Arc<Self>,
        handle: Weak<RunHandle>,
        session_id: AgentSessionId,
    ) -> AgentEventObserver {
        let backend = Arc::downgrade(self);
        Arc::new(move |event: &AgentEvent| {
            let Some(backend) = backend.upgrade() else {
                return;
            };
            let handle = handle.upgrade();
            // Keep journal append and cached-state/dirty-activity application
            // indivisible relative to a durable worker checkpoint.
            let _event_guard = handle.as_ref().map(|handle| {
                handle
                    .event_gate
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
            });
            let fragment_result = match (event, backend.persistence.as_ref(), handle.as_ref()) {
                (
                    AgentEvent::AssistantMessageDelta { text, .. },
                    Some(persistence),
                    Some(handle),
                ) => handle.append_message_delta(persistence, text),
                (AgentEvent::RunCompleted { .. }, Some(persistence), Some(handle)) => {
                    handle.flush_message_fragments(persistence)
                }
                _ => Ok(()),
            };
            let recorded = fragment_result
                .and_then(|()| backend.record_agent_event(session_id, event.clone()));
            if let Some(handle) = handle.as_ref() {
                handle.apply_event(event);
                if let Err(error) = recorded {
                    handle.record_failure(error);
                }
                // Then choose a project title for the work that was just
                // recorded. This runs after the event was applied so the plan
                // and goal the run holds are the ones the event produced, and
                // it reads them from the cached state instead of the runtime,
                // whose lock the run loop already holds.
                match event {
                    AgentEvent::UsageLimitsReported { limits, .. } => {
                        backend.record_usage_limits(&handle.state().run.model, limits);
                    }
                    AgentEvent::PlanProposed { plan, .. } => {
                        let goal = handle.state().run.task;
                        backend.maybe_auto_title(session_id, plan.title.as_deref(), &goal);
                    }
                    AgentEvent::RunCompleted { .. } => {
                        // A run that proposed a title already named its project,
                        // so the heuristic only covers runs that never proposed
                        // a plan and never overwrites a model title.
                        let state = handle.state();
                        if state.plan.title.is_none() {
                            backend.maybe_auto_title(session_id, None, &state.run.task);
                        }
                    }
                    _ => {}
                }
            }
        })
    }

    /// Keeps the limits a run's provider reported, so a client sees them
    /// before the next run. They reach the database with the next state save.
    pub(crate) fn record_usage_limits(&self, model: &ModelId, limits: &loom_model::UsageLimits) {
        let recorded = self
            .providers
            .provider_id_for_model(model)
            .and_then(|provider_id| {
                self.providers
                    .record_usage_limits(provider_id, limits.clone())
            });
        if let Err(error) = recorded {
            log::warn!(
                "could not keep the usage limits reported for model '{}': {}",
                model.as_str(),
                error.message
            );
        }
    }

    /// Wraps a runtime in a handle and attaches the journaling observer.
    pub(crate) fn register_runtime(self: &Arc<Self>, mut runtime: AgentRuntime) -> Arc<RunHandle> {
        let session_id = runtime.session_id();
        Arc::new_cyclic(|weak: &Weak<RunHandle>| {
            runtime.set_event_observer(self.run_observer(weak.clone(), session_id));
            RunHandle::new(runtime)
        })
    }

    /// Settles a run whose admission deadline elapsed before it got a slot.
    /// Records the real admission error as a failed run instead of a user
    /// cancellation, so the transcript and session state say why.
    pub(crate) fn settle_rejected_run(self: &Arc<Self>, handle: &Arc<RunHandle>, error: LoomError) {
        log::warn!("could not admit run {}: {}", handle.run_id, error.message);
        handle.record_failure(error.clone());
        if let Ok(mut runtime) = handle.try_runtime() {
            if let Err(publish_error) = runtime.fail(error.message.clone()) {
                handle.record_failure(publish_error);
            }
            handle.refresh(&runtime);
        }
        if let Err(persist_error) = self.persist_worker_state() {
            handle.record_failure(persist_error);
        }
        handle.set_running(false);
    }

    /// Resolves how long a fresh run for this session may wait for a free
    /// concurrency slot, using the workspace's configured queue timeout.
    pub(crate) fn run_admission_timeout(&self, session_id: AgentSessionId) -> std::time::Duration {
        let workspace_id = self
            .sessions()
            .ok()
            .and_then(|sessions| sessions.get(session_id).ok())
            .map(|session| session.workspace_id);
        let seconds = workspace_id
            .and_then(|workspace_id| {
                self.workspace_configs().ok().and_then(|configs| {
                    configs
                        .get(&workspace_id)
                        .map(|config| config.run_admission_timeout_secs)
                })
            })
            .unwrap_or(loom_protocol::DEFAULT_RUN_ADMISSION_TIMEOUT_SECS);
        std::time::Duration::from_secs(u64::from(seconds.max(1)))
    }

    /// Drives a registered run on the bounded run executor so the request
    /// handler returns as soon as the run is registered. A run no longer owns a
    /// dedicated OS thread: at most `DEFAULT_MAX_CONCURRENT_RUNS` runs execute
    /// at once and excess runs wait for a slot.
    pub(crate) fn spawn_run_worker(self: &Arc<Self>, handle: Arc<RunHandle>) -> Result<()> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(LoomError::conflict("backend is shutting down"));
        }
        handle.join_worker()?;
        handle.set_running(true);
        let backend = Arc::clone(self);
        let reject_backend = Arc::clone(self);
        let task_handle = Arc::clone(&handle);
        let reject_handle = Arc::clone(&handle);
        let run_id = handle.run_id;
        let admission_timeout = self.run_admission_timeout(handle.session_id);
        let worker = self.run_executor.spawn_bounded(
            format!("loom-run-{run_id}"),
            admission_timeout,
            move || {
                if let Err(error) = backend.wait_for_run_memory_headroom(run_id, admission_timeout) {
                    backend.settle_rejected_run(&task_handle, error);
                    return;
                }
                let flusher_stop = Arc::new(AtomicBool::new(false));
                let fragment_flusher = backend.persistence.clone().map(|persistence| {
                    let handle = Arc::downgrade(&task_handle);
                    let stop = Arc::clone(&flusher_stop);
                    backend.run_executor.spawn_blocking(
                        format!("loom-run-{run_id}-fragments"),
                        move || {
                            RunHandle::flush_message_fragments_until_stopped(
                                handle,
                                persistence,
                                stop,
                            )
                        },
                    )
                });
                let mut owns_running = true;
                let mut persisted_state = false;
                loop {
                    let delivered = if let Some(persistence) = backend.persistence.as_ref() {
                        let mut runtime = task_handle
                            .runtime
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        // This is the run's safe model-turn boundary: the inbox,
                        // queued directions, and owed child-finish notices are
                        // appended here and nowhere else, so no turn can land
                        // between an assistant tool call and its result.
                        let project = deliver_project_agent_messages(persistence, &mut runtime);
                        task_handle.apply_discard_directions(&mut runtime);
                        let directions = deliver_queued_run_directions(persistence, &mut runtime);
                        let notices = deliver_project_child_notices(persistence, &mut runtime);
                        let mut delivered = false;
                        for result in [project, directions, notices] {
                            match result {
                                Ok(true) => delivered = true,
                                Ok(false) => {}
                                Err(error) => {
                                    task_handle.record_failure(error);
                                    break;
                                }
                            }
                        }
                        if delivered {
                            task_handle.refresh(&runtime);
                        }
                        delivered
                    } else {
                        false
                    };
                    if task_handle.failure().is_some() {
                        break;
                    }
                    if delivered && let Err(error) = backend.persist_run_checkpoint(&task_handle) {
                        task_handle.record_failure(error);
                        break;
                    }
                    // A provider replacement accepted while a turn was in
                    // flight takes effect here, before the next request is
                    // assembled, so a replaced API key is used by this run.
                    // It is applied before a queued model switch, which then
                    // resolves its own provider from the current
                    // configuration.
                    if let Some(provider) = task_handle.take_provider_replacement() {
                        let current_model = task_handle.snapshot().model;
                        if provider.descriptor().id == current_model {
                            let mut runtime = task_handle
                                .runtime
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner);
                            if let Err(error) = runtime.replace_provider(provider) {
                                task_handle.record_failure(error);
                                break;
                            }
                        } else {
                            // The run moved to another model after the
                            // replacement was queued, and that model's provider
                            // is resolved from the current configuration when
                            // the switch is applied.
                            log::info!(
                                "run {run_id} dropped a queued provider replacement for model {} because the run model is {}",
                                provider.descriptor().id.as_str(),
                                current_model.as_str()
                            );
                        }
                    }
                    // A model switch accepted while the previous turn was in
                    // flight takes effect here, before the next request is
                    // assembled from the provider.
                    if let Some(switch) = task_handle.take_model_switch() {
                        let PendingModelSwitch {
                            model,
                            provider,
                            pin,
                            input_cost_micros_per_1k,
                            output_cost_micros_per_1k,
                        } = switch;
                        let applied = (|| -> Result<bool> {
                            let mut runtime = task_handle
                                .runtime
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner);
                            let changed = runtime.set_model(
                                model.clone(),
                                provider,
                                input_cost_micros_per_1k,
                                output_cost_micros_per_1k,
                            )?;
                            task_handle.refresh(&runtime);
                            Ok(changed)
                        })();
                        match applied {
                            Ok(true) => {
                                if let Err(error) =
                                    backend.pin_run_credential(task_handle.run_id, pin)
                                {
                                    task_handle.record_failure(error);
                                    break;
                                }
                                let event = AgentEvent::ModelChanged {
                                    run_id: task_handle.run_id,
                                    model,
                                };
                                if let Err(error) =
                                    backend.record_agent_event(task_handle.session_id, event)
                                {
                                    task_handle.record_failure(error);
                                    break;
                                }
                            }
                            Ok(false) => {}
                            Err(error) => {
                                task_handle.record_failure(error);
                                break;
                            }
                        }
                    }
                    let progress = {
                        let mut runtime = task_handle
                            .runtime
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        // Re-read the GitHub credentials, write grant, and
                        // repository-access fact each step so settings toggled
                        // while a run is registered (for example while it waits
                        // for user input) take effect instead of keeping the
                        // values captured at run start.
                        runtime.set_github_access(
                            backend.providers.github_account_token().ok(),
                            backend.providers.github_write_access(),
                            backend.providers.github_repository_token().is_ok(),
                        );
                        // The session owns the goal, so a goal set or replaced
                        // while this run is registered reaches its next model
                        // turn instead of waiting for a new run.
                        if let Ok(sessions) = backend.sessions()
                            && let Ok(session) = sessions.get(task_handle.session_id)
                        {
                            runtime.set_goal(session.goal.clone());
                        }
                        let progress = runtime.run_step();
                        task_handle.refresh(&runtime);
                        progress
                    };
                    if task_handle.failure().is_some() {
                        break;
                    }
                    match progress {
                        Ok(progress) => {
                            if let Some(persistence) = backend.persistence.as_ref()
                                && let Err(error) = task_handle.flush_message_fragments(persistence)
                            {
                                task_handle.record_failure(error);
                                break;
                            }
                            if let Err(error) = backend.persist_run_checkpoint(&task_handle) {
                                task_handle.record_failure(error);
                                break;
                            }
                            if let Err(error) = backend.after_run_checkpoint(&task_handle) {
                                task_handle.record_failure(error);
                                break;
                            }
                            if !progress.continues {
                                // One line per stop, naming the same reason the
                                // project tools report and the tool call the run
                                // stopped at, so reading the log and reading the
                                // manager's tool output agree.
                                let state = task_handle.state();
                                log_parked_run(
                                    run_id,
                                    task_handle.session_id,
                                    &ProjectChildParkEvidence::from_runtime_state(&state),
                                    parked_run_last_tool_call(
                                        state.last_failed_call.as_ref(),
                                        state.pending_approval.as_ref(),
                                        state.pending_tool_execution.as_ref(),
                                    ),
                                );
                                // A direction queued as the run stopped (for
                                // example while it was asking for input) is
                                // delivered here so it is not stranded until
                                // an unrelated resume.
                                let delivered = if let Some(persistence) =
                                    backend.persistence.as_ref()
                                {
                                    let mut runtime = task_handle
                                        .runtime
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner);
                                    task_handle.apply_discard_directions(&mut runtime);
                                    match deliver_queued_run_directions(persistence, &mut runtime) {
                                        Ok(delivered) => {
                                            if delivered {
                                                task_handle.refresh(&runtime);
                                            }
                                            delivered
                                        }
                                        Err(error) => {
                                            task_handle.record_failure(error);
                                            false
                                        }
                                    }
                                } else {
                                    false
                                };
                                if delivered {
                                    if let Err(error) = backend.persist_run_checkpoint(&task_handle)
                                    {
                                        task_handle.record_failure(error);
                                        break;
                                    }
                                    if let Err(error) = backend.after_run_checkpoint(&task_handle) {
                                        task_handle.record_failure(error);
                                        break;
                                    }
                                    continue;
                                }
                                if let Err(error) = backend.persist_worker_state() {
                                    task_handle.record_failure(error);
                                    break;
                                }
                                persisted_state = true;
                                // Release `running` before re-checking SQLite for
                                // a direction enqueued during `persist_worker_state`.
                                // Paired with `send_agent_message` (enqueue then
                                // `try_claim_running`), either this worker sees the
                                // row and reclaims `running`, or `send_agent_message`
                                // claims delivery and joins this thread cleanly.
                                task_handle.set_running(false);
                                owns_running = false;
                                if !backend.shutting_down.load(Ordering::SeqCst)
                                    && task_handle.failure().is_none()
                                    && let Some(persistence) = backend.persistence.as_ref()
                                {
                                    let delivered_seq =
                                        task_handle.state().last_queued_direction_sequence;
                                    let has_queued = persistence
                                        .list_run_directions(run_id, delivered_seq, 1)
                                        .map(|rows| !rows.is_empty())
                                        .unwrap_or(false);
                                    if has_queued && task_handle.try_claim_running() {
                                        owns_running = true;
                                        let delivered = {
                                            let mut runtime = task_handle
                                                .runtime
                                                .lock()
                                                .unwrap_or_else(PoisonError::into_inner);
                                            task_handle.apply_discard_directions(&mut runtime);
                                            match deliver_queued_run_directions(
                                                persistence,
                                                &mut runtime,
                                            ) {
                                                Ok(delivered) => {
                                                    if delivered {
                                                        task_handle.refresh(&runtime);
                                                    }
                                                    delivered
                                                }
                                                Err(error) => {
                                                    task_handle.record_failure(error);
                                                    false
                                                }
                                            }
                                        };
                                        if delivered {
                                            if let Err(error) =
                                                backend.persist_run_checkpoint(&task_handle)
                                            {
                                                task_handle.record_failure(error);
                                                break;
                                            }
                                            if let Err(error) =
                                                backend.after_run_checkpoint(&task_handle)
                                            {
                                                task_handle.record_failure(error);
                                                break;
                                            }
                                            persisted_state = false;
                                            continue;
                                        }
                                        task_handle.set_running(false);
                                        owns_running = false;
                                    }
                                }
                                break;
                            }
                        }
                        Err(error) => {
                            let flush_error =
                                backend.persistence.as_ref().and_then(|persistence| {
                                    task_handle.flush_message_fragments(persistence).err()
                                });
                            task_handle.record_failure(flush_error.unwrap_or(error));
                            break;
                        }
                    }
                }
                if !persisted_state && let Err(error) = backend.persist_worker_state() {
                    task_handle.record_failure(error);
                }
                if owns_running {
                    task_handle.set_running(false);
                }
                flusher_stop.store(true, Ordering::Release);
                task_handle.fragment_wake.notify_all();
                if let Some(flusher) = fragment_flusher {
                    flusher.wait();
                    if let Some(message) = flusher.failure() {
                        log::error!("run {run_id} message fragment flusher panicked: {message}");
                    }
                }
            },
            move |error| reject_backend.settle_rejected_run(&reject_handle, error),
        );
        *handle.worker.lock().unwrap_or_else(PoisonError::into_inner) = Some(worker);
        Ok(())
    }

    /// Waits for host available RAM to meet `LOOM_MIN_AVAILABLE_MEMORY_MB`
    /// before starting a concurrent run. Reclaims idle Loom runtimes first so
    /// cached state does not falsely trigger deferral.
    pub(crate) fn wait_for_run_memory_headroom(
        &self,
        run_id: loom_core::RunId,
        timeout: std::time::Duration,
    ) -> Result<()> {
        let Some(min_bytes) = configured_min_available_memory_bytes() else {
            return Ok(());
        };
        let deadline = Instant::now() + timeout;
        let mut evicted_once = false;
        loop {
            let observed_seq = *self
                .run_settled_signal
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if self.shutting_down.load(Ordering::SeqCst) {
                return Err(LoomError::conflict("backend is shutting down"));
            }
            // Only gate when at least one other run is already active so a lone
            // run on a small host is never deadlocked waiting on itself.
            if self.active_runs() <= 1 {
                return Ok(());
            }
            let available = self
                .resource_monitor
                .lock()
                .ok()
                .and_then(|mut monitor| monitor.available_memory_bytes());
            let Some(available) = available else {
                return Ok(());
            };
            if available >= min_bytes {
                return Ok(());
            }
            if !evicted_once {
                evicted_once = true;
                let evicted_harnesses =
                    loom_providers::evict_idle_harness_processes(Duration::ZERO);
                let (runs, filesystems) =
                    self.evict_idle_resources(Duration::ZERO).unwrap_or((0, 0));
                if runs > 0 || filesystems > 0 || evicted_harnesses > 0 {
                    log::info!(
                        "[loom-server] memory pressure before run {run_id}: evicted {runs} idle run(s), {filesystems} filesystem(s), and {evicted_harnesses} harness subprocess(es)"
                    );
                    continue;
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(LoomError::new(
                    ErrorCode::ProviderUnavailable,
                    format!(
                        "deferred run {run_id}: host available memory ({} MiB) stayed below {} MiB threshold",
                        available / (1024 * 1024),
                        min_bytes / (1024 * 1024)
                    ),
                    true,
                ));
            }
            let guard = self
                .run_settled_signal
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if *guard == observed_seq {
                let _ = self
                    .run_settled_signal
                    .1
                    .wait_timeout(guard, remaining.min(Duration::from_millis(250)));
            }
        }
    }
}

/// Environment variable setting the minimum available host RAM (in MiB, or a
/// byte suffix like `512M` / `1G`) required before admitting an additional
/// concurrent run.
pub const MIN_AVAILABLE_MEMORY_MB_ENV: &str = "LOOM_MIN_AVAILABLE_MEMORY_MB";

pub(crate) fn parse_min_available_memory_bytes(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.chars().all(|ch| ch.is_ascii_digit()) {
        let mb = trimmed.parse::<u64>().ok()?;
        return (mb > 0).then(|| mb.saturating_mul(1024 * 1024));
    }
    loom_core::parse_memory_limit_bytes(trimmed)
}

fn configured_min_available_memory_bytes() -> Option<u64> {
    let raw = std::env::var(MIN_AVAILABLE_MEMORY_MB_ENV).ok()?;
    parse_min_available_memory_bytes(&raw)
}

/// The tool call a parked run names, or `None` when it has no call to name.
///
/// The failed step is named first because it is the step the run stopped at; a
/// run waiting on an approval, or on a tool execution that was interrupted,
/// names that call instead.
pub(crate) fn parked_run_last_tool_call<'a>(
    last_failed_call: Option<&'a ToolCall>,
    pending_approval: Option<&'a ToolCall>,
    pending_tool_execution: Option<&'a ToolCall>,
) -> Option<&'a str> {
    last_failed_call
        .or(pending_approval)
        .or(pending_tool_execution)
        .map(|call| call.name.as_str())
}

/// Logs one line for a run that is parked, naming the run, its session, the
/// state it is parked in, the reason the project tools report, and the last tool
/// call.
///
/// The run worker's stop path and the backend restore path both park runs; one
/// helper keeps their lines identical, so reading the log and reading the
/// manager's tool output agree. A run with no tool call to name logs `none`.
pub(crate) fn log_parked_run(
    run_id: loom_core::RunId,
    session_id: AgentSessionId,
    evidence: &ProjectChildParkEvidence,
    last_tool_call: Option<&str>,
) {
    if let Some(reason) = project_child_pause_reason(evidence) {
        log::info!(
            "run {run_id} in session {session_id} stopped in state {:?}: {}; last tool call: {}",
            evidence.run_state,
            reason.summary(),
            last_tool_call.unwrap_or("none")
        );
    }
}
