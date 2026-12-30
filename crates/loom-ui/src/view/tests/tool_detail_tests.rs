//! Content that reduced detail levels leave out of reads and fetch later.

use super::*;
use crate::view::tool_detail::{
    ToolDetail, activity_page_from_response, tool_activity_from_response,
};
use gpui_kit::TestAppContext;
use loom_core::{ActivityId, RunId, Timestamp, ToolCallId};
use loom_model::{MessageRole, ModelMessage, ToolCall};
use loom_protocol::{
    AgentActivityData, AgentActivityKind, AgentActivityRecord, AgentActivityStatus, RunResponse,
    ToolResult,
};

fn activity(run_id: RunId, call_id: ToolCallId, position: u64) -> AgentActivityRecord {
    let call = ToolCall {
        id: call_id,
        name: "read_file".to_owned(),
        arguments: serde_json::json!({"path": "whole.txt"}),
    };
    AgentActivityRecord {
        id: ActivityId::new(),
        run_id,
        timeline_ordinal: position,
        parent_id: None,
        step_id: None,
        kind: AgentActivityKind::ToolCall,
        status: AgentActivityStatus::Completed,
        started_at: Timestamp::from_unix_millis(1),
        completed_at: Some(Timestamp::from_unix_millis(2)),
        elapsed_ms: Some(1),
        data: AgentActivityData::ToolCall {
            call: call.clone(),
            result: Some(ToolResult::success(&call, "the whole output".to_owned())),
        },
    }
}

fn respond(response: RunResponse) -> ResponseEnvelope {
    ResponseEnvelope::success(loom_core::RequestId::new(), ServerResponse::Run(response))
}

#[test]
fn responses_are_read_by_kind() {
    let run_id = RunId::new();
    let call_id = ToolCallId::new();
    let record = activity(run_id, call_id, 3);
    let read = tool_activity_from_response(respond(RunResponse::AgentRunToolActivity {
        run_id,
        tool_call_id: call_id,
        activity: Some(Box::new(record.clone())),
    }))
    .unwrap();
    assert_eq!(read.as_deref(), Some(&record));
    let page = respond(RunResponse::AgentRunActivityPage {
        run_id,
        activities: vec![record.clone()],
        older_before: Some(3),
    });
    assert_eq!(
        activity_page_from_response(page.clone()).unwrap(),
        (vec![record], Some(3))
    );
    assert!(tool_activity_from_response(page).is_err());
    assert!(
        activity_page_from_response(ResponseEnvelope::failure(
            loom_core::RequestId::new(),
            LoomError::invalid_request("no"),
        ))
        .is_err()
    );
}

#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn an_opened_tool_block_shows_the_whole_record_and_older_activities_are_paged(
    cx: &mut TestAppContext,
) {
    const TASK: &str = "open a tool block";
    cx.update(gpui_kit::init);
    let (backend, connection, session) = super::session_load_tests::completed_demo_session(TASK);
    let view = super::session_load_tests::open_selected_session_view(
        cx,
        backend,
        connection,
        session,
        TASK,
        loom_core::CURRENT_PROTOCOL_VERSION,
    );
    cx.run_until_parked();
    let run_id = RunId::new();
    let call_id = ToolCallId::new();
    let part = crate::view::helpers::tool_part_from_call(
        &ToolCall {
            id: call_id,
            name: "read_file".to_owned(),
            arguments: serde_json::json!({"path": "whole"}),
        },
        ToolPartStatus::Completed,
    );
    view.update(cx, |view, cx| {
        view.active_run_id = Some(run_id);
        view.output_detail = OutputDetail::Medium;
        view.show_reasoning = false;
        assert_eq!(view.detailed_tool_part(&part).as_ref(), &part);

        view.set_tool_expanded(call_id, true, cx);
        view.fetch_open_tool_details(cx);
        assert!(matches!(
            view.session.tool_details.get(&call_id),
            Some(ToolDetail::Loading)
        ));
        view.apply_tool_detail(call_id, Ok(Some(Box::new(activity(run_id, call_id, 3)))));
        let shown = view.detailed_tool_part(&part).into_owned();
        assert_eq!(shown.output.as_deref(), Some("the whole output"));
        // A late answer for a request that is no longer pending is dropped.
        view.apply_tool_detail(call_id, Ok(None));
        assert!(matches!(
            view.session.tool_details.get(&call_id),
            Some(ToolDetail::Loaded(_))
        ));

        // A failed read is asked again when the block is reopened.
        view.session
            .tool_details
            .insert(call_id, ToolDetail::Loading);
        view.apply_tool_detail(call_id, Err(LoomError::invalid_request("no")));
        assert!(matches!(
            view.session.tool_details.get(&call_id),
            Some(ToolDetail::Unavailable)
        ));
        view.set_tool_expanded(call_id, true, cx);
        assert!(!view.session.tool_details.contains_key(&call_id));
        view.session
            .tool_details
            .insert(call_id, ToolDetail::Loading);
        view.apply_tool_detail(call_id, Ok(None));
        assert!(matches!(
            view.session.tool_details.get(&call_id),
            Some(ToolDetail::Unavailable)
        ));

        // Older activities are read once a page reaches back past the cursor.
        view.session.older_activities_before = Some(10);
        assert_eq!(view.missing_activities(Some(20), true), None);
        assert_eq!(view.missing_activities(Some(5), true), Some(10));
        assert_eq!(view.missing_activities(None, false), Some(10));
        let older_call = ToolCallId::new();
        view.apply_activity_page((vec![activity(run_id, older_call, 4)], None));
        assert_eq!(view.missing_activities(Some(0), false), None);
        assert_eq!(view.session.pending_page_activities.len(), 1);
        view.apply_transcript_page(
            run_id,
            Some(8),
            vec![(
                1,
                3,
                ModelMessage::new(MessageRole::User, "older".to_owned()),
            )],
            None,
            false,
        );
        assert!(view.session.pending_page_activities.is_empty());
        assert!(view.timeline.iter().any(|item| matches!(
            item,
            TimelineItem::Assistant(turn) if turn.parts.iter().any(|part| matches!(
                part,
                AssistantPart::Tool(part) if part.id == older_call
            ))
        )));
    });
    cx.run_until_parked();
}

/// An older transcript page is preceded by the activities it reaches back to.
#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn the_transcript_ladder_reads_older_activities(cx: &mut TestAppContext) {
    const TASK: &str = "page older activities";
    cx.update(gpui_kit::init);
    let (backend, connection, session) = super::session_load_tests::completed_demo_session(TASK);
    let view = super::session_load_tests::open_selected_session_view(
        cx,
        backend,
        connection,
        session,
        TASK,
        loom_core::CURRENT_PROTOCOL_VERSION,
    );
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        let Some(run_id) = view.active_run_id else {
            panic!("the demo session has an active run");
        };
        view.activity_records.clear();
        view.session.older_activities_before = Some(u64::MAX);
        view.session.transcript_loading = false;
        view.begin_transcript_page(None, cx);
        assert_eq!(view.active_run_id, Some(run_id));
    });
    cx.run_until_parked();
    view.update(cx, |view, _| {
        assert_eq!(view.session.older_activities_before, None);
        assert!(!view.activity_records.is_empty());
    });
}
