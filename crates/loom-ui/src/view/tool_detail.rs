//! Content a reduced detail level leaves out of a read, fetched when the
//! reader reaches it: a tool call's whole record when its block is opened, and
//! a run's older activities along with the transcript pages they belong to.

use std::borrow::Cow;

use loom_protocol::MAX_AGENT_RUN_ACTIVITY_PAGE_SIZE;

use super::*;

/// What is known about the whole record of an opened tool call.
pub(crate) enum ToolDetail {
    Loading,
    Loaded(Box<AgentActivityRecord>),
    /// The worker holds nothing more, or the read failed. Opening the block
    /// again asks again.
    Unavailable,
}

/// One page of older activities and the position the next one continues from.
pub(crate) type ActivityPage = (Vec<AgentActivityRecord>, Option<u64>);

pub(crate) fn tool_activity_from_response(
    response: ResponseEnvelope,
) -> Result<Option<Box<AgentActivityRecord>>, LoomError> {
    match response.result? {
        ServerResponse::Run(RunResponse::AgentRunToolActivity { activity, .. }) => Ok(activity),
        response => Err(unexpected_response("tool activity", response)),
    }
}

pub(crate) fn activity_page_from_response(
    response: ResponseEnvelope,
) -> Result<ActivityPage, LoomError> {
    match response.result? {
        ServerResponse::Run(RunResponse::AgentRunActivityPage {
            activities,
            older_before,
            ..
        }) => Ok((activities, older_before)),
        response => Err(unexpected_response("run activity page", response)),
    }
}

impl LoomView {
    /// Requests the whole record of every tool block the reader has opened and
    /// that has not been asked for yet.
    pub(crate) fn fetch_open_tool_details(&mut self, cx: &mut Context<Self>) {
        if self.output_detail.activity_detail(self.show_reasoning) == ActivityDetail::Full {
            return;
        }
        let Some(active_run) = self.active_run_id else {
            return;
        };
        let wanted = self
            .session
            .expanded_tools
            .iter()
            .filter(|(id, expanded)| **expanded && !self.session.tool_details.contains_key(id))
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        if wanted.is_empty() {
            return;
        }
        let Ok(backend) = self.backend_for_session(self.active_session.id) else {
            return;
        };
        for tool_call_id in wanted {
            let run_id = self
                .activity_records
                .values()
                .find(|activity| {
                    activity_call(activity).is_some_and(|call| call.id == tool_call_id)
                })
                .map_or(active_run, |activity| activity.run_id);
            self.session
                .tool_details
                .insert(tool_call_id, ToolDetail::Loading);
            let backend = backend.clone();
            cx.spawn(async move |view, cx| {
                let response = backend
                    .submit(RequestEnvelope::new(ClientRequest::Run(
                        RunRequest::GetAgentRunToolActivity {
                            run_id,
                            tool_call_id,
                        },
                    )))
                    .wait()
                    .await;
                view.update(cx, |view, cx| {
                    view.apply_tool_detail(tool_call_id, tool_activity_from_response(response));
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    pub(crate) fn apply_tool_detail(
        &mut self,
        tool_call_id: ToolCallId,
        result: Result<Option<Box<AgentActivityRecord>>, LoomError>,
    ) {
        // A session switch or a newer result has dropped the request.
        if !matches!(
            self.session.tool_details.get(&tool_call_id),
            Some(ToolDetail::Loading)
        ) {
            return;
        }
        let detail = match result {
            Ok(Some(activity)) => ToolDetail::Loaded(activity),
            Ok(None) => ToolDetail::Unavailable,
            Err(error) => {
                log::debug!("[loom-ui] could not read a tool call: {}", error.message);
                ToolDetail::Unavailable
            }
        };
        self.session.tool_details.insert(tool_call_id, detail);
    }

    /// The block to draw: the transcript's part, with the whole detail and
    /// output once they have arrived.
    pub(crate) fn detailed_tool_part<'a>(&self, part: &'a ToolPart) -> Cow<'a, ToolPart> {
        let Some(ToolDetail::Loaded(activity)) = self.session.tool_details.get(&part.id) else {
            return Cow::Borrowed(part);
        };
        let Some(whole) = tool_part_from_activity(activity) else {
            return Cow::Borrowed(part);
        };
        let mut part = part.clone();
        part.detail = whole.detail.or(part.detail);
        part.output = whole.output.or(part.output);
        Cow::Owned(part)
    }

    /// Records a fetched page of older activities. They are held for the
    /// transcript page being applied, which places them between its messages.
    pub(crate) fn apply_activity_page(&mut self, (activities, older_before): ActivityPage) {
        for activity in &activities {
            self.activity_records.insert(activity.id, activity.clone());
        }
        self.session.pending_page_activities.extend(activities);
        self.session.older_activities_before = older_before;
    }

    /// The position to read older activities from before a transcript page that
    /// reaches back to `oldest` can be shown whole.
    pub(crate) fn missing_activities(&self, oldest: Option<u64>, has_older: bool) -> Option<u64> {
        let cursor = self.session.older_activities_before?;
        (!has_older || oldest.is_some_and(|oldest| oldest < cursor)).then_some(cursor)
    }
}

/// Reads one page of activities older than `before`.
pub(crate) async fn load_activity_page(
    backend: BackendWorker,
    run_id: RunId,
    before: u64,
    activity_detail: ActivityDetail,
) -> Result<ActivityPage, LoomError> {
    let response = backend
        .submit(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::GetAgentRunActivityPage {
                run_id,
                before_timeline_ordinal: before,
                limit: MAX_AGENT_RUN_ACTIVITY_PAGE_SIZE,
                activity_detail,
            },
        )))
        .wait()
        .await;
    activity_page_from_response(response)
}
