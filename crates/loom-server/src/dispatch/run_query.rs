use super::*;

impl InProcessConnection {
    pub(super) fn run_query_dispatch(
        &self,
        request: ClientRequest,
        _request_id: RequestId,
    ) -> Result<ServerResponse> {
        match request {
            ClientRequest::Run(RunRequest::GetAgentRun { run_id }) => Ok(ServerResponse::Run(
                RunResponse::AgentRun(self.run_summary(run_id)?.snapshot),
            )),
            ClientRequest::Run(RunRequest::GetAgentRunMessagePage {
                run_id,
                before_ordinal,
                limit,
            }) => Ok(ServerResponse::Run(RunResponse::AgentRunMessagePage {
                run_id,
                messages: self.run_message_page(run_id, before_ordinal, limit)?,
            })),
            ClientRequest::Run(RunRequest::GetAgentRunTranscriptPage {
                run_id,
                before_ordinal,
                limit,
                activity_detail,
            }) => {
                let (mut messages, next_before, has_older) =
                    self.run_transcript_page(run_id, before_ordinal, limit)?;
                project_transcript_messages(&mut messages, activity_detail);
                Ok(ServerResponse::Run(RunResponse::AgentRunTranscriptPage {
                    run_id,
                    messages,
                    next_before,
                    has_older,
                }))
            }
            ClientRequest::Run(RunRequest::GetAgentRunActivityPage {
                run_id,
                before_timeline_ordinal,
                limit,
                activity_detail,
            }) => {
                if !(1..=MAX_AGENT_RUN_ACTIVITY_PAGE_SIZE).contains(&limit) {
                    return Err(LoomError::invalid_request(format!(
                        "activity page size must be between 1 and {MAX_AGENT_RUN_ACTIVITY_PAGE_SIZE}"
                    )));
                }
                let live_handle = self.backend.runs()?.get(&run_id).cloned();
                let (mut activities, older_before) = if let Some(handle) = live_handle {
                    newest_activities(
                        handle.snapshot_projection(false).activities,
                        Some(before_timeline_ordinal),
                        limit as usize,
                    )
                } else if let Some(persistence) = &self.backend.persistence {
                    // Verify the run exists and belongs to a readable session before reading.
                    let _ = self.run_summary(run_id)?;
                    persistence.load_run_activities_page(
                        run_id,
                        Some(before_timeline_ordinal),
                        limit as usize,
                    )?
                } else {
                    let projection = self.run_snapshot_projection(run_id)?;
                    newest_activities(
                        projection.activities,
                        Some(before_timeline_ordinal),
                        limit as usize,
                    )
                };
                project_activities(&mut activities, activity_detail);
                Ok(ServerResponse::Run(RunResponse::AgentRunActivityPage {
                    run_id,
                    activities,
                    older_before,
                }))
            }
            ClientRequest::Run(RunRequest::GetAgentRunToolActivity {
                run_id,
                tool_call_id,
            }) => {
                let live_handle = self.backend.runs()?.get(&run_id).cloned();
                let activity = if let Some(handle) = live_handle {
                    handle
                        .snapshot_projection(false)
                        .activities
                        .into_iter()
                        .rev()
                        .find(|activity| activity_tool_call(activity) == Some(tool_call_id))
                        .map(Box::new)
                } else if let Some(persistence) = &self.backend.persistence {
                    let _ = self.run_summary(run_id)?;
                    persistence
                        .load_run_tool_activity(run_id, tool_call_id)?
                        .map(Box::new)
                } else {
                    self.run_snapshot_projection(run_id)?
                        .activities
                        .into_iter()
                        .rev()
                        .find(|activity| activity_tool_call(activity) == Some(tool_call_id))
                        .map(Box::new)
                };
                Ok(ServerResponse::Run(RunResponse::AgentRunToolActivity {
                    run_id,
                    tool_call_id,
                    activity,
                }))
            }
            ClientRequest::Run(RunRequest::GetAgentRunMessageContentRange {
                run_id,
                message_ordinal,
                byte_offset,
                length,
            }) => Ok(ServerResponse::Run(
                RunResponse::AgentRunMessageContentRange {
                    run_id,
                    message_ordinal,
                    byte_offset,
                    content: self.run_message_content_range(
                        run_id,
                        message_ordinal,
                        byte_offset,
                        length,
                    )?,
                },
            )),
            ClientRequest::Run(RunRequest::GetAgentRunSnapshot {
                run_id,
                activity_detail,
            }) => {
                let mut projection = self.run_snapshot_projection(run_id)?;
                project_run_projection(&mut projection, activity_detail);
                Ok(ServerResponse::Run(RunResponse::AgentRunSnapshot(
                    Box::new(projection),
                )))
            }
            ClientRequest::Run(RunRequest::GetRunCheckpoint { run_id }) => {
                let (session_id, checkpoint_id) = {
                    let handle = self.run_handle(run_id)?;
                    let session = self.backend.sessions()?.get(handle.session_id)?;
                    (
                        session.id,
                        handle.state().options.checkpoint_id.ok_or_else(|| {
                            LoomError::new(
                                ErrorCode::NotFound,
                                format!("agent run {run_id} has no checkpoint"),
                                false,
                            )
                        })?,
                    )
                };
                Ok(ServerResponse::Run(RunResponse::RunCheckpoint(
                    self.session_filesystem(session_id)?
                        .checkpoint(checkpoint_id)?,
                )))
            }
            ClientRequest::Context(ContextRequest::InspectAgentContext { run_id }) => {
                let inspection = self
                    .run_handle(run_id)?
                    .state()
                    .context_inspection
                    .ok_or_else(|| {
                        LoomError::new(
                            ErrorCode::InvalidState,
                            "agent run has not assembled context yet",
                            false,
                        )
                    })?;
                Ok(ServerResponse::Context(ContextResponse::ContextInspection(
                    inspection,
                )))
            }
            _ => unreachable!("request was routed to the wrong dispatch domain"),
        }
    }
}
