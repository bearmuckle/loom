//! In-process tests: paged activities and whole tool records.

#[allow(unused_imports)]
use super::support::*;
use super::*;
use crate::util::newest_activities;
use loom_model::{AgentActivityData, AgentActivityRecord};

fn completed_demo_run() -> (Arc<InProcessBackend>, AgentSessionId, loom_core::RunId) {
    let root = git_repository();
    let backend = InProcessBackend::new();
    let connection = backend.connect();
    negotiate(&connection);
    let send = |request| {
        connection
            .request(RequestEnvelope::new(request))
            .result
            .unwrap()
    };
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(workspace)) = send(
        ClientRequest::Workspace(WorkspaceRequest::CreateWorkspace {
            name: "activity content".to_owned(),
        }),
    ) else {
        panic!("unexpected workspace response")
    };
    let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) = send(
        ClientRequest::Workspace(WorkspaceRequest::CreateAgentSessionInWorkspace {
            workspace_id: workspace.id,
            name: "activity content".to_owned(),
        }),
    ) else {
        panic!("unexpected session response")
    };
    send(ClientRequest::Repository(
        RepositoryRequest::AttachSessionRepository {
            session_id: session.id,
            source: root.display().to_string(),
            path: "repo".to_owned(),
            revision: None,
            reuse_local: false,
        },
    ));
    let ServerResponse::Run(RunResponse::AgentRunStarted(run)) =
        send(ClientRequest::Run(RunRequest::StartSessionAgentRun {
            session_id: session.id,
            task: "create a demo file".to_owned(),
            model: ModelId::new("deterministic/demo"),
            system_instructions: None,
            repository_instructions: None,
        }))
    else {
        panic!("unexpected run response")
    };
    await_settled_run(&connection, run.id);
    (backend, session.id, run.id)
}

#[test]
fn tool_records_and_activity_pages_are_read_on_demand() {
    let (backend, session_id, run_id) = completed_demo_run();
    let connection = backend.connect();
    negotiate(&connection);
    let send = |request| connection.request(RequestEnvelope::new(request)).result;
    let page = |before_timeline_ordinal, limit| {
        send(ClientRequest::Run(RunRequest::GetAgentRunActivityPage {
            run_id,
            before_timeline_ordinal,
            limit,
            activity_detail: loom_protocol::ActivityDetail::Activity,
        }))
    };
    let Ok(ServerResponse::Run(RunResponse::AgentRunActivityPage {
        activities,
        older_before,
        ..
    })) = page(u64::MAX, 1)
    else {
        panic!("expected an activity page")
    };
    assert!(!activities.is_empty());
    let older_before = older_before.expect("the demo run records several activities");
    let Ok(ServerResponse::Run(RunResponse::AgentRunActivityPage {
        activities: older, ..
    })) = page(older_before, 64)
    else {
        panic!("expected an older page")
    };
    assert!(older.iter().all(|a| a.timeline_ordinal < older_before));
    for limit in [0, 65] {
        assert_eq!(
            page(u64::MAX, limit).unwrap_err().code,
            ErrorCode::InvalidRequest
        );
    }

    let call = older
        .iter()
        .chain(&activities)
        .find_map(|activity| match &activity.data {
            AgentActivityData::ModelTurn { .. } => None,
            AgentActivityData::ToolCall { call, .. }
            | AgentActivityData::File { call, .. }
            | AgentActivityData::Search { call, .. }
            | AgentActivityData::Command { call, .. } => Some(call.id),
        })
        .expect("the demo run calls tools");
    let read = |tool_call_id| match send(ClientRequest::Run(RunRequest::GetAgentRunToolActivity {
        run_id,
        tool_call_id,
    })) {
        Ok(ServerResponse::Run(RunResponse::AgentRunToolActivity { activity, .. })) => activity,
        response => panic!("unexpected tool activity response: {response:?}"),
    };
    assert!(read(call).is_some());
    assert!(read(loom_core::ToolCallId::new()).is_none());

    let Ok(ServerResponse::Session(SessionResponse::AgentSessionInitialState(state))) = send(
        ClientRequest::Session(SessionRequest::GetAgentSessionInitialState {
            session_id,
            activity_detail: loom_protocol::ActivityDetail::Activity,
        }),
    ) else {
        panic!("expected the initial state")
    };
    let run = state.projection.active_run.expect("the run is projected");
    assert!(run.activities.len() <= 64);
}

fn at(position: u64) -> AgentActivityRecord {
    AgentActivityRecord {
        id: loom_core::ActivityId::new(),
        run_id: loom_core::RunId::new(),
        timeline_ordinal: position,
        parent_id: None,
        step_id: None,
        kind: loom_model::AgentActivityKind::ModelTurn,
        status: loom_model::AgentActivityStatus::Completed,
        started_at: loom_core::Timestamp::from_unix_millis(1),
        completed_at: None,
        elapsed_ms: None,
        data: AgentActivityData::ModelTurn {
            model: ModelId::new("deterministic/demo"),
        },
    }
}

#[test]
fn activity_pages_run_from_the_newest_and_keep_a_shared_position_whole() {
    let all = [1, 2, 3, 3, 4].map(at).to_vec();
    let positions =
        |page: &[AgentActivityRecord]| page.iter().map(|a| a.timeline_ordinal).collect::<Vec<_>>();
    let (page, older) = newest_activities(all.clone(), None, 2);
    assert_eq!((positions(&page), older), (vec![3, 3, 4], Some(3)));
    let (page, older) = newest_activities(all.clone(), Some(3), 2);
    assert_eq!((positions(&page), older), (vec![1, 2], None));
    let (page, older) = newest_activities(vec![at(0), at(0)], None, 1);
    assert_eq!((page.len(), older), (2, None));
}
