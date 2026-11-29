//! Tests for the `loom-cli` contract, driven through the in-process backend.
//!
//! Every test talks to a real `InProcessBackend` over the same `Client` seam the
//! binary uses, so the pinned output, exit codes, and cursor behaviour are the
//! behaviour of the shipped code rather than of a test double. The only test
//! doubles rewrite a protocol answer that would otherwise need a pruned journal
//! or a second worker.

use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use loom_core::{
    ActivityId, AgentMessageId, AgentMessageKind, AgentMessageRecord, AgentSessionId,
    AgentSessionSnapshot, AgentSessionState, ApprovalPolicy, Author, Capability, CapabilitySet,
    CollaborationEntryKind, DelegatedTaskRecord, DelegatedTaskStatus, EventSequence, GitDiff,
    GitDiffHunk, GitDiffLine, GitDiffLineKind, GitFileStatus, GitFileStatusKind,
    GitRepositoryStatus, ProjectAgentPermissions, ProjectAgentRecord, ProjectId, ProjectSnapshot,
    ProjectWorktreeCleanupDisposition, ProjectWorktreeRecord, ProjectWorktreeStatus,
    ProtocolVersion, RepositoryId, RequestId, RunAttemptId, RunId, RunRevision, TaskId, Timestamp,
    ToolCallId, WorkspaceId,
};
use loom_model::{ModelCapabilities, ModelDescriptor, ModelId, ProviderId, ToolCall};
use loom_protocol::{
    ActivityDetail, AgentActivityData, AgentActivityKind, AgentActivityRecord, AgentActivityStatus,
    AgentEvent, AgentRunSnapshot, AgentRunSnapshotProjection, AgentRunState,
    AgentSessionSnapshotProjection, CURRENT_PROTOCOL_VERSION, ClientRequest, CollaborationRequest,
    CollaborationResponse, ControlRequest, ControlResponse, EventsRequest, EventsResponse,
    FilesystemRequest, FilesystemResponse, ProjectChildControlAction, ProjectRequest,
    ProjectResponse, RepositoryRequest, RepositoryResponse, RequestEnvelope, ResponseEnvelope,
    RunRequest, RunResponse, ServerEvent, ServerEventEnvelope, ServerResponse, SessionDirectory,
    SessionRepository, SessionRequest, SessionResponse, WorkspaceRequest, WorkspaceResponse,
};
use loom_server::{InProcessBackend, InProcessConnection};

use crate::cli::args::{
    self, ApprovalPreset, Format, Parsed, ProjectChildAction, ProviderKeySource, Verb,
    WorktreeDisposition,
};
use crate::cli::client::Client;
use crate::cli::client::testing::{InProcessClient, Wrapped};
use crate::cli::exit;
use crate::cli::run_command;
use crate::cli::text;
use crate::cli::verbs;

/// The connection URL the cursor-file tests pretend to have connected to.
const URL: &str = "ws://cli.test.invalid/control";

/// What one CLI run printed and returned.
struct Outcome {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run<C: Client>(client: &mut C, arguments: &[&str]) -> Outcome {
    let arguments: Vec<String> = arguments.iter().map(|value| (*value).to_owned()).collect();
    run_owned(client, &arguments)
}

fn run_owned<C: Client>(client: &mut C, arguments: &[String]) -> Outcome {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a current-thread runtime");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = runtime.block_on(run_command(client, arguments, &mut out, &mut err));
    Outcome {
        code,
        stdout: String::from_utf8(out).expect("UTF-8 stdout"),
        stderr: String::from_utf8(err).expect("UTF-8 stderr"),
    }
}

/// The same run on a caller-owned runtime, for a test that is already inside
/// one and therefore cannot block on a second.
async fn run_async<C: Client>(client: &mut C, arguments: &[&str]) -> Outcome {
    let arguments: Vec<String> = arguments.iter().map(|value| (*value).to_owned()).collect();
    run_async_owned(client, &arguments).await
}

async fn run_async_owned<C: Client>(client: &mut C, arguments: &[String]) -> Outcome {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_command(client, arguments, &mut out, &mut err).await;
    Outcome {
        code,
        stdout: String::from_utf8(out).expect("UTF-8 stdout"),
        stderr: String::from_utf8(err).expect("UTF-8 stderr"),
    }
}

/// A backend with one workspace and one session, plus a direct connection the
/// test can use to read the same state the CLI reads.
struct Fixture {
    backend: Arc<InProcessBackend>,
    control: InProcessConnection,
    workspace: loom_protocol::WorkspaceRecord,
    session: AgentSessionSnapshot,
}

fn fixture() -> Fixture {
    let backend = InProcessBackend::new();
    let control = backend.connect();
    negotiate(&control);
    let workspace = create_workspace(&control, "ctl test workspace");
    let session = create_session(&control, workspace.id, "ctl test session");
    Fixture {
        backend,
        control,
        workspace,
        session,
    }
}

/// A durable fixture, needed by the verbs the backend only offers when it has
/// state to persist: archive-retention changes and session deletion.
fn persistent_fixture(label: &str) -> (Fixture, PathBuf) {
    let directory = temporary_path(label);
    std::fs::create_dir_all(&directory).unwrap();
    let backend = InProcessBackend::new_persistent(directory.join("state.sqlite")).unwrap();
    let control = backend.connect();
    negotiate(&control);
    let workspace = create_workspace(&control, "persistent test workspace");
    let session = create_session(&control, workspace.id, "persistent test session");
    (
        Fixture {
            backend,
            control,
            workspace,
            session,
        },
        directory,
    )
}

fn close_persistent_fixture(fixture: Fixture, directory: PathBuf) {
    let Fixture {
        backend, control, ..
    } = fixture;
    drop(control);
    let _ = backend.shutdown();
    drop(backend);
    let _ = std::fs::remove_dir_all(directory);
}

fn negotiate(connection: &InProcessConnection) {
    let response = connection.request(RequestEnvelope::new(ClientRequest::Control(
        ControlRequest::Negotiate {
            client_version: CURRENT_PROTOCOL_VERSION,
            capabilities: test_capabilities(),
        },
    )));
    assert!(
        matches!(
            response.result,
            Ok(ServerResponse::Control(ControlResponse::Negotiated(_)))
        ),
        "negotiation failed: {:?}",
        response.result
    );
}

fn create_workspace(
    connection: &InProcessConnection,
    name: &str,
) -> loom_protocol::WorkspaceRecord {
    match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: name.to_owned(),
            },
        )))
        .result
    {
        Ok(ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(record))) => record,
        other => panic!("unexpected workspace creation response: {other:?}"),
    }
}

fn create_session(
    connection: &InProcessConnection,
    workspace_id: WorkspaceId,
    name: &str,
) -> AgentSessionSnapshot {
    match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id,
                name: name.to_owned(),
            },
        )))
        .result
    {
        Ok(ServerResponse::Session(SessionResponse::AgentSessionCreated(snapshot))) => snapshot,
        other => panic!("unexpected session creation response: {other:?}"),
    }
}

/// Starts one deterministic run and returns its id.
fn start_run(connection: &InProcessConnection, session_id: AgentSessionId) -> RunId {
    match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::StartSessionAgentRun {
                session_id,
                task: "make a small repository change and validate it".to_owned(),
                model: Some(ModelId::new("deterministic/demo")),
                thinking: None,
                system_instructions: None,
                repository_instructions: None,
            },
        )))
        .result
    {
        Ok(ServerResponse::Run(RunResponse::AgentRunStarted(snapshot))) => snapshot.id,
        other => panic!("unexpected run start response: {other:?}"),
    }
}

/// Reads a session's journal straight from the backend.
fn journal(
    connection: &InProcessConnection,
    session_id: AgentSessionId,
) -> Vec<ServerEventEnvelope> {
    match connection
        .request(RequestEnvelope::new(ClientRequest::Events(
            EventsRequest::GetSessionEvents {
                session_id: Some(session_id),
                workspace_id: None,
                after_sequence: None,
                stream_epoch: None,
                activity_detail: ActivityDetail::Full,
            },
        )))
        .result
    {
        Ok(ServerResponse::Events(EventsResponse::SessionEvents { events, .. })) => events,
        other => panic!("unexpected session events response: {other:?}"),
    }
}

/// Whether every run of the fixture's backend has finished, including the
/// work a run's event observer does after its last event: the observer appends
/// the `session_renamed` event of an automatic project title after it journals
/// `RunCompleted`, and the worker counts as in flight until all of it is done.
fn run_workers_finished(fixture: &Fixture) -> bool {
    fixture.backend.active_runs() == 0
}

/// Waits until no run of the fixture's backend is in flight, so a test that
/// started runs reads state their workers are no longer changing.
fn settled_runs(fixture: &Fixture) {
    for _ in 0..600 {
        if run_workers_finished(fixture) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the fixture's runs did not settle");
}

/// Waits for the deterministic run to finish, then for the journal to stop
/// changing, and returns it. No sleep is used as a synchronisation primitive:
/// the settle loop only ends once the worker is gone and two consecutive reads
/// agree.
///
/// Two reads agreeing is not enough on its own: the run worker journals
/// `RunCompleted` from its event observer and only then chooses the session's
/// project title, which appends a `session_renamed` event. Waiting for the
/// worker to finish is the barrier for that work, because the observer runs
/// inside the run worker.
fn settled_journal(fixture: &Fixture) -> Vec<ServerEventEnvelope> {
    let connection = &fixture.control;
    let session_id = fixture.session.id;
    let mut previous = journal(connection, session_id);
    let completed = |events: &[ServerEventEnvelope]| {
        events.iter().any(|envelope| {
            matches!(
                &envelope.event,
                ServerEvent::Agent {
                    event: AgentEvent::RunCompleted { .. }
                }
            )
        })
    };
    for _ in 0..600 {
        if completed(&previous) && run_workers_finished(fixture) {
            let current = journal(connection, session_id);
            if current == previous {
                return current;
            }
            previous = current;
            continue;
        }
        std::thread::sleep(Duration::from_millis(5));
        previous = journal(connection, session_id);
    }
    panic!("the deterministic run did not settle");
}

fn session_snapshot(
    connection: &InProcessConnection,
    session_id: AgentSessionId,
) -> AgentSessionSnapshot {
    match connection
        .request(RequestEnvelope::new(ClientRequest::Session(
            SessionRequest::GetAgentSession { session_id },
        )))
        .result
    {
        Ok(ServerResponse::Session(SessionResponse::AgentSession(snapshot))) => snapshot,
        other => panic!("unexpected session response: {other:?}"),
    }
}

/// The leading sequence number of one `loom-text/1` line.
fn sequence_of(line: &str) -> u64 {
    line.split(' ')
        .next()
        .and_then(|sequence| sequence.parse().ok())
        .unwrap_or_else(|| panic!("'{line}' does not start with a sequence"))
}

fn lines(stdout: &str) -> Vec<&str> {
    stdout.lines().collect()
}

fn temporary_path(suffix: &str) -> PathBuf {
    std::env::temp_dir().join(format!("loom-cli-{}-{suffix}", WorkspaceId::new()))
}

/// A per-session build-cache root for the `cache prune` tests, below the
/// developer's cache directory and never the live state directory, so a test can
/// never remove the caches of the worker the session itself runs on.
fn temporary_cache_root(label: &str) -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let root = home
        .join(".cache")
        .join(format!("loom-cli-cache-{label}-{}", WorkspaceId::new()));
    std::fs::create_dir_all(&root).unwrap();
    root
}

/// One session's cache directory with a file of `bytes` bytes below it.
fn write_cache(root: &Path, name: &str, bytes: usize) {
    let directory = root.join(name).join("debug");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("artifact"), vec![b'x'; bytes]).unwrap();
}

/// The capabilities a test's direct control connection negotiates: everything
/// the fixture needs to build state, which is a superset of what the CLI
/// negotiates for its read-only verbs.
fn test_capabilities() -> CapabilitySet {
    CapabilitySet::new([
        Capability::CreateAgentSession,
        Capability::ReadAgentSession,
        Capability::SubscribeSessionEvents,
        Capability::ManageWorkspaces,
        Capability::ManageSessionRepositories,
        Capability::ReadSessionFilesystem,
        Capability::WriteSessionFilesystem,
        Capability::ReadWorkerNodeStatus,
        Capability::JsonProtocol,
        Capability::StartAgentRun,
        Capability::ReadAgentRun,
        Capability::ConfigureApprovalPolicy,
        Capability::ControlAgentSession,
        Capability::ApproveAgentAction,
        Capability::ControlAgentRun,
        Capability::ReadVcsStatus,
        Capability::ReadVcsDiff,
        Capability::ReadSessionTaskEvidence,
        Capability::StartSessionTask,
        Capability::ReadProject,
    ])
}

// 1. Exact stdout and exit code for the read-only verbs.

#[test]
fn whoami_ls_get_and_doctor_print_exact_lines() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    let workspace_id = fixture.workspace.id;
    let session_text = session_id.to_string();

    let mut client = InProcessClient::new(&fixture.backend);
    let whoami = run(&mut client, &["whoami"]);
    assert_eq!(whoami.code, exit::OK);
    assert_eq!(whoami.stdout, "participant operator\n");
    assert_eq!(whoami.stderr, "");

    let ls = run(&mut client, &["ls"]);
    assert_eq!(ls.code, exit::OK);
    assert_eq!(
        ls.stdout,
        format!("{} {}\n", workspace_id, fixture.workspace.name)
    );

    let sessions = run(
        &mut client,
        &["ls", "--workspace", &workspace_id.to_string()],
    );
    assert_eq!(sessions.code, exit::OK);
    assert_eq!(
        sessions.stdout,
        format!("{} idle {}\n", session_id, fixture.session.name)
    );

    let get = run(&mut client, &["get", &session_text]);
    assert_eq!(get.code, exit::OK);
    assert_eq!(
        get.stdout,
        format!("{} idle {}\n", session_id, fixture.session.name)
    );

    // A `get --metadata` of a session with no run prints only the session line.
    let metadata = run(&mut client, &["get", &session_text, "--metadata"]);
    assert_eq!(metadata.code, exit::OK);
    assert_eq!(metadata.stdout, get.stdout);

    let doctor = run(&mut client, &["doctor"]);
    assert_eq!(doctor.code, exit::OK);
    let node = worker_node(&fixture.control);
    let normalised = doctor.stdout.replace(&node.node_id, "NODE");
    assert_eq!(
        normalised,
        format!(
            "protocol {}.{}\ncapabilities 2 read_worker_node_status,json_protocol\nparticipant operator\n\
             node {} NODE\n",
            CURRENT_PROTOCOL_VERSION.major, CURRENT_PROTOCOL_VERSION.minor, node.name
        )
    );
}

#[test]
fn events_of_a_fresh_session_prints_its_creation_line() {
    let fixture = fixture();
    let events = journal(&fixture.control, fixture.session.id);
    assert_eq!(
        events.len(),
        1,
        "a fresh session journals only its creation"
    );
    let sequence = events[0].sequence;

    let mut client = InProcessClient::new(&fixture.backend);
    let outcome = run(
        &mut client,
        &["events", "--session", &fixture.session.id.to_string()],
    );
    assert_eq!(outcome.code, exit::OK);
    assert_eq!(outcome.stdout, format!("{sequence} session_created\n"));

    // `peek` sees the same single event, with the time each line reports in
    // front of the kind.
    let peek = run(
        &mut client,
        &[
            "peek",
            "--session",
            &fixture.session.id.to_string(),
            "--lines",
            "5",
        ],
    );
    assert_eq!(peek.code, exit::OK);
    let peek_line = peek.stdout.lines().next().expect("one peek line");
    let mut fields = peek_line.splitn(4, ' ');
    assert_eq!(fields.next(), Some(sequence.to_string().as_str()));
    let at = fields.next().expect("the time of the line");
    assert_eq!(at.len(), "2025-10-09T08:53:20.123Z".len(), "{at}");
    assert!(at.ends_with('Z'), "{at}");
    assert_eq!(fields.next(), Some("session_created"));
}

#[test]
fn peek_names_the_time_each_event_records_and_the_read_time_otherwise() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    let run_id = RunId::new();
    let call = ToolCall {
        id: ToolCallId::new(),
        name: "run_command".to_owned(),
        arguments: serde_json::json!({ "command": "cargo test" }),
    };
    // An activity records its own time, so the line prints it.
    let recorded = ServerEventEnvelope {
        protocol_version: CURRENT_PROTOCOL_VERSION,
        sequence: EventSequence::new(4),
        session_id,
        event: ServerEvent::Agent {
            event: AgentEvent::ActivityRecorded {
                run_id,
                activity: AgentActivityRecord {
                    id: ActivityId::new(),
                    run_id,
                    timeline_ordinal: 3,
                    parent_id: None,
                    step_id: None,
                    kind: AgentActivityKind::ToolCall,
                    status: AgentActivityStatus::Completed,
                    started_at: Timestamp::from_unix_millis(1_760_000_000_000),
                    completed_at: Some(Timestamp::from_unix_millis(1_760_000_004_000)),
                    elapsed_ms: Some(4_000),
                    data: AgentActivityData::ToolCall { call, result: None },
                },
            },
        },
    };
    // A tool start records no time of its own, so the line prints the read time.
    let unrecorded = ServerEventEnvelope {
        protocol_version: CURRENT_PROTOCOL_VERSION,
        sequence: EventSequence::new(5),
        session_id,
        event: ServerEvent::Agent {
            event: AgentEvent::ToolCallStarted {
                run_id,
                call: ToolCall {
                    id: ToolCallId::new(),
                    name: "run_command".to_owned(),
                    arguments: serde_json::json!({ "command": "cargo test" }),
                },
            },
        },
    };
    let scripted = vec![recorded, unrecorded];
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(move |request, response| {
            if !matches!(
                request,
                ClientRequest::Events(EventsRequest::GetRecentSessionEvents { .. })
            ) {
                return;
            }
            if let Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                stream_epoch, ..
            })) = &response.result
            {
                response.result = Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                    events: scripted.clone(),
                    stream_epoch: stream_epoch.clone(),
                    next_after_sequence: None,
                }));
            }
        });

    let peek = run(&mut client, &["peek", "--session", &session_id.to_string()]);
    assert_eq!(peek.code, exit::OK, "{}", peek.stderr);
    let lines: Vec<&str> = peek.stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{}", peek.stdout);
    assert!(
        lines[0].starts_with("4 2025-10-09T08:53:24.000Z event activity_recorded"),
        "{}",
        lines[0]
    );
    let mut fields = lines[1].splitn(3, ' ');
    assert_eq!(fields.next(), Some("5"));
    let read_at = fields.next().expect("the read time");
    assert_eq!(read_at.len(), "2025-10-09T08:53:24.000Z".len(), "{read_at}");
    assert!(read_at.ends_with('Z'), "{read_at}");
    assert_ne!(read_at, "2025-10-09T08:53:24.000Z");
    assert!(
        fields
            .next()
            .is_some_and(|rest| rest.starts_with("tool_start ")),
        "{}",
        lines[1]
    );

    // The JSON form carries the same time as `at`.
    let jsonl = run(
        &mut client,
        &[
            "peek",
            "--session",
            &session_id.to_string(),
            "--format",
            "jsonl",
        ],
    );
    assert_eq!(jsonl.code, exit::OK, "{}", jsonl.stderr);
    let first: serde_json::Value = serde_json::from_str(
        jsonl
            .stdout
            .lines()
            .next()
            .expect("one JSON object per event"),
    )
    .unwrap();
    assert_eq!(first["at"], "2025-10-09T08:53:24.000Z");
    assert_eq!(first["kind"], "event");
}

fn worker_node(connection: &InProcessConnection) -> loom_protocol::WorkerNodeStatus {
    match connection
        .request(RequestEnvelope::new(ClientRequest::Control(
            ControlRequest::GetWorkerNodeStatus,
        )))
        .result
    {
        Ok(ServerResponse::Control(ControlResponse::WorkerNodeStatus(node))) => node,
        other => panic!("unexpected worker node response: {other:?}"),
    }
}

// 2. Byte-stable replay and text bounding.

#[test]
fn replaying_the_same_journal_produces_identical_bytes() {
    let fixture = fixture();
    start_run(&fixture.control, fixture.session.id);
    settled_journal(&fixture);
    let session = fixture.session.id.to_string();

    let mut client = InProcessClient::new(&fixture.backend);
    let first = run(&mut client, &["events", "--session", &session]);
    let second = run(&mut client, &["events", "--session", &session]);
    assert_eq!(first.code, exit::OK);
    assert_eq!(second.code, exit::OK);
    assert_eq!(first.stdout, second.stdout);
    assert!(first.stdout.lines().count() > 2, "the run journaled events");

    // The same events in JSON lines differ only in the envelope, not in the
    // projected kind and text.
    let jsonl = run(
        &mut client,
        &["events", "--session", &session, "--format", "jsonl"],
    );
    assert_eq!(jsonl.code, exit::OK);
    let text_lines = lines(&first.stdout);
    let json_lines = lines(&jsonl.stdout);
    assert_eq!(text_lines.len(), json_lines.len());
    for (text, object) in text_lines.iter().zip(json_lines.iter()) {
        let value: serde_json::Value = serde_json::from_str(object).expect("one JSON object");
        assert_eq!(value["seq"], sequence_of(text));
        let body = text.splitn(3, ' ').nth(2).unwrap_or("");
        assert_eq!(value["text"], body);
        let kind = text.split(' ').nth(1).expect("a kind word");
        assert_eq!(value["kind"], kind);
    }
}

#[test]
fn a_tool_output_over_the_budget_keeps_its_head_and_tail() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    let chunk: String = "0123456789".repeat(30);
    assert_eq!(chunk.len(), 300);
    let envelope = ServerEventEnvelope {
        protocol_version: CURRENT_PROTOCOL_VERSION,
        sequence: EventSequence::new(7),
        session_id,
        event: ServerEvent::Agent {
            event: AgentEvent::ToolOutputChunk {
                run_id: RunId::new(),
                tool_call_id: ToolCallId::new(),
                chunk: chunk.clone(),
            },
        },
    };
    let scripted = envelope.clone();
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(move |request, response| {
            if !matches!(
                request,
                ClientRequest::Events(EventsRequest::GetSessionEvents { .. })
            ) {
                return;
            }
            if let Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                stream_epoch, ..
            })) = &response.result
            {
                response.result = Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                    events: vec![scripted.clone()],
                    stream_epoch: stream_epoch.clone(),
                    next_after_sequence: None,
                }));
            }
        });

    let outcome = run(
        &mut client,
        &[
            "events",
            "--session",
            &session_id.to_string(),
            "--max-bytes",
            "64",
        ],
    );
    assert_eq!(outcome.code, exit::OK);
    let line = outcome.stdout.lines().next().expect("one event line");
    assert!(line.starts_with("7 tool_output "), "{line}");
    let bounded = line
        .splitn(3, ' ')
        .nth(2)
        .and_then(|rest| rest.split_once(' '))
        .map(|(_, text)| text)
        .expect("a bounded body");
    let expected = format!(
        "{}[... 236 bytes omitted ...]{}",
        &chunk[..32],
        &chunk[268..]
    );
    assert_eq!(bounded, expected);
    assert_eq!(bounded.matches("bytes omitted").count(), 1);
}

#[test]
fn bounding_a_multibyte_text_lands_on_character_boundaries() {
    let text = "éééééééééé";
    let bounded = text::bound(text, 8);
    assert!(bounded.contains("[... "));
    assert!(bounded.starts_with("éé"));
    assert!(bounded.ends_with("éé"));
    assert_eq!(bounded, "éé[... 12 bytes omitted ...]éé");
    assert_eq!(text::bound("short", 64), "short");
}

#[test]
fn a_duration_reads_in_the_unit_it_needs() {
    for (milliseconds, label) in [
        (0, "0ms"),
        (999, "999ms"),
        (1_000, "1.0s"),
        (4_500, "4.5s"),
        (59_999, "60.0s"),
        (60_000, "1m 0s"),
        (125_000, "2m 5s"),
    ] {
        assert_eq!(text::format_duration(milliseconds), label, "{milliseconds}");
    }
}

#[test]
fn a_timestamp_is_rfc3339_utc_with_milliseconds() {
    for (millis, expected) in [
        (0, "1970-01-01T00:00:00.000Z"),
        (1, "1970-01-01T00:00:00.001Z"),
        // The leap day, and a time past the last whole minute of the day.
        (1_709_164_800_000, "2024-02-29T00:00:00.000Z"),
        (1_709_164_800_999, "2024-02-29T00:00:00.999Z"),
        (1_760_000_000_123, "2025-10-09T08:53:20.123Z"),
        (1_760_000_000_000 + 86_399_999, "2025-10-10T08:53:19.999Z"),
    ] {
        assert_eq!(
            text::format_timestamp(Timestamp::from_unix_millis(millis)),
            expected,
            "{millis}"
        );
    }
}

#[test]
fn a_running_tools_arguments_are_redacted_before_they_are_bounded() {
    // The secret sits past a tiny budget, so bounding first would print it.
    let arguments = serde_json::json!({
        "command": "0123456789".repeat(8),
        "api_key": "sk-live-0123456789",
        "nested": { "access_token": "opaque", "path": "src/lib.rs" },
        "headers": ["Bearer abcdef", "application/json"],
        "password": "hunter2",
    });
    let printed = text::arguments_text(&arguments, 200);
    for secret in ["sk-live-0123456789", "opaque", "Bearer abcdef", "hunter2"] {
        assert!(!printed.contains(secret), "{secret} reached '{printed}'");
    }
    assert!(printed.contains("[redacted]"), "{printed}");
    assert!(printed.contains("bytes omitted"), "{printed}");
    // Under a budget that fits, the whole payload is printed with its secrets
    // already redacted and everything else intact.
    let whole = text::arguments_text(&arguments, 4_096);
    assert!(whole.contains("src/lib.rs"), "{whole}");
    assert!(!whole.contains("sk-live-0123456789"), "{whole}");
    assert!(whole.contains("application/json"), "{whole}");
    assert_eq!(
        text::arguments_text(&serde_json::json!({"token": "x"}), 512),
        "{\"token\":\"[redacted]\"}"
    );
}

#[test]
fn a_peek_line_names_its_time_before_the_kind() {
    let rendered = text::Rendered {
        kind: "tool_start",
        body: "run_command id-one".to_owned(),
    };
    assert_eq!(
        text::line_at(
            EventSequence::new(7),
            Timestamp::from_unix_millis(1_760_000_000_123),
            &rendered
        ),
        "7 2025-10-09T08:53:20.123Z tool_start run_command id-one\n"
    );
    let empty = text::Rendered {
        kind: "session_created",
        body: String::new(),
    };
    assert_eq!(
        text::line_at(
            EventSequence::new(8),
            Timestamp::from_unix_millis(0),
            &empty
        ),
        "8 1970-01-01T00:00:00.000Z session_created\n"
    );
}

#[test]
fn project_events_carry_the_identity_of_each_record() {
    let fixture = fixture();
    let project_id = ProjectId::new();
    let timestamp = Timestamp::now();
    let parent = AgentSessionId::new();
    let agent = ProjectAgentRecord {
        session_id: AgentSessionId::new(),
        project_id,
        parent_session_id: Some(parent),
        depth: 2,
        state: AgentSessionState::Executing,
        task_summary: None,
        output_cursor: EventSequence::default(),
        updated_at: timestamp,
    };
    let changed = ProjectAgentRecord {
        state: AgentSessionState::Completed,
        ..agent.clone()
    };
    let task = DelegatedTaskRecord {
        task_id: TaskId::new(),
        project_id,
        requester_session_id: parent,
        target_session_id: agent.session_id,
        child_name: "child-a".to_owned(),
        intent: "Do the delegated work".to_owned(),
        model_id: "deterministic/demo".to_owned(),
        thinking: None,
        context_references: vec![],
        dependencies: vec![],
        code_change: false,
        permissions: ProjectAgentPermissions::default(),
        status: DelegatedTaskStatus::Running,
        created_at: timestamp,
        updated_at: timestamp,
    };
    // Over the 64 byte budget and holding newlines, so one line can prove both
    // that the body is bounded and that it is escaped into a single field.
    let body =
        "line one\nline two\nline three\nline four\nline five\nline six\nline seven".to_owned();
    let message = AgentMessageRecord {
        message_id: AgentMessageId::new(),
        project_id,
        task_id: Some(task.task_id),
        sender_session_id: agent.session_id,
        target_session_id: parent,
        kind: AgentMessageKind::Progress,
        project_sequence: 4,
        accepted_at: timestamp,
        body: body.clone(),
    };
    let envelope = |sequence, event| ServerEventEnvelope {
        protocol_version: CURRENT_PROTOCOL_VERSION,
        sequence: EventSequence::new(sequence),
        session_id: fixture.session.id,
        event,
    };
    let scripted = vec![
        envelope(
            1,
            ServerEvent::ProjectAgentCreated {
                agent: agent.clone(),
            },
        ),
        envelope(
            2,
            ServerEvent::ProjectAgentUpdated {
                agent: changed.clone(),
            },
        ),
        envelope(3, ServerEvent::ProjectTaskUpdated { task: task.clone() }),
        envelope(
            4,
            ServerEvent::ProjectAgentMessageAccepted {
                message: message.clone(),
            },
        ),
    ];
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(move |request, response| {
            if !matches!(
                request,
                ClientRequest::Events(EventsRequest::GetSessionEvents { .. })
            ) {
                return;
            }
            if let Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                stream_epoch, ..
            })) = &response.result
            {
                response.result = Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                    events: scripted.clone(),
                    stream_epoch: stream_epoch.clone(),
                    next_after_sequence: None,
                }));
            }
        });

    let outcome = run(
        &mut client,
        &[
            "events",
            "--session",
            &fixture.session.id.to_string(),
            "--max-bytes",
            "64",
        ],
    );
    assert_eq!(outcome.code, exit::OK);
    let bounded = text::escape(&text::bound(&body, 64));
    assert!(
        bounded.contains("bytes omitted"),
        "the body is over the budget: {bounded}"
    );
    assert!(
        bounded.contains("\\n"),
        "the newlines stay escaped: {bounded}"
    );
    let expected = [
        format!(
            "1 project_child_created project {project_id} child {} parent {parent} depth 2 state executing",
            agent.session_id
        ),
        format!(
            "2 project_child_state_changed project {project_id} child {} state completed",
            changed.session_id
        ),
        format!(
            "3 project_task_updated project {project_id} task {} running child {} child-a",
            task.task_id, task.target_session_id
        ),
        format!(
            "4 project_message project {project_id} message {} progress from {} to {parent} seq 4 {bounded}",
            message.message_id, message.sender_session_id
        ),
    ];
    assert_eq!(outcome.stdout, expected.join("\n") + "\n");
}

/// A worktree record whose fields are fixed except for the parts a lifecycle
/// step sets, so the projection of every status can be pinned.
fn lifecycle_worktree(status: ProjectWorktreeStatus) -> ProjectWorktreeRecord {
    let timestamp = Timestamp::now();
    ProjectWorktreeRecord {
        project_id: ProjectId::new(),
        task_id: TaskId::new(),
        parent_session_id: AgentSessionId::new(),
        child_session_id: AgentSessionId::new(),
        parent_repository_id: RepositoryId::new(),
        child_repository_id: RepositoryId::new(),
        relative_path: "worktrees/child-a".to_owned(),
        worktree_name: "child-a".to_owned(),
        branch_name: "loom/child-a".to_owned(),
        base_revision: "1111111".to_owned(),
        base_refresh: None,
        result_revision: None,
        integrated_revision: None,
        landed_by: None,
        landed_evidence: None,
        scope: None,
        scope_override: None,
        rebase: None,
        integration: None,
        status,
        conflict_paths: vec![],
        error: None,
        cleanup_disposition: None,
        created_at: timestamp,
        updated_at: timestamp,
    }
}

#[test]
fn worktree_records_name_the_lifecycle_step_their_status_records() {
    let fixture = fixture();
    let integrating = lifecycle_worktree(ProjectWorktreeStatus::Integrating);
    let integrated = ProjectWorktreeRecord {
        result_revision: Some("2222222".to_owned()),
        integrated_revision: Some("3333333".to_owned()),
        ..lifecycle_worktree(ProjectWorktreeStatus::Integrated)
    };
    let conflict = ProjectWorktreeRecord {
        result_revision: Some("2222222".to_owned()),
        conflict_paths: vec!["src/a.rs".to_owned(), "src/b.rs".to_owned()],
        ..lifecycle_worktree(ProjectWorktreeStatus::Conflict)
    };
    let cleanup_pending = lifecycle_worktree(ProjectWorktreeStatus::CleanupPending);
    let retained = ProjectWorktreeRecord {
        cleanup_disposition: Some(ProjectWorktreeCleanupDisposition::Retain),
        ..lifecycle_worktree(ProjectWorktreeStatus::Retained)
    };
    let removed = ProjectWorktreeRecord {
        cleanup_disposition: Some(ProjectWorktreeCleanupDisposition::DiscardChanges),
        error: Some("discarded 2 changed files".to_owned()),
        ..lifecycle_worktree(ProjectWorktreeStatus::Removed)
    };
    let ready = lifecycle_worktree(ProjectWorktreeStatus::Ready);
    let records = [
        &integrating,
        &integrated,
        &conflict,
        &cleanup_pending,
        &retained,
        &removed,
        &ready,
    ];
    let scripted = records
        .iter()
        .enumerate()
        .map(|(index, worktree)| ServerEventEnvelope {
            protocol_version: CURRENT_PROTOCOL_VERSION,
            sequence: EventSequence::new(index as u64 + 1),
            session_id: fixture.session.id,
            event: ServerEvent::ProjectChildWorktreeUpdated {
                worktree: (*worktree).clone(),
            },
        })
        .collect::<Vec<_>>();
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(move |request, response| {
            if !matches!(
                request,
                ClientRequest::Events(EventsRequest::GetSessionEvents { .. })
            ) {
                return;
            }
            if let Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                stream_epoch, ..
            })) = &response.result
            {
                response.result = Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                    events: scripted.clone(),
                    stream_epoch: stream_epoch.clone(),
                    next_after_sequence: None,
                }));
            }
        });

    let outcome = run(
        &mut client,
        &["events", "--session", &fixture.session.id.to_string()],
    );
    assert_eq!(outcome.code, exit::OK);
    let head = |sequence: u64, kind: &str, worktree: &ProjectWorktreeRecord| {
        format!(
            "{sequence} {kind} project {} worktree child-a {}",
            worktree.project_id,
            text::worktree_status_name(worktree.status)
        )
    };
    let expected = [
        format!(
            "{} task {} worktrees/child-a base 1111111 result - integrated -",
            head(1, "project_integration_started", &integrating),
            integrating.task_id
        ),
        format!(
            "{} task {} worktrees/child-a base 1111111 result 2222222 integrated 3333333",
            head(2, "project_integration_completed", &integrated),
            integrated.task_id
        ),
        format!(
            "{} task {} worktrees/child-a base 1111111 result 2222222 integrated - conflicts src/a.rs,src/b.rs",
            head(3, "project_integration_conflict", &conflict),
            conflict.task_id
        ),
        format!(
            "{} task {} worktrees/child-a base 1111111 result - integrated - disposition -",
            head(4, "project_worktree_cleanup", &cleanup_pending),
            cleanup_pending.task_id
        ),
        format!(
            "{} task {} worktrees/child-a base 1111111 result - integrated - disposition retain",
            head(5, "project_worktree_cleanup", &retained),
            retained.task_id
        ),
        format!(
            "{} task {} worktrees/child-a base 1111111 result - integrated - disposition discard_changes note discarded 2 changed files",
            head(6, "project_worktree_cleanup", &removed),
            removed.task_id
        ),
        format!(
            "{} task {} worktrees/child-a base 1111111 result - integrated -",
            head(7, "project_worktree_updated", &ready),
            ready.task_id
        ),
    ];
    assert_eq!(outcome.stdout, expected.join("\n") + "\n");
}

#[test]
fn project_events_carry_the_typed_payload_in_jsonl() {
    let fixture = fixture();
    let worktree = ProjectWorktreeRecord {
        result_revision: Some("2222222".to_owned()),
        integrated_revision: Some("3333333".to_owned()),
        ..lifecycle_worktree(ProjectWorktreeStatus::Integrated)
    };
    let scripted = vec![ServerEventEnvelope {
        protocol_version: CURRENT_PROTOCOL_VERSION,
        sequence: EventSequence::new(9),
        session_id: fixture.session.id,
        event: ServerEvent::ProjectChildWorktreeUpdated {
            worktree: worktree.clone(),
        },
    }];
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(move |request, response| {
            if !matches!(
                request,
                ClientRequest::Events(EventsRequest::GetSessionEvents { .. })
            ) {
                return;
            }
            if let Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                stream_epoch, ..
            })) = &response.result
            {
                response.result = Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                    events: scripted.clone(),
                    stream_epoch: stream_epoch.clone(),
                    next_after_sequence: None,
                }));
            }
        });

    let outcome = run(
        &mut client,
        &[
            "events",
            "--session",
            &fixture.session.id.to_string(),
            "--format",
            "jsonl",
        ],
    );
    assert_eq!(outcome.code, exit::OK);
    let value: serde_json::Value =
        serde_json::from_str(outcome.stdout.trim_end()).expect("one JSON object");
    assert_eq!(value["kind"], "project_integration_completed");
    assert_eq!(value["event"]["type"], "project_child_worktree_updated");
    let payload = &value["event"]["data"]["worktree"];
    assert_eq!(payload["project_id"], worktree.project_id.to_string());
    assert_eq!(payload["task_id"], worktree.task_id.to_string());
    assert_eq!(payload["base_revision"], "1111111");
    assert_eq!(payload["result_revision"], "2222222");
    assert_eq!(payload["integrated_revision"], "3333333");
}

// 3. Cursor resume, deduplication, and the snapshot resynchronisation.

/// Starts a deterministic run, waits for it to settle, and returns the journal
/// lines the CLI prints for the whole journal.
fn settled_lines(fixture: &Fixture) -> Vec<String> {
    start_run(&fixture.control, fixture.session.id);
    settled_journal(fixture);
    let session = fixture.session.id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);
    let full = run(
        &mut client,
        &["events", "--session", &session, "--connect", URL],
    );
    assert_eq!(full.code, exit::OK);
    let captured = lines(&full.stdout)
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert!(captured.len() > 4, "the run journaled several events");
    captured
}

fn cursor_record(url: &str, session: &str, after: u64, epoch: Option<&str>) -> String {
    serde_json::json!({
        "version": 1,
        "url": url,
        "session_id": session,
        "after": after,
        "stream_epoch": epoch,
    })
    .to_string()
}

#[test]
fn resuming_from_a_sequence_or_a_cursor_prints_exactly_the_suffix() {
    let fixture = fixture();
    let captured = settled_lines(&fixture);
    let session = fixture.session.id.to_string();
    let split = sequence_of(&captured[2]);
    let expected: Vec<&str> = captured
        .iter()
        .map(String::as_str)
        .filter(|line| sequence_of(line) > split)
        .collect();

    let mut client = InProcessClient::new(&fixture.backend);
    let suffix = run(
        &mut client,
        &[
            "events",
            "--session",
            &session,
            "--after",
            &split.to_string(),
            "--connect",
            URL,
        ],
    );
    assert_eq!(suffix.code, exit::OK);
    assert_eq!(lines(&suffix.stdout), expected);

    // A cursor at the same position prints the same suffix, then persists the
    // head so replaying it prints nothing.
    let cursor = temporary_path("cursor.json");
    std::fs::write(&cursor, cursor_record(URL, &session, split, None)).unwrap();
    let cursor_text = cursor.to_string_lossy().into_owned();
    let resumed = run(
        &mut client,
        &[
            "events",
            "--session",
            &session,
            "--cursor-file",
            &cursor_text,
            "--connect",
            URL,
        ],
    );
    assert_eq!(resumed.code, exit::OK);
    assert_eq!(resumed.stdout, suffix.stdout);

    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cursor).unwrap()).unwrap();
    let head = sequence_of(captured.last().unwrap());
    assert_eq!(record["version"], 1);
    assert_eq!(record["url"], URL);
    assert_eq!(record["session_id"], session.as_str());
    assert_eq!(record["after"], head);
    assert!(record["stream_epoch"].is_string());

    let replay = run(
        &mut client,
        &[
            "events",
            "--session",
            &session,
            "--cursor-file",
            &cursor_text,
            "--connect",
            URL,
        ],
    );
    assert_eq!(replay.code, exit::OK);
    assert_eq!(replay.stdout, "");
    assert_eq!(replay.stderr, "");

    // A cursor written for another URL is not this run's position.
    std::fs::write(
        &cursor,
        cursor_record("ws://elsewhere.invalid/control", &session, split, None),
    )
    .unwrap();
    let foreign = run(
        &mut client,
        &[
            "events",
            "--session",
            &session,
            "--cursor-file",
            &cursor_text,
            "--connect",
            URL,
        ],
    );
    assert_eq!(foreign.code, exit::OK);
    assert_eq!(foreign.stdout, captured.join("\n") + "\n");
    std::fs::remove_file(&cursor).ok();
}

#[test]
fn a_stale_cursor_resynchronises_without_reprinting_history() {
    let fixture = fixture();
    let captured = settled_lines(&fixture);
    let session = fixture.session.id.to_string();
    let split = sequence_of(&captured[2]);
    let expected: Vec<&str> = captured
        .iter()
        .map(String::as_str)
        .filter(|line| sequence_of(line) > split)
        .collect();

    let events = journal(&fixture.control, fixture.session.id);
    let head = events
        .last()
        .map(|envelope| envelope.sequence)
        .unwrap_or_default();
    let epoch = worker_node(&fixture.control).node_id;
    let snapshot = fixture.session.clone();
    let scripted = events.clone();
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(move |request, response| {
            if !matches!(
                request,
                ClientRequest::Events(EventsRequest::GetSessionEvents { .. })
            ) {
                return;
            }
            if let Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                stream_epoch, ..
            })) = &response.result
            {
                // A worker whose retained window no longer reaches the cursor
                // answers with a snapshot instead of a batch.
                response.result = Ok(ServerResponse::Events(
                    EventsResponse::SessionEventsSnapshot {
                        session: snapshot.clone(),
                        events: scripted.clone(),
                        oldest_sequence: EventSequence::new(1),
                        latest_sequence: head,
                        stream_epoch: stream_epoch.clone(),
                    },
                ));
            }
        });

    let cursor = temporary_path("stale.json");
    std::fs::write(&cursor, cursor_record(URL, &session, split, Some(&epoch))).unwrap();
    let cursor_text = cursor.to_string_lossy().into_owned();
    let resumed = run(
        &mut client,
        &[
            "events",
            "--session",
            &session,
            "--cursor-file",
            &cursor_text,
            "--connect",
            URL,
        ],
    );
    assert_eq!(resumed.code, exit::OK);
    assert_eq!(lines(&resumed.stdout), expected);

    // The snapshot persisted the head, so a second snapshot prints nothing.
    let replay = run(
        &mut client,
        &[
            "events",
            "--session",
            &session,
            "--cursor-file",
            &cursor_text,
            "--connect",
            URL,
        ],
    );
    assert_eq!(replay.code, exit::OK);
    assert_eq!(replay.stdout, "");
    std::fs::remove_file(&cursor).ok();
}

#[test]
fn a_truncated_snapshot_reports_the_missing_range_instead_of_skipping_it() {
    let fixture = fixture();
    let captured = settled_lines(&fixture);
    let session = fixture.session.id.to_string();
    let events = journal(&fixture.control, fixture.session.id);
    assert!(events.len() > 4, "the run journaled several events");

    // The worker bounds a snapshot to its newest side, so this window starts
    // well above the cursor: everything between them is absent from the
    // response and cannot be paged back by a later snapshot.
    let window = events[events.len() - 2..].to_vec();
    let oldest = window[0].sequence;
    let latest = window[1].sequence;
    let resume_from = sequence_of(&captured[0]);
    assert!(oldest.value() > resume_from.saturating_add(1));
    let expected: Vec<&str> = captured
        .iter()
        .map(String::as_str)
        .filter(|line| {
            let sequence = sequence_of(line);
            sequence == oldest.value() || sequence == latest.value()
        })
        .collect();
    assert_eq!(expected.len(), 2, "the window carries exactly two events");

    let snapshot = fixture.session.clone();
    let scripted = window.clone();
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(move |request, response| {
            if !matches!(
                request,
                ClientRequest::Events(EventsRequest::GetSessionEvents { .. })
            ) {
                return;
            }
            if let Ok(ServerResponse::Events(EventsResponse::SessionEvents {
                stream_epoch, ..
            })) = &response.result
            {
                response.result = Ok(ServerResponse::Events(
                    EventsResponse::SessionEventsSnapshot {
                        session: snapshot.clone(),
                        events: scripted.clone(),
                        oldest_sequence: oldest,
                        latest_sequence: latest,
                        stream_epoch: stream_epoch.clone(),
                    },
                ));
            }
        });

    // Text mode prints the window, names the missing range on stderr, and moves
    // the cursor to the head of the window rather than pretending completeness.
    let cursor = temporary_path("truncated.json");
    std::fs::write(&cursor, cursor_record(URL, &session, resume_from, None)).unwrap();
    let cursor_text = cursor.to_string_lossy().into_owned();
    let outcome = run(
        &mut client,
        &[
            "events",
            "--session",
            &session,
            "--cursor-file",
            &cursor_text,
            "--connect",
            URL,
        ],
    );
    assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
    assert_eq!(lines(&outcome.stdout), expected);
    assert!(
        outcome.stderr.contains(&format!(
            "warning gap {}..{}",
            resume_from + 1,
            oldest.value() - 1
        )),
        "the warning names the missing range: {}",
        outcome.stderr
    );
    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cursor).unwrap()).unwrap();
    assert_eq!(record["after"], latest.value());

    // The `--json` envelope carries the same range as a field.
    std::fs::write(&cursor, cursor_record(URL, &session, resume_from, None)).unwrap();
    let envelope = run(
        &mut client,
        &[
            "events",
            "--session",
            &session,
            "--cursor-file",
            &cursor_text,
            "--json",
            "--connect",
            URL,
        ],
    );
    assert_eq!(envelope.code, exit::OK, "{}", envelope.stderr);
    let value: serde_json::Value = serde_json::from_str(envelope.stdout.trim()).unwrap();
    assert_eq!(value["data"]["gap"]["after"], resume_from);
    assert_eq!(value["data"]["gap"]["before"], oldest.value());
    assert_eq!(
        value["data"]["gap"]["missing"],
        oldest.value() - resume_from - 1
    );
    assert_eq!(value["data"]["events"].as_array().unwrap().len(), 2);

    std::fs::remove_file(&cursor).ok();
}

// 4. The read-only verbs change nothing.

#[test]
fn ls_get_events_and_peek_issue_no_mutation() {
    let fixture = fixture();
    let captured = settled_lines(&fixture);
    let session = fixture.session.id.to_string();
    let before_events = journal(&fixture.control, fixture.session.id);
    let before_session = session_snapshot(&fixture.control, fixture.session.id);

    {
        let mut client = InProcessClient::new(&fixture.backend);
        for arguments in [
            vec!["ls".to_owned()],
            vec!["get".to_owned(), session.clone()],
            vec!["events".to_owned(), "--session".to_owned(), session.clone()],
            vec!["peek".to_owned(), "--session".to_owned(), session.clone()],
        ] {
            let outcome = run_owned(&mut client, &arguments);
            assert_eq!(outcome.code, exit::OK, "{:?}", arguments);
        }
        let events = run_owned(
            &mut client,
            &["events".to_owned(), "--session".to_owned(), session.clone()],
        );
        assert_eq!(events.stdout, captured.join("\n") + "\n");
    }

    assert_eq!(before_events, journal(&fixture.control, fixture.session.id));
    assert_eq!(
        before_session,
        session_snapshot(&fixture.control, fixture.session.id)
    );
}

#[test]
fn a_read_only_scoped_token_can_read_but_cannot_start_a_run() {
    // A token scoped to one workspace and only the capabilities a read needs is
    // the read-only credential the contract promises to support. The same
    // client code runs the read verbs and is refused the one mutation.
    use loom_local::WebSocketTransport;
    use loom_server::{AuthTokenStore, AuthorizationScope, RemoteServer, RemoteServerConfig};

    let backend = InProcessBackend::new();
    let control = backend.connect();
    negotiate(&control);
    let workspace = create_workspace(&control, "read only workspace");
    let session = create_session(&control, workspace.id, "read only session");
    let session_text = session.id.to_string();

    let read_capabilities = CapabilitySet::new([
        Capability::ReadAgentSession,
        Capability::SubscribeSessionEvents,
        Capability::ManageWorkspaces,
        Capability::ReadWorkerNodeStatus,
        Capability::ListProviders,
        Capability::JsonProtocol,
    ]);
    let auth = Arc::new(AuthTokenStore::new());
    auth.insert(
        "read-only-token",
        AuthorizationScope::for_workspaces([workspace.id], read_capabilities),
    )
    .unwrap();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let server =
            RemoteServer::new(backend.clone(), auth, RemoteServerConfig::local_ephemeral())
                .bind()
                .await
                .unwrap();
        let transport = WebSocketTransport::new(server.websocket_url(), "read-only-token");
        let mut client = crate::cli::client::RemoteClient::new(transport.connect().await.unwrap());

        let ls = run_async(&mut client, &["ls"]).await;
        assert_eq!(ls.code, exit::OK, "{}", ls.stderr);
        assert_eq!(ls.stdout, format!("{} read only workspace\n", workspace.id));

        for arguments in [
            vec!["get".to_owned(), session_text.clone()],
            vec![
                "events".to_owned(),
                "--session".to_owned(),
                session_text.clone(),
            ],
            vec![
                "peek".to_owned(),
                "--session".to_owned(),
                session_text.clone(),
            ],
            vec!["node".to_owned()],
            vec!["retention".to_owned(), "get".to_owned()],
            vec!["providers".to_owned(), "list".to_owned()],
        ] {
            let outcome = run_async_owned(&mut client, &arguments).await;
            assert_eq!(outcome.code, exit::OK, "{arguments:?}: {}", outcome.stderr);
        }

        // The read-only token carries none of the operator capabilities, so
        // each write is refused with exit 3 and changes nothing. The key file
        // exists so `set-key` gets past local usage checks and fails at
        // negotiation, before the key is sent.
        let key_file = temporary_path("readonly-provider-key");
        std::fs::write(&key_file, "readonly-token-must-not-send-this\n").unwrap();
        for arguments in [
            vec![
                "retention".to_owned(),
                "set".to_owned(),
                "--window".to_owned(),
                "14d".to_owned(),
            ],
            vec!["delete".to_owned(), session_text.clone()],
            vec![
                "providers".to_owned(),
                "set-key".to_owned(),
                "--provider".to_owned(),
                "openai-compatible".to_owned(),
                "--key-file".to_owned(),
                key_file.display().to_string(),
            ],
        ] {
            let outcome = run_async_owned(&mut client, &arguments).await;
            assert_eq!(
                outcome.code,
                exit::BLOCKED,
                "{arguments:?}: {}",
                outcome.stderr
            );
            assert_eq!(outcome.stdout, "", "{arguments:?}");
            assert!(
                !outcome.stdout.contains("readonly-token-must-not-send-this")
                    && !outcome.stderr.contains("readonly-token-must-not-send-this"),
                "{arguments:?}: {}",
                outcome.stderr
            );
        }
        let _ = std::fs::remove_file(key_file);

        // The token does not carry the capabilities a run needs, so the write
        // side is refused and the read path above still worked.
        let started = run_async(
            &mut client,
            &[
                "run",
                "--workspace",
                &workspace.id.to_string(),
                "--task",
                "a task",
            ],
        )
        .await;
        assert_eq!(started.code, exit::BLOCKED);
        assert_eq!(started.stdout, "");
        assert!(
            started.stderr.contains("authorization_denied"),
            "{}",
            started.stderr
        );

        server.stop().await.unwrap();
    });
    backend.shutdown().unwrap();
}

// 5. The `--json` envelopes and the exit-code classes.

#[test]
fn each_verb_negotiates_only_the_capabilities_its_requests_need() {
    let workspace = WorkspaceId::new().to_string();
    let session = AgentSessionId::new().to_string();
    let run = RunId::new().to_string();
    let task = TaskId::new().to_string();
    let cases: Vec<(Vec<&str>, Vec<Capability>)> = vec![
        (vec!["whoami"], vec![Capability::JsonProtocol]),
        (
            vec!["ls"],
            vec![Capability::JsonProtocol, Capability::ReadAgentSession],
        ),
        (
            vec!["get", &session],
            vec![Capability::JsonProtocol, Capability::ReadAgentSession],
        ),
        (
            vec!["events", "--session", &session],
            vec![Capability::JsonProtocol, Capability::SubscribeSessionEvents],
        ),
        (
            vec!["peek", "--session", &session],
            vec![Capability::JsonProtocol, Capability::SubscribeSessionEvents],
        ),
        (
            vec!["doctor"],
            vec![Capability::JsonProtocol, Capability::ReadWorkerNodeStatus],
        ),
        (
            vec!["run", "--workspace", &workspace, "--task", "a task"],
            vec![
                Capability::JsonProtocol,
                Capability::ReadAgentSession,
                Capability::CreateAgentSession,
                Capability::ManageSessionRepositories,
                Capability::WriteSessionFilesystem,
                Capability::ConfigureApprovalPolicy,
                Capability::StartAgentRun,
                Capability::ListProviders,
            ],
        ),
        (
            vec![
                "run",
                "--workspace",
                &workspace,
                "--task",
                "a task",
                "--model",
                "deterministic/demo",
            ],
            vec![
                Capability::JsonProtocol,
                Capability::ReadAgentSession,
                Capability::CreateAgentSession,
                Capability::ManageSessionRepositories,
                Capability::WriteSessionFilesystem,
                Capability::ConfigureApprovalPolicy,
                Capability::StartAgentRun,
            ],
        ),
        (
            vec![
                "run",
                "--workspace",
                &workspace,
                "--task",
                "a task",
                "--new",
            ],
            vec![
                Capability::JsonProtocol,
                Capability::CreateAgentSession,
                Capability::ManageSessionRepositories,
                Capability::WriteSessionFilesystem,
                Capability::ConfigureApprovalPolicy,
                Capability::StartAgentRun,
                Capability::ListProviders,
            ],
        ),
        (
            vec!["send", "--run", &run, "--text", "go"],
            vec![
                Capability::JsonProtocol,
                Capability::ControlAgentRun,
                Capability::ReadAgentRun,
            ],
        ),
        (
            vec!["answer", "--run", &run, "--text", "yes"],
            vec![
                Capability::JsonProtocol,
                Capability::ControlAgentRun,
                Capability::ReadAgentRun,
            ],
        ),
        (
            vec!["approve", "--run", &run, "--tool-call", &run],
            vec![
                Capability::JsonProtocol,
                Capability::ApproveAgentAction,
                Capability::ReadAgentRun,
            ],
        ),
        (
            vec!["deny", "--run", &run, "--tool-call", &run],
            vec![
                Capability::JsonProtocol,
                Capability::ApproveAgentAction,
                Capability::ReadAgentRun,
            ],
        ),
        (
            vec!["stop", "--run", &run],
            vec![
                Capability::JsonProtocol,
                Capability::ControlAgentRun,
                Capability::ReadAgentRun,
            ],
        ),
        (
            vec!["stop", "--run", &run, "--session", &session, "--archive"],
            vec![
                Capability::JsonProtocol,
                Capability::ControlAgentRun,
                Capability::ReadAgentRun,
                Capability::ControlAgentSession,
            ],
        ),
        (
            vec!["wait", "--session", &session],
            vec![
                Capability::JsonProtocol,
                Capability::ReadAgentSession,
                Capability::ReadAgentRun,
            ],
        ),
        (
            vec!["status", "--session", &session],
            vec![
                Capability::JsonProtocol,
                Capability::ReadAgentSession,
                Capability::ReadUsage,
            ],
        ),
        (
            vec!["status", "--session", &session, "--tree"],
            vec![
                Capability::JsonProtocol,
                Capability::ReadAgentSession,
                Capability::ReadUsage,
                Capability::ReadProject,
            ],
        ),
        (
            vec!["liveness", "--session", &session],
            vec![Capability::JsonProtocol, Capability::ReadAgentSession],
        ),
        (
            vec!["node"],
            vec![Capability::JsonProtocol, Capability::ReadWorkerNodeStatus],
        ),
        (
            vec!["retention", "get"],
            vec![Capability::JsonProtocol, Capability::ReadWorkerNodeStatus],
        ),
        (
            vec!["retention", "set", "--window", "14d"],
            vec![
                Capability::JsonProtocol,
                Capability::ReadWorkerNodeStatus,
                Capability::ConfigureArchiveRetention,
            ],
        ),
        (
            vec!["cache", "prune"],
            vec![Capability::JsonProtocol, Capability::ReadAgentSession],
        ),
        (
            vec!["providers", "list"],
            vec![Capability::JsonProtocol, Capability::ListProviders],
        ),
        (
            vec!["models", "list"],
            vec![Capability::JsonProtocol, Capability::ListProviders],
        ),
        (
            vec![
                "providers",
                "set-key",
                "--provider",
                "openai",
                "--from-env",
                "OPENAI_API_KEY",
            ],
            vec![Capability::JsonProtocol, Capability::ConfigureProviders],
        ),
        (
            vec!["providers", "login", "--provider", "github-copilot"],
            vec![Capability::JsonProtocol, Capability::ConfigureProviders],
        ),
        (
            vec!["providers", "login-status", "--login-id", "login-1"],
            vec![Capability::JsonProtocol, Capability::ConfigureProviders],
        ),
        (
            vec!["delete", &session],
            vec![
                Capability::JsonProtocol,
                Capability::ReadProject,
                Capability::DeleteAgentSession,
            ],
        ),
        (
            vec!["session", "archive", &session],
            vec![
                Capability::JsonProtocol,
                Capability::ReadProject,
                Capability::ControlAgentSession,
            ],
        ),
        (
            vec!["session", "delete", &session],
            vec![
                Capability::JsonProtocol,
                Capability::ReadProject,
                Capability::DeleteAgentSession,
            ],
        ),
        (
            vec!["project", "archive", &session],
            vec![
                Capability::JsonProtocol,
                Capability::ReadProject,
                Capability::ControlAgentSession,
            ],
        ),
        (
            vec!["project", "delete", &session],
            vec![
                Capability::JsonProtocol,
                Capability::ReadProject,
                Capability::DeleteAgentSession,
            ],
        ),
        (
            vec![
                "project", "worktree", "cleanup", &session, "--task", &task, "--keep",
            ],
            vec![
                Capability::JsonProtocol,
                Capability::ReadProject,
                Capability::CleanupProjectChildWorktree,
            ],
        ),
        (
            vec!["project", "worktrees", &session],
            vec![Capability::JsonProtocol, Capability::ReadProject],
        ),
        (
            vec!["project", "worktree", "get", &session, "--task", &task],
            vec![Capability::JsonProtocol, Capability::ReadProject],
        ),
        (
            vec!["project", "worktree", "diff", &session, "--task", &task],
            vec![
                Capability::JsonProtocol,
                Capability::ReadProject,
                Capability::ReadProjectChildReview,
            ],
        ),
        (
            vec![
                "project",
                "worktree",
                "integrate",
                &session,
                "--task",
                &task,
            ],
            vec![
                Capability::JsonProtocol,
                Capability::ReadProject,
                Capability::IntegrateProjectChild,
            ],
        ),
        (
            vec!["project", "get", &session],
            vec![Capability::JsonProtocol, Capability::ReadProject],
        ),
        (
            vec!["project", "tree", &session],
            vec![Capability::JsonProtocol, Capability::ReadProject],
        ),
        (
            vec!["project", "tasks", &session],
            vec![Capability::JsonProtocol, Capability::ReadProject],
        ),
        (
            vec!["project", "children", &session],
            vec![
                Capability::JsonProtocol,
                Capability::ReadProject,
                Capability::ReadAgentSession,
            ],
        ),
        (
            vec!["project", "messages", &session],
            vec![
                Capability::JsonProtocol,
                Capability::ReadProject,
                Capability::ReadProjectAgentMessages,
            ],
        ),
        (
            vec!["project", "send", &session, "--text", "go"],
            vec![
                Capability::JsonProtocol,
                Capability::ReadProject,
                Capability::ReadAgentSession,
                Capability::ReadAgentRun,
                Capability::ControlAgentRun,
            ],
        ),
        (
            vec!["project", "child", "pause", &task, "--session", &session],
            vec![
                Capability::JsonProtocol,
                Capability::ReadProject,
                Capability::ControlProjectChild,
            ],
        ),
        (
            vec!["result", "--session", &session],
            vec![
                Capability::JsonProtocol,
                Capability::ReadSessionFilesystem,
                Capability::ReadVcsStatus,
                Capability::ReadVcsDiff,
                Capability::ReadSessionTaskEvidence,
            ],
        ),
    ];
    for (arguments, expected) in cases {
        let invocation = invocation(&arguments);
        assert_eq!(
            verbs::used_capabilities(&invocation.verb),
            CapabilitySet::new(expected),
            "{arguments:?}"
        );
    }
}

/// A stdout whose reader went away, as when `events` is piped into `head`.
struct ClosedPipe;

impl std::io::Write for ClosedPipe {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_closed_stdout_is_a_clean_stop() {
    let fixture = fixture();
    let mut client = InProcessClient::new(&fixture.backend);
    let arguments: Vec<String> = vec![
        "events".to_owned(),
        "--session".to_owned(),
        fixture.session.id.to_string(),
    ];
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut out = ClosedPipe;
    let mut err = Vec::new();
    let code = runtime.block_on(run_command(&mut client, &arguments, &mut out, &mut err));
    assert_eq!(code, exit::OK, "a closed pipe is not an error");
    assert!(err.is_empty(), "nothing is reported for a closed pipe");
}

#[test]
fn json_envelopes_and_error_exit_codes_are_pinned() {
    let fixture = fixture();
    let mut client = InProcessClient::new(&fixture.backend);

    let success = run(&mut client, &["whoami", "--json"]);
    assert_eq!(success.code, exit::OK);
    let envelope: serde_json::Value = serde_json::from_str(success.stdout.trim()).unwrap();
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["verb"], "whoami");
    assert_eq!(
        envelope["data"]["participant"],
        serde_json::json!({ "kind": "operator" }),
        "an operator token names its kind instead of null"
    );
    assert_eq!(
        envelope["request_id"].as_str().map(str::len),
        Some(36),
        "a UUID request id"
    );

    let doctor = run(&mut client, &["doctor", "--json"]);
    assert_eq!(doctor.code, exit::OK, "{}", doctor.stderr);
    assert_eq!(
        json_envelope(&doctor)["data"]["participant"],
        serde_json::json!({ "kind": "operator" }),
        "doctor reports the same operator identity"
    );

    let usage = run(&mut client, &["get", "--json"]);
    assert_eq!(usage.code, exit::USAGE);
    let envelope: serde_json::Value = serde_json::from_str(usage.stdout.trim()).unwrap();
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["verb"], "get");
    assert_eq!(envelope["request_id"], serde_json::Value::Null);
    assert_eq!(envelope["error"]["code"], "invalid_request");
    assert_eq!(envelope["error"]["retryable"], false);
    assert_eq!(envelope["error"]["exit_code"], 2);
    assert_eq!(usage.stderr, "");

    let missing_id = AgentSessionId::new().to_string();
    let missing = run(&mut client, &["get", &missing_id, "--json"]);
    assert_eq!(missing.code, exit::GONE);
    let envelope: serde_json::Value = serde_json::from_str(missing.stdout.trim()).unwrap();
    assert_eq!(envelope["error"]["code"], "not_found");
    assert_eq!(envelope["error"]["exit_code"], 5);
    assert_eq!(
        envelope["request_id"].as_str().map(str::len),
        Some(36),
        "the failing request id"
    );

    // A worker that speaks another protocol version is a mismatch.
    let mut incompatible =
        Wrapped::new(InProcessClient::new(&fixture.backend)).before(|envelope| {
            if let ClientRequest::Control(ControlRequest::Negotiate { client_version, .. }) =
                &mut envelope.request
            {
                *client_version = ProtocolVersion::new(99, 0);
            }
        });
    let mismatch = run(&mut incompatible, &["doctor", "--json"]);
    assert_eq!(mismatch.code, exit::MISMATCH);
    let envelope: serde_json::Value = serde_json::from_str(mismatch.stdout.trim()).unwrap();
    assert_eq!(envelope["verb"], "doctor");
    assert_eq!(envelope["error"]["code"], "unsupported_protocol");
    assert_eq!(envelope["error"]["exit_code"], 6);

    // A connection that never delivers the request is a transport failure.
    let mut offline = OfflineClient;
    let unreachable = run(&mut offline, &["whoami", "--json"]);
    assert_eq!(unreachable.code, exit::UNREACHABLE);
    let envelope: serde_json::Value = serde_json::from_str(unreachable.stdout.trim()).unwrap();
    assert_eq!(envelope["error"]["code"], "request_cancelled");
    assert_eq!(envelope["error"]["exit_code"], 7);
}

/// A client whose connection is already gone.
struct OfflineClient;

impl Client for OfflineClient {
    fn request<'a>(
        &'a mut self,
        _envelope: RequestEnvelope,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ResponseEnvelope, loom_core::LoomError>> + 'a>,
    > {
        Box::pin(async move {
            Err(loom_core::LoomError::new(
                loom_core::ErrorCode::RequestCancelled,
                "the connection is closed",
                true,
            ))
        })
    }
}

#[test]
fn every_exit_code_class_is_mapped() {
    use loom_core::ErrorCode::*;
    for code in [
        ApprovalRequired,
        CapabilityDenied,
        AuthorizationDenied,
        WorkspaceAccessDenied,
    ] {
        assert_eq!(exit::for_code(code), exit::BLOCKED, "{code}");
    }
    for code in [DeadlineExceeded, Backpressure] {
        assert_eq!(exit::for_code(code), exit::TIMEOUT, "{code}");
    }
    for code in [NotFound, InvalidState] {
        assert_eq!(exit::for_code(code), exit::GONE, "{code}");
    }
    for code in [
        UnsupportedProtocol,
        AuthenticationRequired,
        AuthenticationFailed,
    ] {
        assert_eq!(exit::for_code(code), exit::MISMATCH, "{code}");
    }
    for code in [Internal, InvalidRequest, Conflict, Persistence, Vcs] {
        assert_eq!(exit::for_code(code), exit::INTERNAL, "{code}");
    }
    assert_eq!(exit::OK, 0);
    assert_eq!(exit::USAGE, 2);
    assert_eq!(exit::UNREACHABLE, 7);
    assert_eq!(
        exit::for_connect_error(&loom_core::LoomError::new(
            AuthenticationFailed,
            "rejected",
            false
        )),
        exit::MISMATCH
    );
    assert_eq!(
        exit::for_connect_error(&loom_core::LoomError::new(
            loom_core::ErrorCode::InvalidRequest,
            "bad url",
            false
        )),
        exit::UNREACHABLE
    );
}

// 6. The token never reaches the command line or any output.

#[test]
fn following_a_session_stops_after_the_run_completes() {
    // The journal is settled first so the follow loop meets its stop condition
    // in the first batch: `--follow` has no iteration bound of its own, and this
    // test must never depend on how fast a run finishes.
    let fixture = fixture();
    let captured = settled_lines(&fixture);
    assert!(
        captured.iter().any(|line| line.contains(" run_completed ")),
        "the settled journal includes the completed run: {captured:?}"
    );
    let session = fixture.session.id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);
    let followed = run(&mut client, &["events", "--session", &session, "--follow"]);
    assert_eq!(followed.code, exit::OK);
    assert_eq!(followed.stdout, captured.join("\n") + "\n");
}

#[test]
fn following_with_a_timeout_flushes_the_cursor_and_reports_a_deadline() {
    // A session that never completes a run: the journal holds only its creation
    // event, so a bounded follow has nothing to deliver after it and must reach
    // its deadline instead of waiting forever.
    let fixture = fixture();
    let session = fixture.session.id.to_string();
    let cursor = temporary_path("follow-timeout-cursor");
    let _ = std::fs::remove_file(&cursor);
    let cursor_path = cursor.to_str().unwrap().to_owned();
    let mut client = InProcessClient::new(&fixture.backend);

    let started = std::time::Instant::now();
    let timed_out = run(
        &mut client,
        &[
            "events",
            "--session",
            &session,
            "--follow",
            "--timeout",
            "1",
            "--cursor-file",
            &cursor_path,
        ],
    );
    assert_eq!(timed_out.code, exit::TIMEOUT, "{}", timed_out.stderr);
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "the bound is honoured rather than a best effort"
    );
    assert!(
        timed_out.stderr.contains("deadline_exceeded"),
        "{}",
        timed_out.stderr
    );
    assert!(
        timed_out.stderr.contains("deadline of 1s"),
        "{}",
        timed_out.stderr
    );

    // The delivered events were printed, and the cursor holds exactly the last
    // of them, so the next run resumes there.
    let delivered = timed_out
        .stdout
        .lines()
        .last()
        .unwrap_or_else(|| panic!("no delivered event: {:?}", timed_out.stdout));
    let last_sequence = sequence_of(delivered);
    let stored: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cursor).unwrap()).unwrap();
    assert_eq!(stored["after"].as_u64(), Some(last_sequence));
    assert_eq!(stored["session_id"], session.as_str());

    // `--json` buffers the events into one envelope, so the deadline must keep
    // them: the envelope is successful with exit 4, it carries every event the
    // follow delivered, and the cursor names the last of them, so a resumed run
    // neither reprints nor skips one.
    let json_cursor = temporary_path("follow-timeout-json-cursor");
    let _ = std::fs::remove_file(&json_cursor);
    let json_cursor_path = json_cursor.to_str().unwrap().to_owned();
    let json_timeout = run(
        &mut client,
        &[
            "events",
            "--session",
            &session,
            "--follow",
            "--timeout",
            "1",
            "--json",
            "--cursor-file",
            &json_cursor_path,
        ],
    );
    assert_eq!(json_timeout.code, exit::TIMEOUT, "{}", json_timeout.stderr);
    let envelope = json_envelope(&json_timeout);
    assert_eq!(envelope["ok"], true, "{envelope}");
    assert_eq!(envelope["verb"], "events");
    assert_eq!(envelope["data"]["timed_out"], true, "{envelope}");
    let events = envelope["data"]["events"]
        .as_array()
        .unwrap_or_else(|| panic!("no delivered events: {envelope}"));
    let delivered: Vec<u64> = events
        .iter()
        .map(|event| event["seq"].as_u64().expect("a delivered sequence"))
        .collect();
    assert!(
        !delivered.is_empty(),
        "the events delivered before the deadline are in the envelope: {envelope}"
    );
    assert!(
        delivered.windows(2).all(|pair| pair[0] < pair[1]),
        "the delivered events are in journal order: {delivered:?}"
    );
    assert_eq!(
        envelope["data"]["after"].as_u64(),
        delivered.last().copied(),
        "the reported position is the last delivered event: {envelope}"
    );
    let stored: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&json_cursor).unwrap()).unwrap();
    assert_eq!(
        stored["after"].as_u64(),
        delivered.last().copied(),
        "the cursor holds the last delivered event, so a resume continues past it"
    );
    assert_eq!(json_timeout.stderr, "", "--json reports on stdout alone");

    let _ = std::fs::remove_file(&cursor);
    let _ = std::fs::remove_file(&json_cursor);
}

#[test]
fn a_timeout_without_follow_is_a_usage_error() {
    let fixture = fixture();
    let session = fixture.session.id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    let plain = run(
        &mut client,
        &["events", "--session", &session, "--timeout", "5"],
    );
    assert_eq!(plain.code, exit::USAGE, "{}", plain.stderr);
    assert_eq!(plain.stdout, "");
    assert!(plain.stderr.contains("events --follow"), "{}", plain.stderr);

    let zero = run(
        &mut client,
        &[
            "events",
            "--session",
            &session,
            "--follow",
            "--timeout",
            "0",
        ],
    );
    assert_eq!(zero.code, exit::USAGE, "{}", zero.stderr);
    assert!(zero.stderr.contains("greater than zero"), "{}", zero.stderr);
}

#[test]
fn the_token_is_only_accepted_from_a_file() {
    let fixture = fixture();
    let secret = "s3cr3t-token-value";
    let mut client = InProcessClient::new(&fixture.backend);

    let rejected = run(&mut client, &["whoami", "--token", secret]);
    assert_eq!(rejected.code, exit::USAGE);
    assert!(
        rejected.stderr.contains("token must come from a file"),
        "{}",
        rejected.stderr
    );
    assert!(rejected.stderr.contains("--token-file"));

    let as_equals = run(&mut client, &[&format!("--token={secret}"), "whoami"]);
    assert_eq!(as_equals.code, exit::USAGE);

    let as_json = run(&mut client, &["whoami", "--json", "--token", secret]);
    assert_eq!(as_json.code, exit::USAGE);
    let envelope: serde_json::Value = serde_json::from_str(as_json.stdout.trim()).unwrap();
    assert_eq!(envelope["error"]["code"], "invalid_request");

    for output in [
        &rejected.stdout,
        &rejected.stderr,
        &as_equals.stdout,
        &as_equals.stderr,
        &as_json.stdout,
        &as_json.stderr,
    ] {
        assert!(!output.contains(secret), "the token leaked: {output}");
        assert!(!output.contains("WebSocketTransport"), "{output}");
        assert!(!output.contains("bearer_token"), "{output}");
    }
}

// 8. The control verbs: send, answer, approve, deny, stop, wait, status,
// liveness, result, and `run --new`.

/// Waits for the session's latest run to reach `wanted` and returns the
/// projection that carries it. A run that is awaiting approval also has to
/// carry its pending tool call: the state and the call are written separately,
/// so a projection can report the state one read before it carries the call.
fn await_run_state(
    connection: &InProcessConnection,
    session_id: AgentSessionId,
    wanted: AgentRunState,
) -> AgentSessionSnapshotProjection {
    for _ in 0..1200 {
        let projection = session_projection(connection, session_id);
        if let Some(active) = &projection.active_run
            && active.run.state == wanted
            && (wanted != AgentRunState::AwaitingApproval || active.pending_approval.is_some())
        {
            return projection;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the run never reached {wanted:?}");
}

/// Pins the auto-approval policy so the deterministic run finishes without a
/// person's decision.
fn pin_auto_policy(connection: &InProcessConnection, session_id: AgentSessionId) {
    let response = connection.request(RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::SetSessionApprovalPolicy {
            session_id,
            policy: ApprovalPolicy::auto_approve(),
            auto_approve_actions: Some(true),
        },
    )));
    assert!(
        matches!(
            response.result,
            Ok(ServerResponse::Session(SessionResponse::ApprovalPolicy(_)))
        ),
        "approval policy: {:?}",
        response.result
    );
}

/// Pins the shipped default policy, so the deterministic run stops on its
/// first write and parks on an approval.
fn pin_default_policy(connection: &InProcessConnection, session_id: AgentSessionId) {
    let response = connection.request(RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::SetSessionApprovalPolicy {
            session_id,
            policy: ApprovalPolicy::default(),
            auto_approve_actions: Some(false),
        },
    )));
    assert!(
        matches!(
            response.result,
            Ok(ServerResponse::Session(SessionResponse::ApprovalPolicy(_)))
        ),
        "approval policy: {:?}",
        response.result
    );
}

/// Polls the journal until `done` accepts one event, so a test never depends
/// on a fixed sleep to observe a run's progress.
fn await_event(
    connection: &InProcessConnection,
    session_id: AgentSessionId,
    done: impl Fn(&ServerEvent) -> bool,
) {
    for _ in 0..1200 {
        if journal(connection, session_id)
            .iter()
            .any(|envelope| done(&envelope.event))
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the expected event never arrived");
}

fn json_envelope(outcome: &Outcome) -> serde_json::Value {
    serde_json::from_str(outcome.stdout.trim()).unwrap_or_else(|error| {
        panic!(
            "'{out}' is not one JSON envelope: {error}",
            out = outcome.stdout
        )
    })
}

#[test]
fn send_directs_a_run_and_retries_once_after_a_stale_revision() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    pin_auto_policy(&fixture.control, session_id);
    let run_id = start_run(&fixture.control, session_id);
    await_run_state(&fixture.control, session_id, AgentRunState::Completed);

    // The first direction is deliberately stale, so the worker answers a
    // conflict and the client has to re-read and retry exactly once.
    let sends = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let hook = std::rc::Rc::clone(&sends);
    let mut client = Wrapped::new(InProcessClient::new(&fixture.backend)).before(move |envelope| {
        if let ClientRequest::Collaboration(CollaborationRequest::DirectAgent {
            expected, ..
        }) = &mut envelope.request
        {
            hook.set(hook.get() + 1);
            if hook.get() == 1 {
                expected.action_sequence += 1;
            }
        }
    });
    let run_text = run_id.to_string();
    let directed = run(
        &mut client,
        &["send", "--run", &run_text, "--text", "follow up"],
    );
    assert_eq!(directed.code, exit::OK, "{}", directed.stderr);
    assert_eq!(directed.stderr, "");
    assert!(
        directed.stdout.starts_with(&format!("sent {run_id} ")),
        "{}",
        directed.stdout
    );
    assert_eq!(sends.get(), 2, "one stale direction and one retry");

    // The direction reached the run and continues it.
    await_event(&fixture.control, session_id, |event| {
        matches!(
            event,
            ServerEvent::Agent {
                event: AgentEvent::UserMessage { text, .. }
            } if text.contains("follow up")
        )
    });
    // It is attributed to the token's participant, which for this operator
    // connection is the operator.
    await_event(&fixture.control, session_id, |event| {
        matches!(
            event,
            ServerEvent::Collaboration { entry }
                if entry.author == Author::Operator
                    && matches!(
                        &entry.kind,
                        CollaborationEntryKind::AgentDirection { text }
                            if text.contains("follow up")
                    )
        )
    });

    // The same verb in `--json` reports the action, the run, and the revision.
    let as_json = run(
        &mut client,
        &["send", "--json", "--run", &run_text, "--text", "again"],
    );
    assert_eq!(as_json.code, exit::OK, "{}", as_json.stderr);
    let envelope = json_envelope(&as_json);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["verb"], "send");
    assert_eq!(envelope["data"]["action"], "send");
    assert_eq!(envelope["data"]["run"]["id"], run_text);
    assert!(envelope["data"]["revision"]["action_sequence"].is_number());
}

#[test]
fn approve_and_deny_resolve_the_pending_tool_call() {
    for (verb, printed) in [("approve", "approved"), ("deny", "denied")] {
        let fixture = fixture();
        let session_id = fixture.session.id;
        pin_default_policy(&fixture.control, session_id);
        let run_id = start_run(&fixture.control, session_id);
        let projection = await_run_state(
            &fixture.control,
            session_id,
            AgentRunState::AwaitingApproval,
        );
        let call = projection
            .active_run
            .as_ref()
            .and_then(|active| active.pending_approval.as_ref())
            .map(|call| call.id)
            .expect("the run is parked on a tool call");
        let mut client = InProcessClient::new(&fixture.backend);
        let run_text = run_id.to_string();
        let call_text = call.to_string();
        let arguments = [verb, "--run", &run_text, "--tool-call", &call_text];
        let arguments = if verb == "deny" {
            vec![
                arguments[0],
                arguments[1],
                arguments[2],
                arguments[3],
                arguments[4],
                "--reason",
                "not now",
            ]
        } else {
            arguments.to_vec()
        };
        let outcome = run(&mut client, &arguments);
        assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
        assert!(
            outcome
                .stdout
                .starts_with(&format!("{printed} {call} {run_id} ")),
            "{}",
            outcome.stdout
        );

        // The worker recorded the decision for exactly this call.
        let approved = verb == "approve";
        await_event(&fixture.control, session_id, |event| {
            matches!(
                event,
                ServerEvent::Agent {
                    event: AgentEvent::ToolApprovalDecided {
                        tool_call_id,
                        decision,
                        ..
                    }
                } if *tool_call_id == call
                    && matches!(
                        decision,
                        loom_protocol::ApprovalDecision::Approved
                    ) == approved
            )
        });
    }
}

#[test]
fn approve_retries_once_after_a_stale_revision() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    pin_default_policy(&fixture.control, session_id);
    let run_id = start_run(&fixture.control, session_id);
    let projection = await_run_state(
        &fixture.control,
        session_id,
        AgentRunState::AwaitingApproval,
    );
    let call = projection
        .active_run
        .as_ref()
        .and_then(|active| active.pending_approval.as_ref())
        .map(|call| call.id)
        .expect("the run is parked on a tool call");

    let controls = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let hook = std::rc::Rc::clone(&controls);
    let mut client = Wrapped::new(InProcessClient::new(&fixture.backend)).before(move |envelope| {
        if let ClientRequest::Collaboration(CollaborationRequest::ControlRun { expected, .. }) =
            &mut envelope.request
        {
            hook.set(hook.get() + 1);
            if hook.get() == 1 {
                expected.control_revision += 1;
            }
        }
    });
    let outcome = run(
        &mut client,
        &[
            "approve",
            "--run",
            &run_id.to_string(),
            "--tool-call",
            &call.to_string(),
        ],
    );
    assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
    assert_eq!(controls.get(), 2, "one stale approval and one retry");
    await_event(&fixture.control, session_id, |event| {
        matches!(
            event,
            ServerEvent::Agent {
                event: AgentEvent::ToolApprovalDecided { tool_call_id, .. }
            } if *tool_call_id == call
        )
    });
}

#[test]
fn answer_reports_a_run_that_is_not_waiting_and_prints_an_answer_when_one_is() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    pin_auto_policy(&fixture.control, session_id);
    let run_id = start_run(&fixture.control, session_id);
    await_run_state(&fixture.control, session_id, AgentRunState::Completed);
    let run_text = run_id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    // A run that is not waiting refuses an answer with a stable code.
    let refused = run(
        &mut client,
        &["answer", "--run", &run_text, "--text", "yes"],
    );
    assert_eq!(refused.code, exit::GONE, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("invalid_state"),
        "{}",
        refused.stderr
    );

    // The verb itself is exercised against a real accepted run action: the
    // question path needs a run parked on a question, which the deterministic
    // provider never produces, so the request is routed to a direction after
    // asserting the answer request was what the verb built. The server-side
    // answer semantics are covered by the loom-server collaboration test.
    let mut rewired = Wrapped::new(InProcessClient::new(&fixture.backend)).before(|envelope| {
        if let ClientRequest::Collaboration(CollaborationRequest::AnswerAgentQuestion {
            run_id,
            expected,
            text,
        }) = envelope.request.clone()
        {
            envelope.request = ClientRequest::Collaboration(CollaborationRequest::DirectAgent {
                run_id,
                expected,
                text,
            });
        }
    });
    let answered = run(
        &mut rewired,
        &["answer", "--run", &run_text, "--text", "yes"],
    );
    assert_eq!(answered.code, exit::OK, "{}", answered.stderr);
    assert!(
        answered.stdout.starts_with(&format!("answered {run_id} ")),
        "{}",
        answered.stdout
    );
}

#[test]
fn stop_interrupts_archives_and_reports_a_finished_run() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    pin_default_policy(&fixture.control, session_id);
    let run_id = start_run(&fixture.control, session_id);
    await_run_state(
        &fixture.control,
        session_id,
        AgentRunState::AwaitingApproval,
    );
    let mut client = InProcessClient::new(&fixture.backend);

    let stopped = run(&mut client, &["stop", "--run", &run_id.to_string()]);
    assert_eq!(stopped.code, exit::OK, "{}", stopped.stderr);
    assert_eq!(stopped.stdout, format!("stopped {run_id} cancelled\n"));

    // A run that already finished refuses to be stopped, and nothing changes.
    let again = run(&mut client, &["stop", "--run", &run_id.to_string()]);
    assert_eq!(again.code, exit::GONE, "{}", again.stderr);
    assert!(again.stderr.contains("invalid_state"), "{}", again.stderr);

    // `--archive` archives the session only after the interrupt succeeded.
    // A cancelled session accepts no second run, so this uses a fresh session.
    let other = create_session(&fixture.control, fixture.workspace.id, "archive me");
    pin_default_policy(&fixture.control, other.id);
    let second = start_run(&fixture.control, other.id);
    await_run_state(&fixture.control, other.id, AgentRunState::AwaitingApproval);
    let archived = run(
        &mut client,
        &[
            "stop",
            "--run",
            &second.to_string(),
            "--session",
            &other.id.to_string(),
            "--archive",
        ],
    );
    assert_eq!(archived.code, exit::OK, "{}", archived.stderr);
    assert_eq!(
        archived.stdout,
        format!("stopped {second} cancelled\narchived {}\n", other.id)
    );
    assert_eq!(
        session_snapshot(&fixture.control, other.id).state,
        AgentSessionState::Archived
    );
}

#[test]
fn stop_refuses_a_stale_revision_unless_the_flag_allows_a_retry() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    pin_default_policy(&fixture.control, session_id);
    let run_id = start_run(&fixture.control, session_id);
    await_run_state(
        &fixture.control,
        session_id,
        AgentRunState::AwaitingApproval,
    );

    let controls = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let hook = std::rc::Rc::clone(&controls);
    let mut stale = Wrapped::new(InProcessClient::new(&fixture.backend)).before(move |envelope| {
        if let ClientRequest::Collaboration(CollaborationRequest::ControlRun { expected, .. }) =
            &mut envelope.request
        {
            hook.set(hook.get() + 1);
            expected.action_sequence += 1;
        }
    });
    let refused = run(&mut stale, &["stop", "--run", &run_id.to_string()]);
    assert_eq!(refused.code, exit::INTERNAL, "{}", refused.stderr);
    assert!(refused.stderr.contains("conflict"), "{}", refused.stderr);
    assert_eq!(controls.get(), 1, "stop does not retry by default");
    assert_eq!(
        session_projection(&fixture.control, session_id)
            .active_run
            .expect("the run is still there")
            .run
            .state,
        AgentRunState::AwaitingApproval,
        "a refused stop changes nothing"
    );

    let mut retrying = Wrapped::new(InProcessClient::new(&fixture.backend)).before({
        let controls = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let hook = std::rc::Rc::clone(&controls);
        move |envelope| {
            if let ClientRequest::Collaboration(CollaborationRequest::ControlRun {
                expected, ..
            }) = &mut envelope.request
            {
                hook.set(hook.get() + 1);
                if hook.get() == 1 {
                    expected.action_sequence += 1;
                }
            }
        }
    });
    let stopped = run(
        &mut retrying,
        &["stop", "--run", &run_id.to_string(), "--retry-on-conflict"],
    );
    assert_eq!(stopped.code, exit::OK, "{}", stopped.stderr);
    assert_eq!(stopped.stdout, format!("stopped {run_id} cancelled\n"));
}

#[test]
fn every_control_verb_reports_a_json_envelope() {
    for (verb, action) in [("approve", "approve"), ("deny", "deny")] {
        let fixture = fixture();
        let session_id = fixture.session.id;
        pin_default_policy(&fixture.control, session_id);
        let run_id = start_run(&fixture.control, session_id);
        let projection = await_run_state(
            &fixture.control,
            session_id,
            AgentRunState::AwaitingApproval,
        );
        let call = projection
            .active_run
            .as_ref()
            .and_then(|active| active.pending_approval.as_ref())
            .map(|call| call.id)
            .expect("the run is parked on a tool call");
        let run_text = run_id.to_string();
        let call_text = call.to_string();
        let mut client = InProcessClient::new(&fixture.backend);
        let outcome = run(
            &mut client,
            &[
                verb,
                "--json",
                "--run",
                &run_text,
                "--tool-call",
                &call_text,
            ],
        );
        assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
        let envelope = json_envelope(&outcome);
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["verb"], verb);
        assert_eq!(envelope["data"]["action"], action);
        assert_eq!(envelope["data"]["tool_call_id"], call_text.as_str());
        assert_eq!(envelope["data"]["run"]["id"], run_text.as_str());
    }

    let stop_fixture = fixture();
    let stop_session = stop_fixture.session.id;
    pin_default_policy(&stop_fixture.control, stop_session);
    let stop_run = start_run(&stop_fixture.control, stop_session);
    await_run_state(
        &stop_fixture.control,
        stop_session,
        AgentRunState::AwaitingApproval,
    );
    let mut stop_client = InProcessClient::new(&stop_fixture.backend);
    let stopped = run(
        &mut stop_client,
        &["stop", "--json", "--run", &stop_run.to_string()],
    );
    assert_eq!(stopped.code, exit::OK, "{}", stopped.stderr);
    let envelope = json_envelope(&stopped);
    assert_eq!(envelope["verb"], "stop");
    assert_eq!(envelope["data"]["action"], "stop");
    assert_eq!(envelope["data"]["run"]["state"], "cancelled");
    assert_eq!(envelope["data"]["archived"], serde_json::Value::Null);

    // `answer` needs a run parked on a question, which the deterministic
    // provider never produces; route its request to a direction so the
    // envelope path is exercised against a real accepted action.
    let answer_fixture = fixture();
    let answer_session = answer_fixture.session.id;
    pin_auto_policy(&answer_fixture.control, answer_session);
    let answer_run = start_run(&answer_fixture.control, answer_session);
    await_run_state(
        &answer_fixture.control,
        answer_session,
        AgentRunState::Completed,
    );
    let mut rewired =
        Wrapped::new(InProcessClient::new(&answer_fixture.backend)).before(|envelope| {
            if let ClientRequest::Collaboration(CollaborationRequest::AnswerAgentQuestion {
                run_id,
                expected,
                text,
            }) = envelope.request.clone()
            {
                envelope.request =
                    ClientRequest::Collaboration(CollaborationRequest::DirectAgent {
                        run_id,
                        expected,
                        text,
                    });
            }
        });
    let answered = run(
        &mut rewired,
        &[
            "answer",
            "--json",
            "--run",
            &answer_run.to_string(),
            "--text",
            "yes",
        ],
    );
    assert_eq!(answered.code, exit::OK, "{}", answered.stderr);
    let envelope = json_envelope(&answered);
    assert_eq!(envelope["verb"], "answer");
    assert_eq!(envelope["data"]["action"], "answer");
}

// 6b. Idempotency keys on the mutating control verbs. A `--request-id` names
// the verb's own mutation, so a repeated key is answered from the worker's
// cache and the envelope says so, while a key never makes the run accept what
// it would refuse without one.

/// The revision the worker reports for one run, which is what a mutating
/// control request names as its expected revision.
fn run_revision(connection: &InProcessConnection, run_id: RunId) -> RunRevision {
    match connection
        .request(RequestEnvelope::new(ClientRequest::Collaboration(
            CollaborationRequest::GetRunRevision { run_id },
        )))
        .result
    {
        Ok(ServerResponse::Collaboration(CollaborationResponse::RunRevision {
            revision, ..
        })) => revision,
        other => panic!("unexpected run revision response: {other:?}"),
    }
}

/// A client that answers `Collaboration/GetRunRevision` with `revision`.
///
/// The worker replays only the request it already answered, and a control
/// request carries the revision it was built from, so repeating one means
/// repeating that revision too. Pinning the read is how a test repeats the
/// same mutation after the first copy moved the run, which is the state a
/// transport-level retry of that envelope is in.
fn pinned_revision_client(
    backend: &Arc<InProcessBackend>,
    run_id: RunId,
    revision: RunRevision,
) -> Wrapped<InProcessClient> {
    Wrapped::new(InProcessClient::new(backend)).after(move |request, response| {
        if matches!(
            request,
            ClientRequest::Collaboration(CollaborationRequest::GetRunRevision { run_id: asked })
                if *asked == run_id
        ) {
            response.result = Ok(ServerResponse::Collaboration(
                CollaborationResponse::RunRevision { run_id, revision },
            ));
        }
    })
}

#[test]
fn a_repeated_control_request_id_replays_instead_of_acting_twice() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    pin_default_policy(&fixture.control, session_id);
    let run_id = start_run(&fixture.control, session_id);
    let projection = await_run_state(
        &fixture.control,
        session_id,
        AgentRunState::AwaitingApproval,
    );
    let call = projection
        .active_run
        .as_ref()
        .and_then(|active| active.pending_approval.as_ref())
        .map(|call| call.id)
        .expect("the run is parked on a tool call");
    let mut client = pinned_revision_client(
        &fixture.backend,
        run_id,
        run_revision(&fixture.control, run_id),
    );
    let run_text = run_id.to_string();
    let call_text = call.to_string();
    let request_id = RequestId::new().to_string();
    let arguments = [
        "approve",
        "--json",
        "--run",
        &run_text,
        "--tool-call",
        &call_text,
        "--request-id",
        &request_id,
    ];

    let first = run(&mut client, &arguments);
    assert_eq!(first.code, exit::OK, "{}", first.stderr);
    let first_envelope = json_envelope(&first);
    assert_eq!(first_envelope["verb"], "approve");
    assert_eq!(
        first_envelope["request_id"].as_str().map(str::len),
        Some(36),
        "the envelope still reports the verb's primary request"
    );
    assert_eq!(first_envelope["replayed"], false);
    let after_first = session_projection(&fixture.control, session_id)
        .active_run
        .expect("the run is still there")
        .run
        .control_revision;

    let replay = run(&mut client, &arguments);
    assert_eq!(replay.code, exit::OK, "{}", replay.stderr);
    let replay_envelope = json_envelope(&replay);
    assert_eq!(
        replay_envelope["replayed"], true,
        "the answer is served from the worker's cache"
    );
    assert_eq!(
        replay_envelope["data"], first_envelope["data"],
        "the replay repeats the first answer"
    );
    assert_eq!(
        session_projection(&fixture.control, session_id)
            .active_run
            .expect("the run is still there")
            .run
            .control_revision,
        after_first,
        "the replay applied nothing, so the control revision did not advance"
    );

    // Text output does not change shape for a replay: a repeated command prints
    // exactly what the previous one printed.
    let text_arguments = [
        "approve",
        "--run",
        &run_text,
        "--tool-call",
        &call_text,
        "--request-id",
        &request_id,
    ];
    let printed = run(&mut client, &text_arguments);
    let printed_again = run(&mut client, &text_arguments);
    assert_eq!(printed.code, exit::OK, "{}", printed.stderr);
    assert_eq!(printed_again.code, exit::OK, "{}", printed_again.stderr);
    assert_eq!(printed.stdout, printed_again.stdout);
    assert_eq!(
        printed.stdout,
        format!("approved {call} {run_id} executing\n")
    );
}

#[test]
fn a_request_id_names_one_mutation_and_a_different_one_is_a_conflict() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    pin_auto_policy(&fixture.control, session_id);
    let run_id = start_run(&fixture.control, session_id);
    await_run_state(&fixture.control, session_id, AgentRunState::Completed);
    let mut client = pinned_revision_client(
        &fixture.backend,
        run_id,
        run_revision(&fixture.control, run_id),
    );
    let run_text = run_id.to_string();
    let request_id = RequestId::new().to_string();

    let first = run(
        &mut client,
        &[
            "send",
            "--json",
            "--run",
            &run_text,
            "--text",
            "first direction",
            "--request-id",
            &request_id,
        ],
    );
    assert_eq!(first.code, exit::OK, "{}", first.stderr);
    assert_eq!(json_envelope(&first)["replayed"], false);
    await_event(&fixture.control, session_id, |event| {
        matches!(
            event,
            ServerEvent::Agent {
                event: AgentEvent::UserMessage { text, .. }
            } if text.contains("first direction")
        )
    });

    // The same key with other text is refused as a key conflict and the second
    // direction is never delivered.
    let second = run(
        &mut client,
        &[
            "send",
            "--json",
            "--run",
            &run_text,
            "--text",
            "second direction",
            "--request-id",
            &request_id,
        ],
    );
    assert_eq!(second.code, exit::INTERNAL, "{}", second.stderr);
    let envelope = json_envelope(&second);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["code"], "conflict");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&request_id),
        "the refusal names the key: {envelope}"
    );
    assert!(
        journal(&fixture.control, session_id)
            .iter()
            .all(|envelope| match &envelope.event {
                ServerEvent::Agent {
                    event: AgentEvent::UserMessage { text, .. },
                } => !text.contains("second direction"),
                _ => true,
            }),
        "a refused key delivers nothing"
    );
}

#[test]
fn stop_with_archive_replays_both_mutations_under_one_key() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    pin_default_policy(&fixture.control, session_id);
    let run_id = start_run(&fixture.control, session_id);
    await_run_state(
        &fixture.control,
        session_id,
        AgentRunState::AwaitingApproval,
    );
    let mut client = pinned_revision_client(
        &fixture.backend,
        run_id,
        run_revision(&fixture.control, run_id),
    );
    let run_text = run_id.to_string();
    let session_text = session_id.to_string();
    let request_id = RequestId::new().to_string();
    let arguments = [
        "stop",
        "--json",
        "--run",
        &run_text,
        "--session",
        &session_text,
        "--archive",
        "--request-id",
        &request_id,
    ];

    let first = run(&mut client, &arguments);
    assert_eq!(first.code, exit::OK, "{}", first.stderr);
    let first_envelope = json_envelope(&first);
    assert_eq!(first_envelope["data"]["archived"], session_text.as_str());
    assert_eq!(first_envelope["replayed"], false);
    assert_eq!(
        session_snapshot(&fixture.control, session_id).state,
        AgentSessionState::Archived
    );

    let replay = run(&mut client, &arguments);
    assert_eq!(replay.code, exit::OK, "{}", replay.stderr);
    let replay_envelope = json_envelope(&replay);
    assert_eq!(replay_envelope["replayed"], true);
    assert_eq!(replay_envelope["data"], first_envelope["data"]);
    assert_eq!(
        session_snapshot(&fixture.control, session_id).state,
        AgentSessionState::Archived
    );
    // The derived archive id is what keeps the session from being archived a
    // second time under the same key.
    let archives = journal(&fixture.control, session_id)
        .iter()
        .filter(|envelope| {
            matches!(
                envelope.event,
                ServerEvent::AgentSessionArchived { session_id: archived } if archived == session_id
            )
        })
        .count();
    assert_eq!(archives, 1, "the session is archived exactly once");
}

#[test]
fn two_request_ids_are_two_operations() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    pin_auto_policy(&fixture.control, session_id);
    let run_id = start_run(&fixture.control, session_id);
    await_run_state(&fixture.control, session_id, AgentRunState::Completed);
    let mut client = InProcessClient::new(&fixture.backend);
    let run_text = run_id.to_string();

    for text in ["one", "two"] {
        let request_id = RequestId::new().to_string();
        let outcome = run(
            &mut client,
            &[
                "send",
                "--json",
                "--run",
                &run_text,
                "--text",
                text,
                "--request-id",
                &request_id,
            ],
        );
        assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
        let envelope = json_envelope(&outcome);
        assert_eq!(
            envelope["replayed"], false,
            "{text} is a new operation, because its own key is unused"
        );
        let delivered = text.to_owned();
        await_event(&fixture.control, session_id, |event| {
            matches!(
                event,
                ServerEvent::Agent {
                    event: AgentEvent::UserMessage { text, .. }
                } if *text == delivered
            )
        });
    }
}

#[test]
fn a_request_id_never_turns_a_stale_revision_into_a_success() {
    // `stop` refuses a stale revision, and a key does not change that.
    let stopping = fixture();
    let session_id = stopping.session.id;
    pin_default_policy(&stopping.control, session_id);
    let run_id = start_run(&stopping.control, session_id);
    await_run_state(
        &stopping.control,
        session_id,
        AgentRunState::AwaitingApproval,
    );
    let request_id = RequestId::new().to_string();
    let mut stale = Wrapped::new(InProcessClient::new(&stopping.backend)).before(|envelope| {
        if let ClientRequest::Collaboration(CollaborationRequest::ControlRun { expected, .. }) =
            &mut envelope.request
        {
            expected.action_sequence += 1;
        }
    });
    let refused = run(
        &mut stale,
        &[
            "stop",
            "--run",
            &run_id.to_string(),
            "--request-id",
            &request_id,
        ],
    );
    assert_eq!(refused.code, exit::INTERNAL, "{}", refused.stderr);
    assert!(refused.stderr.contains("conflict"), "{}", refused.stderr);
    assert_eq!(
        session_projection(&stopping.control, session_id)
            .active_run
            .expect("the run is still there")
            .run
            .state,
        AgentRunState::AwaitingApproval,
        "a refused action changes nothing"
    );
    drop(stale);

    // The retry `send` allows after a conflict is a new request: the conflict
    // applied nothing, and the worker keeps the answer it gave the key.
    let second = fixture();
    let session_id = second.session.id;
    pin_auto_policy(&second.control, session_id);
    let run_id = start_run(&second.control, session_id);
    await_run_state(&second.control, session_id, AgentRunState::Completed);
    let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let hook = std::rc::Rc::clone(&sent);
    let mut retrying =
        Wrapped::new(InProcessClient::new(&second.backend)).before(move |envelope| {
            if let ClientRequest::Collaboration(CollaborationRequest::DirectAgent {
                expected,
                ..
            }) = &mut envelope.request
            {
                let attempt = envelope.request_id;
                hook.borrow_mut().push(attempt);
                if hook.borrow().len() == 1 {
                    expected.action_sequence += 1;
                }
            }
        });
    let request_id = RequestId::new().to_string();
    let outcome = run(
        &mut retrying,
        &[
            "send",
            "--json",
            "--run",
            &run_id.to_string(),
            "--text",
            "after a conflict",
            "--request-id",
            &request_id,
        ],
    );
    assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
    assert_eq!(json_envelope(&outcome)["replayed"], false);
    let attempts = sent.borrow();
    assert_eq!(attempts.len(), 2, "one stale direction and one retry");
    assert_eq!(attempts[0], request_id.parse::<RequestId>().unwrap());
    assert_ne!(
        attempts[0], attempts[1],
        "the retry is a new request, not the used key again"
    );
}

// 7. The `run` verb: the session it reuses or creates, the inputs it attaches,
// the policy it pins, and the run start it makes replayable.

/// A backend with one workspace and no session, which is the state a first
/// `run` meets.
struct EmptyFixture {
    backend: Arc<InProcessBackend>,
    control: InProcessConnection,
    workspace: loom_protocol::WorkspaceRecord,
}

fn empty_fixture() -> EmptyFixture {
    let backend = InProcessBackend::new();
    let control = backend.connect();
    negotiate(&control);
    let workspace = create_workspace(&control, "ctl run workspace");
    EmptyFixture {
        backend,
        control,
        workspace,
    }
}

/// The workspace's live sessions, exactly as `run` resolves them.
fn live_sessions(
    connection: &InProcessConnection,
    workspace: WorkspaceId,
) -> Vec<AgentSessionSnapshot> {
    match connection
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::ListWorkspaceSessions {
                workspace_id: workspace,
                include_archived: false,
            },
        )))
        .result
    {
        Ok(ServerResponse::Session(SessionResponse::AgentSessions { sessions })) => sessions,
        other => panic!("unexpected workspace sessions response: {other:?}"),
    }
}

fn run_snapshot(connection: &InProcessConnection, run_id: RunId) -> AgentRunSnapshot {
    match connection
        .request(RequestEnvelope::new(ClientRequest::Run(
            RunRequest::GetAgentRun { run_id },
        )))
        .result
    {
        Ok(ServerResponse::Run(RunResponse::AgentRun(snapshot))) => snapshot,
        other => panic!("unexpected agent run response: {other:?}"),
    }
}

fn session_projection(
    connection: &InProcessConnection,
    session_id: AgentSessionId,
) -> AgentSessionSnapshotProjection {
    match connection
        .request(RequestEnvelope::new(ClientRequest::Session(
            SessionRequest::GetAgentSessionSnapshotMetadata {
                session_id,
                activity_detail: ActivityDetail::Full,
            },
        )))
        .result
    {
        Ok(ServerResponse::Session(SessionResponse::AgentSessionSnapshot(projection))) => {
            *projection
        }
        other => panic!("unexpected session metadata response: {other:?}"),
    }
}

fn session_directories(
    connection: &InProcessConnection,
    session_id: AgentSessionId,
) -> Vec<SessionDirectory> {
    match connection
        .request(RequestEnvelope::new(ClientRequest::Filesystem(
            FilesystemRequest::ListSessionDirectories { session_id },
        )))
        .result
    {
        Ok(ServerResponse::Filesystem(FilesystemResponse::SessionDirectories { directories })) => {
            directories
        }
        other => panic!("unexpected session directories response: {other:?}"),
    }
}

fn session_repositories(
    connection: &InProcessConnection,
    session_id: AgentSessionId,
) -> Vec<SessionRepository> {
    match connection
        .request(RequestEnvelope::new(ClientRequest::Repository(
            RepositoryRequest::ListSessionRepositories { session_id },
        )))
        .result
    {
        Ok(ServerResponse::Repository(RepositoryResponse::SessionRepositories {
            repositories,
        })) => repositories,
        other => panic!("unexpected session repositories response: {other:?}"),
    }
}

/// The ids of the runs a session's journal recorded as started.
fn started_run_ids(connection: &InProcessConnection, session_id: AgentSessionId) -> Vec<RunId> {
    journal(connection, session_id)
        .iter()
        .filter_map(|envelope| match &envelope.event {
            ServerEvent::Agent {
                event: AgentEvent::RunStarted { snapshot },
            } => Some(snapshot.id),
            _ => None,
        })
        .collect()
}

/// The run id and state of the second line `run` prints.
fn printed_run(stdout: &str) -> (RunId, String) {
    let mut words = stdout
        .lines()
        .nth(1)
        .unwrap_or_else(|| panic!("'run' printed '{stdout}'"))
        .split(' ');
    assert_eq!(words.next(), Some("run"));
    let run_id = words
        .next()
        .and_then(|id| id.parse::<RunId>().ok())
        .unwrap_or_else(|| panic!("'run' printed no run id in '{stdout}'"));
    let state = words
        .next()
        .unwrap_or_else(|| panic!("'run' printed no run state in '{stdout}'"))
        .to_owned();
    (run_id, state)
}

#[test]
fn run_prints_the_session_and_the_started_run() {
    let fixture = empty_fixture();
    let workspace = fixture.workspace.id.to_string();
    let request_id = RequestId::new().to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    let outcome = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "say hello",
            "--request-id",
            &request_id,
        ],
    );
    assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stderr,
        "warning: no provider with a credential has a default model; starting the run with \
         'deterministic/demo'\n",
        "the demo fallback says so once, and the two stdout lines stay untouched"
    );

    // The session this invocation created is the one it printed, and its name
    // is derived from the task.
    let sessions = live_sessions(&fixture.control, fixture.workspace.id);
    assert_eq!(sessions.len(), 1);
    let session = &sessions[0];
    assert_eq!(session.name, "say hello");
    let (run_id, state) = printed_run(&outcome.stdout);
    assert_eq!(state, "executing");
    assert_eq!(
        outcome.stdout,
        format!("session {} say hello\nrun {run_id} executing\n", session.id),
        "the whole output is the two contract lines"
    );

    // The printed run is the run the worker holds for that session.
    let snapshot = run_snapshot(&fixture.control, run_id);
    assert_eq!(snapshot.id, run_id);
    assert_eq!(snapshot.session_id, session.id);
    assert_eq!(started_run_ids(&fixture.control, session.id), vec![run_id]);

    // The default policy parks the run on its first write, which is a stable
    // state to shut down from.
    fixture.backend.shutdown().unwrap();
}

#[test]
fn run_without_a_model_starts_the_first_credentialed_providers_default() {
    let (fixture, directory) = persistent_fixture("run-default-model");
    let workspace = fixture.workspace.id.to_string();
    fixture
        .backend
        .provider_registry()
        .register(loom_providers::ProviderConfig::deepseek("deepseek-test"))
        .unwrap();
    let key_file = directory.join("deepseek.key");
    std::fs::write(&key_file, "sk-fixture-value\n").unwrap();
    {
        let mut client = InProcessClient::new(&fixture.backend);
        let stored = run(
            &mut client,
            &[
                "providers",
                "set-key",
                "--provider",
                "deepseek",
                "--key-file",
                key_file.to_str().unwrap(),
            ],
        );
        assert_eq!(stored.code, exit::OK, "{}", stored.stderr);
    }

    // The run start carries the derived selection: the only provider with a
    // credential, and the default model that provider marks.
    let seen: Rc<RefCell<Vec<ModelId>>> = Rc::new(RefCell::new(Vec::new()));
    let hook = Rc::clone(&seen);
    let mut client = Wrapped::new(InProcessClient::new(&fixture.backend)).before(move |envelope| {
        if let ClientRequest::Run(RunRequest::StartSessionAgentRunWithOptions {
            model: Some(model),
            ..
        }) = &envelope.request
        {
            hook.borrow_mut().push(model.clone());
        }
    });
    let started = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "use the provider",
        ],
    );
    assert_eq!(started.code, exit::OK, "{}", started.stderr);
    assert_eq!(
        started.stderr, "",
        "a credentialed provider needs no warning"
    );
    let selected = seen.borrow()[0].clone();
    let (provider, model) = selected
        .provider_model()
        .expect("an explicit provider selection");
    assert_eq!(provider.as_str(), "deepseek");
    assert_eq!(model.as_str(), "deepseek-test");
    drop(client);

    // An explicit --model is used as written and never reads the catalog.
    let saw_catalog = Rc::new(Cell::new(false));
    let flag = Rc::clone(&saw_catalog);
    let mut explicit =
        Wrapped::new(InProcessClient::new(&fixture.backend)).before(move |envelope| {
            if matches!(&envelope.request, ClientRequest::Provider(_)) {
                flag.set(true);
            }
        });
    let pinned = run(
        &mut explicit,
        &[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "an explicit model",
            "--model",
            "deterministic/demo",
        ],
    );
    assert_eq!(pinned.code, exit::OK, "{}", pinned.stderr);
    assert_eq!(pinned.stderr, "");
    assert!(
        !saw_catalog.get(),
        "an explicit --model never reads the provider catalog"
    );
    drop(explicit);

    close_persistent_fixture(fixture, directory);
}

/// `run --model` takes `provider/model` beside a bare id and the versioned
/// `loom:model:v1:` selector, so a person can name a gateway's model the way
/// the provider spells it (`opencode-go/gpt-6-luna`). The worker owns model
/// resolution, so the client still sends the flag as written; what this test
/// pins is that the run starts for a qualified id and that a typo in either
/// half is reported for the half that is missing.
#[test]
fn run_accepts_a_provider_qualified_model_and_reports_an_unknown_half() {
    let fixture = empty_fixture();
    let workspace = fixture.workspace.id.to_string();
    // A gateway the flags can name. Its endpoint is unreachable on purpose: the
    // provider adapter is built at the run start and only the streaming step
    // below touches the network, so the start itself stays offline.
    fixture
        .backend
        .provider_registry()
        .register(loom_providers::ProviderConfig::openai_compatible(
            "opencode-go",
            "OpenCode Go",
            "http://127.0.0.1:1/v1/chat/completions",
            ModelDescriptor {
                id: ModelId::new("gpt-6-luna"),
                provider: ProviderId::new("opencode-go"),
                display_name: "GPT-6 Luna".to_owned(),
                context_window: Some(1_000_000),
                max_input_tokens: None,
                max_output_tokens: None,
                capabilities: ModelCapabilities::default(),
            },
            None,
        ))
        .unwrap();
    let mut client = InProcessClient::new(&fixture.backend);

    let started = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "name a provider and a model",
            "--model",
            "opencode-go/gpt-6-luna",
        ],
    );
    assert_eq!(started.code, exit::OK, "{}", started.stderr);
    assert_eq!(
        started.stderr, "",
        "a resolved provider/model needs no warning"
    );
    let session = printed_session(&started.stdout);
    let (run_id, state) = printed_run(&started.stdout);
    assert_eq!(state, "executing");
    assert_eq!(started_run_ids(&fixture.control, session), vec![run_id]);

    // Both halves of the spelling are checked, and the report names the one the
    // worker could not find. Nothing is started for either.
    for (model, expected) in [
        (
            "opencode-go/absent-model",
            "provider 'opencode-go' has no model 'absent-model'",
        ),
        (
            "absent-provider/gpt-6-luna",
            "no provider 'absent-provider' is configured",
        ),
    ] {
        let refused = run(
            &mut client,
            &[
                "run",
                "--workspace",
                &workspace,
                "--task",
                model,
                "--model",
                model,
            ],
        );
        assert_eq!(refused.code, exit::INTERNAL, "{model}: {}", refused.stderr);
        assert_eq!(refused.stdout, "", "{model}");
        assert!(
            refused.stderr.contains(expected),
            "{model} reported '{}'",
            refused.stderr
        );
        let refused_session = live_sessions(&fixture.control, fixture.workspace.id)
            .into_iter()
            .find(|session| session.name == *model)
            .expect("the refused run left its session behind");
        assert!(
            started_run_ids(&fixture.control, refused_session.id).is_empty(),
            "{model} starts no run"
        );
    }

    let _ = fixture.backend.shutdown();
}

#[test]
fn a_replayed_request_id_returns_the_same_run_and_reuses_the_session() {
    let fixture = empty_fixture();
    let workspace = fixture.workspace.id.to_string();
    let request_id = RequestId::new().to_string();
    let arguments = [
        "run",
        "--workspace",
        &workspace,
        "--task",
        "say hello",
        "--request-id",
        &request_id,
    ];
    let mut client = InProcessClient::new(&fixture.backend);

    let first = run(&mut client, &arguments);
    assert_eq!(first.code, exit::OK, "{}", first.stderr);
    let replay = run(&mut client, &arguments);
    assert_eq!(replay.code, exit::OK, "{}", replay.stderr);
    assert_eq!(
        replay.stdout, first.stdout,
        "the replay reports the same run"
    );

    let sessions = live_sessions(&fixture.control, fixture.workspace.id);
    assert_eq!(sessions.len(), 1, "a replay does not create a session");
    let session_id = sessions[0].id;
    let started = started_run_ids(&fixture.control, session_id);
    assert_eq!(started.len(), 1, "the run start is idempotent: {started:?}");
    assert_eq!(started[0], printed_run(&replay.stdout).0);

    // Without `--request-id` the session is still reused. A second run cannot
    // start in it: the worker keeps a session to one run and refuses the next
    // with `invalid_state` until the session is reused for a fresh one, which
    // is why the verb resolves the session by name instead of starting blindly.
    let fresh = run(
        &mut client,
        &["run", "--workspace", &workspace, "--task", "say hello"],
    );
    assert_eq!(fresh.code, exit::GONE);
    assert_eq!(fresh.stdout, "");
    assert!(fresh.stderr.contains("invalid_state"), "{}", fresh.stderr);
    assert_eq!(
        live_sessions(&fixture.control, fixture.workspace.id).len(),
        1,
        "the reused session is the only one"
    );
    assert_eq!(started_run_ids(&fixture.control, session_id), started);

    fixture.backend.shutdown().unwrap();
}

#[test]
fn an_invocation_with_the_same_name_reuses_the_session() {
    let fixture = empty_fixture();
    let workspace = fixture.workspace.id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    // The first invocation names a model this worker does not offer, so it
    // fails after creating the session and leaves an idle one behind.
    let failed = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--name",
            "shared session",
            "--task",
            "first task",
            "--model",
            "deterministic/absent-model",
        ],
    );
    assert_eq!(failed.code, exit::INTERNAL, "{}", failed.stderr);
    assert_eq!(failed.stdout, "");
    let created = live_sessions(&fixture.control, fixture.workspace.id);
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].name, "shared session");
    assert_eq!(created[0].state, AgentSessionState::Idle);

    // A second invocation with a different task and the same name reuses it.
    let second = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--name",
            "shared session",
            "--task",
            "second task",
        ],
    );
    assert_eq!(second.code, exit::OK, "{}", second.stderr);
    let sessions = live_sessions(&fixture.control, fixture.workspace.id);
    assert_eq!(
        sessions.len(),
        1,
        "the session was reused, not created twice"
    );
    assert_eq!(sessions[0].id, created[0].id);
    assert!(
        second
            .stdout
            .starts_with(&format!("session {} shared session\n", created[0].id)),
        "{}",
        second.stdout
    );
    let (run_id, _) = printed_run(&second.stdout);
    assert_eq!(run_snapshot(&fixture.control, run_id).task, "second task");

    fixture.backend.shutdown().unwrap();
}

#[test]
fn a_directory_is_attached_by_a_fresh_session_and_not_twice() {
    let fixture = empty_fixture();
    let workspace = fixture.workspace.id.to_string();
    let directory = temporary_path("attach-directory");
    std::fs::create_dir_all(&directory).unwrap();
    let source = directory.to_string_lossy().into_owned();
    let path = directory
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let request_id = RequestId::new().to_string();
    let arguments = [
        "run",
        "--workspace",
        &workspace,
        "--task",
        "mount a directory",
        "--as-directory",
        &source,
        "--request-id",
        &request_id,
    ];
    let mut client = InProcessClient::new(&fixture.backend);

    let attached = run(&mut client, &arguments);
    assert_eq!(attached.code, exit::OK, "{}", attached.stderr);
    let sessions = live_sessions(&fixture.control, fixture.workspace.id);
    assert_eq!(sessions.len(), 1);
    let directories = session_directories(&fixture.control, sessions[0].id);
    assert_eq!(directories.len(), 1);
    assert_eq!(
        directories[0].path, path,
        "--path defaults to the source name"
    );

    // The replay reuses the session and therefore attaches nothing, which is
    // what makes it succeed rather than collide with the mounted directory.
    let replay = run(&mut client, &arguments);
    assert_eq!(replay.code, exit::OK, "{}", replay.stderr);
    assert_eq!(replay.stdout, attached.stdout);
    assert_eq!(
        session_directories(&fixture.control, sessions[0].id).len(),
        1,
        "a replay does not attach a second directory"
    );

    fixture.backend.shutdown().unwrap();
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_repository_is_attached_by_a_fresh_session_and_not_twice() {
    let fixture = empty_fixture();
    let workspace = fixture.workspace.id.to_string();
    let repository = temporary_path("attach-repository");
    std::fs::create_dir_all(&repository).unwrap();
    match std::process::Command::new("git")
        .arg("init")
        .arg(&repository)
        .output()
    {
        Ok(output) if output.status.success() => {}
        Ok(output) => panic!(
            "git init failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(error) => {
            println!("skipping: git init could not be spawned: {error}");
            std::fs::remove_dir_all(&repository).ok();
            return;
        }
    }
    let source = repository.to_string_lossy().into_owned();
    let path = repository
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let request_id = RequestId::new().to_string();
    let arguments = [
        "run",
        "--workspace",
        &workspace,
        "--task",
        "clone a repository",
        "--repo",
        &source,
        "--request-id",
        &request_id,
    ];
    let mut client = InProcessClient::new(&fixture.backend);

    let attached = run(&mut client, &arguments);
    assert_eq!(attached.code, exit::OK, "{}", attached.stderr);
    let sessions = live_sessions(&fixture.control, fixture.workspace.id);
    assert_eq!(sessions.len(), 1);
    let repositories = session_repositories(&fixture.control, sessions[0].id);
    assert_eq!(repositories.len(), 1);
    assert_eq!(repositories[0].path, path);

    let replay = run(&mut client, &arguments);
    assert_eq!(replay.code, exit::OK, "{}", replay.stderr);
    assert_eq!(replay.stdout, attached.stdout);
    assert_eq!(
        session_repositories(&fixture.control, sessions[0].id).len(),
        1,
        "a replay does not attach a second repository"
    );

    fixture.backend.shutdown().unwrap();
    std::fs::remove_dir_all(&repository).ok();
}

#[test]
fn the_approval_policy_flag_pins_the_session_policy() {
    let fixture = empty_fixture();
    let workspace = fixture.workspace.id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    let auto = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "auto task",
            "--approval-policy",
            "auto",
        ],
    );
    assert_eq!(auto.code, exit::OK, "{}", auto.stderr);
    let automatic = session_projection(&fixture.control, printed_session(&auto.stdout));
    assert_eq!(automatic.approval_policy, ApprovalPolicy::auto_approve());
    assert!(automatic.auto_approve_actions);

    let default = run(
        &mut client,
        &["run", "--workspace", &workspace, "--task", "default task"],
    );
    assert_eq!(default.code, exit::OK, "{}", default.stderr);
    let pinned = session_projection(&fixture.control, printed_session(&default.stdout));
    assert_eq!(pinned.approval_policy, ApprovalPolicy::default());
    assert!(!pinned.auto_approve_actions);

    fixture.backend.shutdown().unwrap();
}

#[test]
fn a_reused_session_keeps_its_approval_policy_unless_the_flag_is_given() {
    let fixture = empty_fixture();
    let workspace = fixture.workspace.id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    // The first invocation creates the session with the auto preset but names a
    // model the worker does not offer, so the start fails and the session stays
    // idle with the policy it pinned.
    let created = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--name",
            "policy session",
            "--task",
            "first task",
            "--approval-policy",
            "auto",
            "--model",
            "deterministic/absent-model",
        ],
    );
    assert_eq!(created.code, exit::INTERNAL, "{}", created.stderr);
    let sessions = live_sessions(&fixture.control, fixture.workspace.id);
    assert_eq!(sessions.len(), 1);
    let session_id = sessions[0].id;
    assert_eq!(
        session_projection(&fixture.control, session_id).approval_policy,
        ApprovalPolicy::auto_approve()
    );

    // A plain reuse must not reset the policy a person chose.
    let reused = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--name",
            "policy session",
            "--task",
            "second task",
        ],
    );
    assert_eq!(reused.code, exit::OK, "{}", reused.stderr);
    assert_eq!(
        session_projection(&fixture.control, session_id).approval_policy,
        ApprovalPolicy::auto_approve(),
        "a plain reuse keeps the stored policy"
    );

    // An explicit reuse does change it: create an idle session with the default
    // preset, then ask for auto while reusing it.
    let created_default = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--name",
            "default session",
            "--task",
            "first task",
            "--model",
            "deterministic/absent-model",
        ],
    );
    assert_eq!(created_default.code, exit::INTERNAL);
    let default_session = live_sessions(&fixture.control, fixture.workspace.id)
        .into_iter()
        .find(|session| session.name == "default session")
        .expect("the default session was created");
    assert_eq!(
        session_projection(&fixture.control, default_session.id).approval_policy,
        ApprovalPolicy::default()
    );
    let changed = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--name",
            "default session",
            "--task",
            "second task",
            "--approval-policy",
            "auto",
        ],
    );
    assert_eq!(changed.code, exit::OK, "{}", changed.stderr);
    assert_eq!(
        session_projection(&fixture.control, default_session.id).approval_policy,
        ApprovalPolicy::auto_approve(),
        "an explicit preset still applies to a reused session"
    );

    fixture.backend.shutdown().unwrap();
}

/// The session id the first line `run` prints names.
fn printed_session(stdout: &str) -> AgentSessionId {
    let mut words = stdout
        .lines()
        .next()
        .unwrap_or_else(|| panic!("'run' printed '{stdout}'"))
        .split(' ');
    assert_eq!(words.next(), Some("session"));
    words
        .next()
        .and_then(|id| id.parse::<AgentSessionId>().ok())
        .unwrap_or_else(|| panic!("'run' printed no session id in '{stdout}'"))
}

#[test]
fn a_task_file_supplies_the_task_text() {
    let fixture = empty_fixture();
    let workspace = fixture.workspace.id.to_string();
    let task_file = temporary_path("task-file.md");
    std::fs::write(&task_file, "audit the build\n").unwrap();
    let task_text = task_file.to_string_lossy().into_owned();
    let mut client = InProcessClient::new(&fixture.backend);

    let outcome = run(
        &mut client,
        &["run", "--workspace", &workspace, "--task-file", &task_text],
    );
    assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
    let (run_id, _) = printed_run(&outcome.stdout);
    assert_eq!(
        run_snapshot(&fixture.control, run_id).task,
        "audit the build",
        "the task is the file's text without its trailing newline"
    );
    let sessions = live_sessions(&fixture.control, fixture.workspace.id);
    assert_eq!(sessions[0].name, "audit the build");

    fixture.backend.shutdown().unwrap();
    std::fs::remove_file(&task_file).ok();
}

#[test]
fn run_reports_conflicting_flags_an_invalid_request_id_and_an_unknown_workspace() {
    let fixture = empty_fixture();
    let workspace = fixture.workspace.id.to_string();
    let task_file = temporary_path("conflicting-task.md");
    std::fs::write(&task_file, "a task").unwrap();
    let task_text = task_file.to_string_lossy().into_owned();
    let directory = temporary_path("conflicting-directory");
    std::fs::create_dir_all(&directory).unwrap();
    let directory_text = directory.to_string_lossy().into_owned();
    let mut client = InProcessClient::new(&fixture.backend);

    for arguments in [
        vec![
            "run",
            "--workspace",
            workspace.as_str(),
            "--task",
            "a task",
            "--task-file",
            task_text.as_str(),
        ],
        vec![
            "run",
            "--workspace",
            workspace.as_str(),
            "--task",
            "a task",
            "--repo",
            directory_text.as_str(),
            "--as-directory",
            directory_text.as_str(),
        ],
        vec![
            "run",
            "--workspace",
            workspace.as_str(),
            "--task",
            "a task",
            "--request-id",
            "not-a-uuid",
        ],
        vec!["run", "--workspace", workspace.as_str()],
        vec![
            "run",
            "--workspace",
            workspace.as_str(),
            "--task",
            "a task",
            "--revision",
            "main",
            "--as-directory",
            directory_text.as_str(),
        ],
    ] {
        let outcome = run_owned(&mut client, &owned(&arguments));
        assert_eq!(outcome.code, exit::USAGE, "{arguments:?}");
        assert_eq!(outcome.stdout, "", "{arguments:?}");
        assert!(!outcome.stderr.is_empty(), "{arguments:?}");
    }
    assert!(
        live_sessions(&fixture.control, fixture.workspace.id).is_empty(),
        "a usage error creates no session"
    );

    // A workspace id the worker does not know is `not_found`.
    let missing = WorkspaceId::new().to_string();
    let outcome = run(
        &mut client,
        &["run", "--workspace", &missing, "--task", "a task"],
    );
    assert_eq!(outcome.code, exit::GONE);
    assert_eq!(outcome.stdout, "");
    assert!(outcome.stderr.contains("not_found"), "{}", outcome.stderr);

    fixture.backend.shutdown().unwrap();
    std::fs::remove_file(&task_file).ok();
    std::fs::remove_dir_all(&directory).ok();
}

fn owned(arguments: &[&str]) -> Vec<String> {
    arguments.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn the_run_json_envelope_carries_the_run_start_request_id() {
    let fixture = empty_fixture();
    let workspace = fixture.workspace.id.to_string();
    let request_id = RequestId::new().to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    let outcome = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "say hello",
            "--request-id",
            &request_id,
            "--json",
        ],
    );
    assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
    let envelope: serde_json::Value = serde_json::from_str(outcome.stdout.trim()).unwrap();
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["verb"], "run");
    assert_eq!(envelope["request_id"], request_id.as_str());
    assert_eq!(envelope["data"]["request_id"], request_id.as_str());
    assert_eq!(envelope["data"]["created"], true);
    assert_eq!(envelope["data"]["session"]["name"], "say hello");
    assert_eq!(
        envelope["data"]["run"]["state"], "executing",
        "the state is the snake_case name the text line uses"
    );

    let session_id: AgentSessionId = envelope["data"]["session"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let run_id: RunId = envelope["data"]["run"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let snapshot = run_snapshot(&fixture.control, run_id);
    assert_eq!(snapshot.session_id, session_id);
    assert_eq!(snapshot.id, run_id);

    fixture.backend.shutdown().unwrap();
}

// 8. The parser.

fn parse(arguments: &[&str]) -> Result<Parsed, String> {
    let arguments: Vec<String> = arguments.iter().map(|value| (*value).to_owned()).collect();
    args::parse(&arguments)
}

fn invocation(arguments: &[&str]) -> args::Invocation {
    match parse(arguments) {
        Ok(Parsed::Run(invocation)) => *invocation,
        Ok(Parsed::Help(_)) => panic!("{arguments:?} unexpectedly parsed as help"),
        Err(message) => panic!("{arguments:?} was rejected: {message}"),
    }
}

fn parse_error(arguments: &[&str]) -> String {
    match parse(arguments) {
        Ok(_) => panic!("{arguments:?} was unexpectedly accepted"),
        Err(message) => message,
    }
}

#[test]
fn the_parser_accepts_spaced_and_equals_forms_anywhere() {
    let session = AgentSessionId::new().to_string();
    let spaced = invocation(&[
        "--connect",
        URL,
        "events",
        "--session",
        &session,
        "--after",
        "7",
        "--format",
        "jsonl",
        "--max-bytes",
        "128",
        "--follow",
        "--cursor-file",
        "/tmp/ctl-cursor",
        "--json",
    ]);
    let equals = invocation(&[
        "events",
        "--session",
        &session,
        "--after=7",
        "--format=jsonl",
        "--max-bytes=128",
        "--follow",
        "--cursor-file=/tmp/ctl-cursor",
        "--json",
        &format!("--connect={URL}"),
    ]);
    for parsed in [&spaced, &equals] {
        assert_eq!(parsed.globals.connect.as_deref(), Some(URL));
        assert!(parsed.globals.json);
        let Verb::Events(events) = &parsed.verb else {
            panic!("events did not parse as the events verb");
        };
        assert_eq!(events.session.to_string(), session);
        assert_eq!(events.after, Some(7));
        assert_eq!(events.format, Format::Jsonl);
        assert_eq!(events.max_bytes, 128);
        assert!(events.follow);
        assert_eq!(
            events.cursor_file.as_deref(),
            Some(std::path::Path::new("/tmp/ctl-cursor"))
        );
    }

    // Defaults, and the global flags after the verb.
    let defaults = invocation(&["events", "--session", &session]);
    let Verb::Events(events) = &defaults.verb else {
        panic!("events did not parse as the events verb");
    };
    assert_eq!(events.format, Format::Text);
    assert_eq!(events.max_bytes, args::DEFAULT_MAX_BYTES);
    assert!(!events.follow);
    assert_eq!(events.after, None);

    let peek = invocation(&["peek", "--session", &session, "--lines=12"]);
    let Verb::Peek(peek) = &peek.verb else {
        panic!("peek did not parse as the peek verb");
    };
    assert_eq!(peek.lines, 12);
    assert_eq!(peek.max_bytes, args::DEFAULT_MAX_BYTES);

    let default_peek = invocation(&["peek", "--session", &session]);
    let Verb::Peek(peek) = &default_peek.verb else {
        panic!("peek did not parse as the peek verb");
    };
    assert_eq!(peek.lines, args::DEFAULT_LINES);

    let get = invocation(&["get", &session, "--metadata"]);
    assert!(matches!(get.verb, Verb::Get { metadata: true, .. }));

    let ls = invocation(&["ls"]);
    assert!(matches!(
        ls.verb,
        Verb::Ls {
            workspace: None,
            archived: false
        }
    ));
}

#[test]
fn the_parser_rejects_unknown_verbs_flags_and_missing_values() {
    assert!(parse_error(&["mystery"]).contains("unknown verb 'mystery'"));
    assert!(parse_error(&["--mystery", "whoami"]).contains("unknown flag '--mystery'"));
    assert!(parse_error(&["whoami", "--follow"]).contains("does not apply to 'whoami'"));
    assert!(parse_error(&["--connect"]).contains("--connect requires a value"));
    assert!(parse_error(&["--connect="]).contains("--connect requires a value"));
    assert!(parse_error(&["events"]).contains("requires --session"));
    assert!(parse_error(&["get"]).contains("requires a <session-id>"));
    assert!(
        parse_error(&["events", "--session", "not-an-id"]).contains("is not a valid session id")
    );
    assert!(
        parse_error(&[
            "events",
            "--session",
            &AgentSessionId::new().to_string(),
            "--max-bytes",
            "12"
        ])
        .contains("at least 64 bytes")
    );
    assert!(
        parse_error(&[
            "events",
            "--session",
            &AgentSessionId::new().to_string(),
            "--format",
            "yaml"
        ])
        .contains("must be text or jsonl")
    );
    assert!(parse_error(&[]).contains("missing verb"));
    assert!(parse_error(&["--max-frame-bytes", "0"]).contains("greater than zero"));
}

#[test]
fn the_worker_url_comes_from_the_flag_then_the_environment() {
    assert_eq!(
        args::resolve_connect(Some("ws://flag".to_owned()), Some("ws://env".to_owned())),
        "ws://flag"
    );
    assert_eq!(
        args::resolve_connect(None, Some("ws://env".to_owned())),
        "ws://env"
    );
    // A blank environment value is unset, so the local default fills in.
    assert_eq!(
        args::resolve_connect(None, Some("   ".to_owned())),
        args::DEFAULT_CONNECT_URL
    );
    assert_eq!(args::resolve_connect(None, None), "ws://127.0.0.1:8765/ws");
}

#[test]
fn the_token_file_is_named_or_derived_from_the_connected_url() {
    let state = std::path::Path::new("/state/loom");
    let home = std::path::Path::new("/home/person");
    let local = "ws://127.0.0.1:8765/ws";

    // A named file wins over the environment and over the derivation.
    let named = args::resolve_token_file(
        Some(PathBuf::from("/secrets/loom.token")),
        Some(PathBuf::from("/env/loom.token")),
        Some(home),
        state,
        local,
    )
    .expect("a named file");
    assert_eq!(named.path, PathBuf::from("/secrets/loom.token"));
    assert_eq!(named.derived_for, None);

    let environment = args::resolve_token_file(
        None,
        Some(PathBuf::from("/env/loom.token")),
        Some(home),
        state,
        local,
    )
    .expect("an environment file");
    assert_eq!(environment.path, PathBuf::from("/env/loom.token"));
    assert_eq!(environment.derived_for, None);

    // Neither flag nor variable: the default URL derives the default instance's
    // token path, and a blank variable is treated as unset.
    let blank = args::resolve_token_file(
        None,
        Some(PathBuf::new()),
        Some(home),
        state,
        args::DEFAULT_CONNECT_URL,
    )
    .expect("a derived file");
    assert_eq!(blank.path, state.join("127.0.0.1_8765").join("token"));
    assert_eq!(
        blank.derived_for.as_deref(),
        Some(args::DEFAULT_CONNECT_URL)
    );

    // The key follows the scheme's default port, drops user information, and
    // maps an IPv6 literal the way bind_key maps a socket address.
    let default_port =
        args::resolve_token_file(None, None, Some(home), state, "wss://worker.example/ws")
            .expect("a default port");
    assert_eq!(
        default_port.path,
        state.join("worker.example_443").join("token")
    );
    let userinfo = args::resolve_token_file(
        None,
        None,
        Some(home),
        state,
        "ws://person:pw@127.0.0.1:9000/ws",
    )
    .expect("user information");
    assert_eq!(userinfo.path, state.join("127.0.0.1_9000").join("token"));
    let ipv6 = args::resolve_token_file(None, None, Some(home), state, "ws://[::1]:8765/ws")
        .expect("an IPv6 literal");
    assert_eq!(ipv6.path, state.join("__1_8765").join("token"));

    // A URL with no authority cannot name a path, and the error points at the
    // flags that can.
    let error = args::resolve_token_file(None, None, Some(home), state, "not-a-url")
        .expect_err("a URL without an authority");
    assert!(error.contains("--token-file"), "{error}");
    assert!(error.contains("not-a-url"), "{error}");

    // A leading ~/ is expanded with HOME, and a bare ~ is HOME itself.
    let tilde = args::resolve_token_file(
        Some(PathBuf::from("~/secrets/loom.token")),
        None,
        Some(home),
        state,
        local,
    )
    .expect("a tilde path");
    assert_eq!(tilde.path, PathBuf::from("/home/person/secrets/loom.token"));
    let bare = args::resolve_token_file(Some(PathBuf::from("~")), None, Some(home), state, local)
        .expect("a bare tilde");
    assert_eq!(bare.path, PathBuf::from("/home/person"));
    // ~user is another account, and an unknown HOME leaves the path alone, so
    // the error names what the caller wrote.
    let other_user = args::resolve_token_file(
        Some(PathBuf::from("~other/loom.token")),
        None,
        Some(home),
        state,
        local,
    )
    .expect("another account");
    assert_eq!(other_user.path, PathBuf::from("~other/loom.token"));
    let no_home = args::resolve_token_file(
        Some(PathBuf::from("~/loom.token")),
        None,
        None,
        state,
        local,
    )
    .expect("no HOME");
    assert_eq!(no_home.path, PathBuf::from("~/loom.token"));
}

#[test]
fn the_parser_applies_the_run_defaults_and_rejects_its_conflicts() {
    let workspace = WorkspaceId::new().to_string();
    let pinned = RequestId::new().to_string();
    let parsed = invocation(&[
        "run",
        "--workspace",
        &workspace,
        "--task",
        "  keep   this workspace tidy  ",
        "--request-id",
        &pinned,
    ]);
    let Verb::Run(args) = &parsed.verb else {
        panic!("run did not parse as the run verb");
    };
    assert_eq!(args.workspace.to_string(), workspace);
    assert_eq!(args.task, "  keep   this workspace tidy  ");
    assert_eq!(args.name, "keep this workspace tidy");
    assert_eq!(args.model, None, "--model is absent until it is given");
    assert_eq!(args.approval, None);
    assert_eq!(
        args.request_id.map(|id| id.to_string()).as_deref(),
        Some(pinned.as_str())
    );
    assert!(args.repository.is_none());
    assert!(args.directory.is_none());

    // A name derived from the task keeps six words and at most 48 characters.
    assert_eq!(
        args::derived_name("one two three four five six seven eight"),
        "one two three four five six"
    );
    assert_eq!(args::derived_name("   \n\t"), "loom-cli run");
    assert_eq!(args::derived_name(&"a".repeat(100)).len(), 48);

    // An attach source lands at its final path component without `.git`.
    assert_eq!(
        args::default_attach_path("https://github.com/acme/widgets.git").as_deref(),
        Some("widgets")
    );
    assert_eq!(
        args::default_attach_path("/tmp/some/dir/").as_deref(),
        Some("dir")
    );
    assert_eq!(args::default_attach_path("/"), None);

    let repository = invocation(&[
        "run",
        "--workspace",
        &workspace,
        "--task",
        "clone",
        "--repo",
        "https://github.com/acme/widgets.git",
        "--revision",
        "main",
        "--path",
        "vendor",
        "--approval-policy",
        "auto",
    ]);
    let Verb::Run(args) = &repository.verb else {
        panic!("run did not parse as the run verb");
    };
    let attach = args.repository.as_ref().expect("a repository attach");
    assert_eq!(attach.source, "https://github.com/acme/widgets.git");
    assert_eq!(attach.path, "vendor");
    assert_eq!(attach.revision.as_deref(), Some("main"));
    assert_eq!(args.approval, Some(ApprovalPreset::Auto));

    let directory = invocation(&[
        "run",
        "--workspace",
        &workspace,
        "--task",
        "mount",
        "--as-directory=/tmp/demo",
    ]);
    let Verb::Run(args) = &directory.verb else {
        panic!("run did not parse as the run verb");
    };
    let attach = args.directory.as_ref().expect("a directory attach");
    assert_eq!(attach.source, "/tmp/demo");
    assert_eq!(attach.path, "demo");
    assert_eq!(attach.revision, None);

    assert!(parse_error(&["run", "--workspace", &workspace]).contains("requires --task"));
    assert!(
        parse_error(&[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "a",
            "--task-file",
            "/tmp/t"
        ])
        .contains("not both")
    );
    assert!(
        parse_error(&[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "a",
            "--repo",
            "/tmp/a",
            "--as-directory",
            "/tmp/b",
        ])
        .contains("not both")
    );
    assert!(
        parse_error(&[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "a",
            "--as-directory",
            "/tmp/a",
            "--revision",
            "main",
        ])
        .contains("--revision only applies to --repo")
    );
    assert!(
        parse_error(&[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "a",
            "--path",
            "x"
        ])
        .contains("--path requires")
    );
    assert!(
        parse_error(&[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "a",
            "--approval-policy",
            "sometimes",
        ])
        .contains("must be default or auto")
    );
    assert!(
        parse_error(&[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "a",
            "--request-id",
            "not-a-uuid",
        ])
        .contains("not a valid request id")
    );
    assert!(
        parse_error(&[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "a",
            "--name",
            "  "
        ])
        .contains("--name must not be empty")
    );
    assert!(
        parse_error(&[
            "run",
            "--workspace",
            &workspace,
            "--task-file",
            "/tmp/loom-cli-definitely-absent-task-file",
        ])
        .contains("could not read the task file")
    );
    assert!(
        parse_error(&[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "a",
            "--repo",
            "/",
        ])
        .contains("has no final path component")
    );
    assert!(parse_error(&["whoami", "--task", "a"]).contains("does not apply to 'whoami'"));
}

#[test]
fn help_short_circuits_parsing_whatever_else_is_given() {
    assert!(matches!(parse(&["--help"]), Ok(Parsed::Help(_))));
    assert!(matches!(parse(&["-h"]), Ok(Parsed::Help(_))));
    assert!(matches!(
        parse(&["events", "--help", "--mystery"]),
        Ok(Parsed::Help(_))
    ));
    assert!(args::HELP.contains("loom-cli"));
    assert!(args::HELP.contains("--cursor-file"));
    assert!(args::HELP.contains("--token-file"));
    assert!(args::HELP.contains("models list"));
}

#[test]
fn help_shaped_values_are_not_treated_as_help() {
    let workspace = "11111111-1111-4111-8111-111111111111";
    assert!(matches!(
        parse(&["run", "--workspace", workspace, "--task", "-h"]),
        Ok(Parsed::Run(_))
    ));
    assert!(matches!(
        parse(&["run", "--workspace", workspace, "--task", "--help"]),
        Ok(Parsed::Run(_))
    ));
    assert!(matches!(
        parse(&["run", "--workspace", workspace, "--task=-h"]),
        Ok(Parsed::Run(_))
    ));
    match parse(&["status", "--session", "-abc"]) {
        Ok(Parsed::Run(_)) => {}
        Ok(Parsed::Help(_)) => panic!("status --session -abc was parsed as help"),
        Err(error) => panic!("status --session -abc was rejected: {error}"),
    }
    assert!(matches!(parse(&["run", "--help"]), Ok(Parsed::Help(_))));
}

#[test]
fn a_verb_help_page_prints_its_own_usage_and_examples() {
    let fixture = fixture();
    let mut client = InProcessClient::new(&fixture.backend);

    let run_page = run(&mut client, &["run", "--help"]);
    assert_eq!(run_page.code, exit::OK);
    assert_eq!(run_page.stderr, "");
    assert!(
        run_page
            .stdout
            .starts_with("Usage: loom-cli run --workspace <id>"),
        "{}",
        run_page.stdout
    );
    assert!(run_page.stdout.contains("Examples"), "{}", run_page.stdout);
    assert!(run_page.stdout.contains("--model"), "{}", run_page.stdout);
    assert!(
        run_page.stdout.contains("--json"),
        "every page carries a --json example: {}",
        run_page.stdout
    );
    // One verb, not the whole manual.
    assert!(!run_page.stdout.contains("Verbs:"), "{}", run_page.stdout);
    assert!(
        !run_page.stdout.contains("project worktree cleanup"),
        "{}",
        run_page.stdout
    );

    // Every page the table covers answers with its own usage line, including the
    // sub-verbs and the verbs whose flags would otherwise be rejected.
    for (arguments, usage) in [
        (owned(&["doctor", "--help"]), "Usage: loom-cli doctor"),
        (owned(&["node", "--help"]), "Usage: loom-cli node"),
        (owned(&["whoami", "-h"]), "Usage: loom-cli whoami"),
        (owned(&["ls", "--help"]), "Usage: loom-cli ls"),
        (owned(&["get", "--help"]), "Usage: loom-cli get"),
        (owned(&["events", "--help"]), "Usage: loom-cli events"),
        (owned(&["peek", "--help"]), "Usage: loom-cli peek"),
        (owned(&["send", "--help"]), "Usage: loom-cli send"),
        (owned(&["answer", "--help"]), "Usage: loom-cli answer"),
        (owned(&["approve", "--help"]), "Usage: loom-cli approve"),
        (owned(&["deny", "--help"]), "Usage: loom-cli deny"),
        (owned(&["stop", "--help"]), "Usage: loom-cli stop"),
        (
            owned(&["wait", "--session", "<id>", "--help"]),
            "Usage: loom-cli wait",
        ),
        (owned(&["status", "--help"]), "Usage: loom-cli status"),
        (owned(&["liveness", "--help"]), "Usage: loom-cli liveness"),
        (owned(&["result", "--help"]), "Usage: loom-cli result"),
        (
            owned(&["retention", "get", "--help"]),
            "Usage: loom-cli retention get",
        ),
        (
            owned(&["retention", "set", "--help"]),
            "Usage: loom-cli retention set",
        ),
        (
            owned(&["cache", "prune", "--help"]),
            "Usage: loom-cli cache prune",
        ),
        (
            owned(&["providers", "list", "--help"]),
            "Usage: loom-cli providers list",
        ),
        (
            owned(&["providers", "set-key", "--help"]),
            "Usage: loom-cli providers set-key",
        ),
        (
            owned(&["providers", "login", "--help"]),
            "Usage: loom-cli providers login",
        ),
        (
            owned(&["providers", "login-status", "--help"]),
            "Usage: loom-cli providers login-status",
        ),
        (
            owned(&["models", "list", "--help"]),
            "Usage: loom-cli models list",
        ),
        (
            owned(&["session", "archive", "--help"]),
            "Usage: loom-cli session archive",
        ),
        (
            owned(&["session", "delete", "--help"]),
            "Usage: loom-cli session delete",
        ),
        (owned(&["delete", "--help"]), "Usage: loom-cli delete"),
        (
            owned(&["project", "get", "--help"]),
            "Usage: loom-cli project get",
        ),
        (
            owned(&["project", "tree", "--help"]),
            "Usage: loom-cli project tree",
        ),
        (
            owned(&["project", "tasks", "--help"]),
            "Usage: loom-cli project tasks",
        ),
        (
            owned(&["project", "children", "--help"]),
            "Usage: loom-cli project children",
        ),
        (
            owned(&["project", "messages", "--help"]),
            "Usage: loom-cli project messages",
        ),
        (
            owned(&["project", "send", "--help"]),
            "Usage: loom-cli project send",
        ),
        (
            owned(&["project", "child", "pause", "--help"]),
            "Usage: loom-cli project child",
        ),
        (
            owned(&["project", "archive", "--help"]),
            "Usage: loom-cli project archive",
        ),
        (
            owned(&["project", "delete", "--help"]),
            "Usage: loom-cli project delete",
        ),
        (
            owned(&["project", "worktrees", "--help"]),
            "Usage: loom-cli project worktrees",
        ),
        (
            owned(&["project", "worktree", "get", "--help"]),
            "Usage: loom-cli project worktree get",
        ),
        (
            owned(&["project", "worktree", "diff", "--help"]),
            "Usage: loom-cli project worktree diff",
        ),
        (
            owned(&["project", "worktree", "integrate", "--help"]),
            "Usage: loom-cli project worktree integrate",
        ),
        (
            owned(&["project", "worktree", "cleanup", "--help"]),
            "Usage: loom-cli project worktree cleanup",
        ),
    ] {
        let page = run_owned(&mut client, &arguments);
        assert_eq!(page.code, exit::OK, "{arguments:?}");
        assert!(
            page.stdout.starts_with(usage),
            "{arguments:?} printed {}",
            page.stdout
        );
        assert!(page.stdout.contains("Examples"), "{arguments:?}");
        assert!(page.stdout.contains("--json"), "{arguments:?}");
        assert!(!page.stdout.contains("Verbs:"), "{arguments:?}");
    }

    // A sub-verb index page names its usage without claiming the flags of the
    // sub-verb it lists.
    let cache_index = run(&mut client, &["cache", "--help"]);
    assert_eq!(cache_index.code, exit::OK);
    assert!(
        cache_index
            .stdout
            .starts_with("Usage: loom-cli cache prune"),
        "{}",
        cache_index.stdout
    );
    assert!(
        cache_index.stdout.contains("prune"),
        "{}",
        cache_index.stdout
    );

    // A bare --help and an unknown verb keep the global manual.
    let manual = run(&mut client, &["--help"]);
    assert_eq!(manual.code, exit::OK);
    assert_eq!(manual.stdout, args::HELP);
    assert!(manual.stdout.contains("Verbs:"));
    let unknown = run(&mut client, &["mystery", "--help"]);
    assert_eq!(unknown.code, exit::OK);
    assert_eq!(unknown.stdout, args::HELP);
}

#[test]
fn result_reports_a_repository_and_states_when_there_is_nothing() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    let session_text = session_id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    // A session with no repository and no task has nothing to report.
    let empty = run(&mut client, &["result", "--session", &session_text]);
    assert_eq!(empty.code, exit::OK, "{}", empty.stderr);
    assert_eq!(
        empty.stdout,
        format!("session {session_id}\nnothing to report\n")
    );
    let envelope = json_envelope(&run(
        &mut client,
        &["result", "--session", &session_text, "--json"],
    ));
    assert_eq!(envelope["data"]["empty"], true);
    assert_eq!(envelope["data"]["repositories"], serde_json::json!([]));

    // A local repository with one commit and one modified file reports its
    // branch, head, diffstat, and changed path.
    let repository = temporary_path("result-repository");
    std::fs::create_dir_all(&repository).unwrap();
    if !git(&repository, &["init", "-q"]) {
        println!("skipping: git could not be spawned");
        std::fs::remove_dir_all(&repository).ok();
        return;
    }
    std::fs::write(repository.join("README"), "one\n").unwrap();
    assert!(git(&repository, &["add", "README"]));
    assert!(git(
        &repository,
        &[
            "-c",
            "user.name=loom cli test",
            "-c",
            "user.email=cli@example.invalid",
            "commit",
            "-q",
            "-m",
            "initial",
        ]
    ));
    let source = repository.to_string_lossy().into_owned();
    let path = repository
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let attached = fixture
        .control
        .request(RequestEnvelope::new(ClientRequest::Repository(
            RepositoryRequest::AttachSessionRepository {
                session_id,
                source,
                path: path.clone(),
                revision: None,
                reuse_local: false,
            },
        )));
    let repository_id = match attached.result {
        Ok(ServerResponse::Repository(RepositoryResponse::SessionRepositoryAttached(
            repository,
        ))) => repository.id,
        other => panic!("unexpected attach response: {other:?}"),
    };

    // The clone is clean; edit the session's copy so the result has a change
    // to report.
    let edited = fixture
        .control
        .request(RequestEnvelope::new(ClientRequest::Filesystem(
            FilesystemRequest::ApplySessionFilesystemEdit {
                session_id,
                edit: loom_core::WorkspaceEdit {
                    path: format!("{path}/README"),
                    old_text: "one\n".to_owned(),
                    new_text: "one\ntwo\n".to_owned(),
                    expected_revision: None,
                },
            },
        )));
    assert!(
        matches!(
            edited.result,
            Ok(ServerResponse::Filesystem(
                FilesystemResponse::WorkspaceEditApplied(_)
            ))
        ),
        "edit: {:?}",
        edited.result
    );

    let reported = run(
        &mut client,
        &["result", "--session", &session_text, "--json"],
    );
    assert_eq!(reported.code, exit::OK, "{}", reported.stderr);
    let envelope = json_envelope(&reported);
    assert_eq!(envelope["data"]["empty"], false);
    let reported_repository = &envelope["data"]["repositories"][0];
    assert_eq!(
        reported_repository["id"],
        repository_id.to_string().as_str()
    );
    assert_eq!(reported_repository["path"], path.as_str());
    assert!(
        reported_repository["branch"]
            .as_str()
            .is_some_and(|branch| !branch.is_empty()),
        "branch: {}",
        reported_repository["branch"]
    );
    assert_eq!(
        reported_repository["head"].as_str().map(str::len),
        Some(40),
        "head: {}",
        reported_repository["head"]
    );
    assert_eq!(reported_repository["changed_paths"][0]["path"], "README");
    assert_eq!(
        reported_repository["changed_paths"][0]["status"],
        "modified"
    );
    assert_eq!(reported_repository["diffstat"]["files"], 1);
    assert!(reported_repository["diffstat"]["added"].as_u64().unwrap() >= 1);

    let text = run(&mut client, &["result", "--session", &session_text]);
    assert_eq!(text.code, exit::OK, "{}", text.stderr);
    assert!(text.stdout.starts_with(&format!("session {session_id}\n")));
    assert!(
        text.stdout
            .contains(&format!("repository {repository_id} {path}\n")),
        "{}",
        text.stdout
    );
    assert!(text.stdout.contains("\ndiffstat 1 "), "{}", text.stdout);
    assert!(
        text.stdout.contains("\nchanged modified README\n"),
        "{}",
        text.stdout
    );

    // Task evidence is named when a task is asked for, and an empty set says so.
    let task = match fixture
        .control
        .request(RequestEnvelope::new(ClientRequest::Task(
            loom_protocol::TaskRequest::StartSessionTask {
                session_id,
                spec: loom_core::TaskSpec {
                    kind: loom_core::TaskKind::Command,
                    label: "noop".to_owned(),
                    command: "true".to_owned(),
                    args: Vec::new(),
                    cwd: None,
                    output_limit_bytes: None,
                    artifact_paths: Vec::new(),
                },
            },
        )))
        .result
    {
        Ok(ServerResponse::Task(loom_protocol::TaskResponse::TaskStarted(task))) => task.id,
        other => panic!("unexpected task response: {other:?}"),
    };
    let with_task = run(
        &mut client,
        &[
            "result",
            "--session",
            &session_text,
            "--task",
            &task.to_string(),
        ],
    );
    assert_eq!(with_task.code, exit::OK, "{}", with_task.stderr);
    assert!(
        with_task.stdout.contains("\nevidence none\n"),
        "{}",
        with_task.stdout
    );

    fixture.backend.shutdown().unwrap();
    std::fs::remove_dir_all(&repository).ok();
}

/// Runs one git command in `directory`, returning whether it succeeded.
fn git(directory: &std::path::Path, arguments: &[&str]) -> bool {
    match std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .output()
    {
        Ok(output) => output.status.success(),
        Err(_) => false,
    }
}

#[test]
fn run_new_creates_a_fresh_session_and_replays_with_one_base() {
    let fixture = empty_fixture();
    let workspace = fixture.workspace.id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    // A first run completes, leaving a session of that name in a terminal
    // state, which is exactly what a retrigger used to trip over.
    let first = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "retrigger",
            "--approval-policy",
            "auto",
            "--json",
        ],
    );
    assert_eq!(first.code, exit::OK, "{}", first.stderr);
    let first_envelope = json_envelope(&first);
    let first_session: AgentSessionId = first_envelope["data"]["session"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let waited = run(
        &mut client,
        &[
            "wait",
            "--session",
            &first_session.to_string(),
            "--until",
            "terminal",
            "--timeout",
            "10",
        ],
    );
    assert_eq!(waited.code, exit::OK, "{}", waited.stderr);

    // A plain run keeps reusing the session by name, and a completed session
    // refuses a second run.
    let reused = run(
        &mut client,
        &["run", "--workspace", &workspace, "--task", "retrigger"],
    );
    assert_eq!(reused.code, exit::GONE, "{}", reused.stderr);
    assert!(reused.stderr.contains("invalid_state"), "{}", reused.stderr);

    // `--new` creates a second session with the same name and starts it.
    let fresh = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "retrigger",
            "--new",
            "--json",
        ],
    );
    assert_eq!(fresh.code, exit::OK, "{}", fresh.stderr);
    let fresh_envelope = json_envelope(&fresh);
    assert_eq!(fresh_envelope["data"]["created"], true);
    let fresh_session: AgentSessionId = fresh_envelope["data"]["session"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(fresh_session, first_session, "a name is not an identity");
    let named = live_sessions(&fixture.control, fixture.workspace.id)
        .into_iter()
        .filter(|session| session.name == "retrigger")
        .count();
    assert_eq!(named, 2, "--new never matches a session by name");

    // One base drives the whole command: repeating it reuses the session and
    // the run instead of creating a second of either.
    let base = RequestId::new().to_string();
    let arguments = [
        "run",
        "--workspace",
        &workspace,
        "--task",
        "idempotent",
        "--new",
        "--request-id",
        &base,
        "--json",
    ];
    let once = run(&mut client, &arguments);
    assert_eq!(once.code, exit::OK, "{}", once.stderr);
    let twice = run(&mut client, &arguments);
    assert_eq!(twice.code, exit::OK, "{}", twice.stderr);
    let once = json_envelope(&once);
    let twice = json_envelope(&twice);
    assert_eq!(
        once["data"]["session"]["id"],
        twice["data"]["session"]["id"]
    );
    assert_eq!(once["data"]["run"]["id"], twice["data"]["run"]["id"]);
    assert_ne!(
        once["data"]["request_ids"]["session"], once["data"]["request_ids"]["run"],
        "the two mutations never share one id"
    );
    assert_eq!(once["data"]["request_ids"]["run"], base.as_str());
    let idempotent_session: AgentSessionId = once["data"]["session"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        live_sessions(&fixture.control, fixture.workspace.id)
            .into_iter()
            .filter(|session| session.name == "idempotent")
            .count(),
        1,
        "a replayed --new creates one session"
    );
    assert_eq!(
        started_run_ids(&fixture.control, idempotent_session).len(),
        1,
        "a replayed --new starts one run"
    );

    fixture.backend.shutdown().unwrap();
}

#[test]
fn the_parser_covers_the_control_verbs_and_rejects_their_mistakes() {
    let workspace = WorkspaceId::new().to_string();
    let session = AgentSessionId::new().to_string();
    let run = RunId::new().to_string();
    let call = ToolCallId::new().to_string();
    let task = loom_core::TaskId::new().to_string();

    assert!(matches!(
        invocation(&["send", "--run", &run, "--text", "go"]).verb,
        Verb::Send { .. }
    ));
    assert!(matches!(
        invocation(&["answer", "--run", &run, "--text", "yes"]).verb,
        Verb::Answer { .. }
    ));
    assert!(matches!(
        invocation(&["approve", "--run", &run, "--tool-call", &call]).verb,
        Verb::Approve { .. }
    ));
    assert!(matches!(
        invocation(&[
            "deny",
            "--run",
            &run,
            "--tool-call",
            &call,
            "--reason",
            "no"
        ])
        .verb,
        Verb::Deny { .. }
    ));
    assert!(matches!(
        invocation(&["wait", "--session", &session, "--until", "terminal"]).verb,
        Verb::Wait {
            until: args::WaitUntil::Terminal,
            ..
        }
    ));
    assert!(matches!(
        invocation(&["status", "--session", &session, "--format", "verb"]).verb,
        Verb::Status {
            format: args::StatusFormat::Verb,
            ..
        }
    ));
    assert!(matches!(
        invocation(&["status", "--session", &session]).verb,
        Verb::Status { tree: false, .. }
    ));
    assert!(matches!(
        invocation(&["status", "--session", &session, "--tree"]).verb,
        Verb::Status { tree: true, .. }
    ));
    assert!(matches!(
        invocation(&["liveness", "--session", &session]).verb,
        Verb::Liveness { .. }
    ));
    assert!(matches!(
        invocation(&["result", "--session", &session, "--task", &task]).verb,
        Verb::Result { .. }
    ));
    let Verb::Run(run_args) =
        invocation(&["run", "--workspace", &workspace, "--task", "a", "--new"]).verb
    else {
        panic!("run --new parses as run");
    };
    assert!(run_args.new);

    assert!(parse_error(&["send", "--text", "go"]).contains("requires --run"));
    assert!(parse_error(&["answer", "--run", &run]).contains("requires --text"));
    assert!(parse_error(&["approve", "--run", &run]).contains("requires --tool-call"));
    assert!(parse_error(&["stop", "--run", &run, "--archive"]).contains("requires --session"));
    assert!(parse_error(&["stop", "--run", &run, "--session", &session]).contains("only applies"));
    assert!(
        parse_error(&["wait", "--session", &session, "--until", "soon"])
            .contains("blocked or terminal")
    );
    assert!(
        parse_error(&["wait", "--session", &session, "--timeout", "0"])
            .contains("greater than zero")
    );
    assert!(
        parse_error(&["status", "--session", &session, "--format", "jsonl"])
            .contains("text or verb")
    );
    assert!(
        parse_error(&[
            "status",
            "--session",
            &session,
            "--tree",
            "--format",
            "verb"
        ])
        .contains("--format text")
    );
    assert!(parse_error(&["liveness"]).contains("requires --session"));
    assert!(
        parse_error(&["result", "--session", &session, "--task", "no"])
            .contains("not a valid task id")
    );
}

#[test]
fn the_parser_accepts_a_request_id_on_every_mutating_verb() {
    let run_text = RunId::new().to_string();
    let session = AgentSessionId::new().to_string();
    let call = ToolCallId::new().to_string();
    let request_id = RequestId::new();
    let key = request_id.to_string();

    // Every mutating verb takes the flag, with and without it present. The
    // operator lifecycle verbs key their own archive, deletion, integration,
    // or cleanup request the same way.
    let task_text = TaskId::new().to_string();
    for arguments in [
        vec!["send", "--run", &run_text, "--text", "go"],
        vec!["project", "send", &session, "--text", "go"],
        vec!["answer", "--run", &run_text, "--text", "yes"],
        vec!["approve", "--run", &run_text, "--tool-call", &call],
        vec!["deny", "--run", &run_text, "--tool-call", &call],
        vec!["stop", "--run", &run_text],
        vec!["delete", &session],
        vec!["session", "archive", &session],
        vec!["session", "delete", &session],
        vec!["project", "archive", &session],
        vec!["project", "delete", &session],
        vec![
            "project",
            "worktree",
            "integrate",
            &session,
            "--task",
            &task_text,
        ],
        vec![
            "project", "worktree", "cleanup", &session, "--task", &task_text, "--remove",
        ],
        vec![
            "project",
            "child",
            "pause",
            &task_text,
            "--session",
            &session,
        ],
    ] {
        assert_eq!(
            verb_request_id(&invocation(&arguments).verb),
            None,
            "{arguments:?}"
        );
        let mut keyed = arguments.clone();
        keyed.extend(["--request-id", &key]);
        assert_eq!(
            verb_request_id(&invocation(&keyed).verb),
            Some(request_id),
            "{keyed:?}"
        );
    }
    let equals = format!("--request-id={key}");
    for keyed in [
        vec!["send", "--run", &run_text, "--text", "go", &equals],
        vec!["project", "send", &session, "--text", "go", &equals],
        vec!["session", "archive", &session, &equals],
        vec!["session", "delete", &session, &equals],
        vec!["project", "archive", &session, &equals],
        vec!["project", "delete", &session, &equals],
        vec![
            "project",
            "worktree",
            "integrate",
            &session,
            "--task",
            &task_text,
            &equals,
        ],
        vec![
            "project", "worktree", "cleanup", &session, "--task", &task_text, "--keep", &equals,
        ],
    ] {
        assert_eq!(
            verb_request_id(&invocation(&keyed).verb),
            Some(request_id),
            "the equals form reaches the same place: {keyed:?}"
        );
    }

    // A verb whose mutation the flag does not key rejects it as a usage error.
    let mut offline = OfflineClient;
    for arguments in [
        vec!["wait", "--session", &session, "--request-id", &key],
        vec!["ls", "--request-id", &key],
        vec!["status", "--session", &session, "--request-id", &key],
        vec!["liveness", "--session", &session, "--request-id", &key],
    ] {
        let refused = run_owned(&mut offline, &owned(&arguments));
        assert_eq!(refused.code, exit::USAGE, "{arguments:?}");
        assert_eq!(refused.stdout, "", "{arguments:?}");
        assert!(
            refused.stderr.contains("does not apply"),
            "{arguments:?}: {}",
            refused.stderr
        );
    }

    // A value that is not a UUID is a usage error with one wording.
    let message = "'not-a-uuid' is not a valid request id; --request-id takes a UUID";
    assert_eq!(
        parse_error(&[
            "send",
            "--run",
            &run_text,
            "--text",
            "go",
            "--request-id",
            "not-a-uuid"
        ]),
        message
    );
    assert_eq!(
        parse_error(&["delete", &session, "--request-id", "not-a-uuid"]),
        message
    );
    assert_eq!(
        parse_error(&[
            "run",
            "--workspace",
            &WorkspaceId::new().to_string(),
            "--task",
            "a task",
            "--request-id",
            "not-a-uuid"
        ]),
        message,
        "run shares the same helper and the same wording"
    );
    let refused = run(
        &mut offline,
        &[
            "approve",
            "--run",
            &run_text,
            "--tool-call",
            &call,
            "--request-id",
            "not-a-uuid",
        ],
    );
    assert_eq!(refused.code, exit::USAGE, "{}", refused.stderr);
    assert_eq!(refused.stdout, "");
    assert!(refused.stderr.contains(message), "{}", refused.stderr);
}

/// The idempotency key a parsed verb carries, for the verbs that take one.
fn verb_request_id(verb: &Verb) -> Option<RequestId> {
    match verb {
        Verb::Run(args) => args.request_id,
        Verb::Send { request_id, .. }
        | Verb::Answer { request_id, .. }
        | Verb::Approve { request_id, .. }
        | Verb::Deny { request_id, .. }
        | Verb::Stop { request_id, .. }
        | Verb::Delete { request_id, .. }
        | Verb::SessionArchive { request_id, .. }
        | Verb::SessionDelete { request_id, .. }
        | Verb::ProjectArchive { request_id, .. }
        | Verb::ProjectDelete { request_id, .. }
        | Verb::ProjectSend { request_id, .. }
        | Verb::ProjectChild { request_id, .. }
        | Verb::ProjectWorktreeIntegrate { request_id, .. }
        | Verb::ProjectWorktreeCleanup { request_id, .. } => *request_id,
        _ => None,
    }
}

#[test]
fn wait_reports_blocked_and_terminal_and_is_always_bounded() {
    // Blocked: the run parks on the first approval and the wait returns at once
    // with the attempt and the tool call in both the text and the envelope.
    let blocked_fixture = fixture();
    let session_id = blocked_fixture.session.id;
    pin_default_policy(&blocked_fixture.control, session_id);
    let run_id = start_run(&blocked_fixture.control, session_id);
    let projection = await_run_state(
        &blocked_fixture.control,
        session_id,
        AgentRunState::AwaitingApproval,
    );
    let attempt = projection
        .active_run
        .as_ref()
        .expect("a run")
        .run
        .attempt_id;
    let call = projection
        .active_run
        .as_ref()
        .and_then(|active| active.pending_approval.as_ref())
        .map(|call| call.id)
        .expect("a pending approval");
    let session_text = session_id.to_string();
    let mut client = InProcessClient::new(&blocked_fixture.backend);

    let blocked = run(
        &mut client,
        &[
            "wait",
            "--session",
            &session_text,
            "--until",
            "blocked",
            "--timeout",
            "10",
        ],
    );
    assert_eq!(blocked.code, exit::BLOCKED, "{}", blocked.stderr);
    // The blocked line names the run as well as the attempt and the tool call,
    // because `loom-cli approve --run` needs the run id. The approve line is the
    // exact command that unblocks the run.
    assert_eq!(
        blocked.stdout,
        format!(
            "run {run_id} awaiting_approval\nblocked {run_id} {attempt} {call}\n\
             approve loom-cli approve --run {run_id} --tool-call {call}\n"
        )
    );

    let blocked_json = run(
        &mut client,
        &[
            "wait",
            "--session",
            &session_text,
            "--timeout",
            "10",
            "--json",
        ],
    );
    assert_eq!(blocked_json.code, exit::BLOCKED, "{}", blocked_json.stderr);
    let envelope = json_envelope(&blocked_json);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["data"]["blocked"], true);
    assert_eq!(envelope["data"]["run_id"], run_id.to_string());
    assert_eq!(
        envelope["data"]["approve_command"],
        format!("loom-cli approve --run {run_id} --tool-call {call}")
    );
    assert_eq!(envelope["data"]["attempt_id"], attempt.to_string().as_str());
    assert_eq!(envelope["data"]["tool_call_id"], call.to_string().as_str());

    // Terminal: an auto-approved run completes, and the wait exits 0.
    let completed_fixture = fixture();
    let completed_session = completed_fixture.session.id;
    pin_auto_policy(&completed_fixture.control, completed_session);
    let completed_run = start_run(&completed_fixture.control, completed_session);
    let mut completed_client = InProcessClient::new(&completed_fixture.backend);
    let completed = run(
        &mut completed_client,
        &[
            "wait",
            "--session",
            &completed_session.to_string(),
            "--until",
            "terminal",
            "--timeout",
            "10",
        ],
    );
    assert_eq!(completed.code, exit::OK, "{}", completed.stderr);
    assert_eq!(completed.stdout, format!("run {completed_run} completed\n"));

    // A cancelled run is terminal as well, and a terminal state is exit 0; the
    // envelope's state and terminal fields carry the outcome.
    let stop_fixture = fixture();
    let stop_session = stop_fixture.session.id;
    pin_default_policy(&stop_fixture.control, stop_session);
    let stop_run = start_run(&stop_fixture.control, stop_session);
    await_run_state(
        &stop_fixture.control,
        stop_session,
        AgentRunState::AwaitingApproval,
    );
    let stop_text = stop_run.to_string();
    let mut stop_client = InProcessClient::new(&stop_fixture.backend);
    assert_eq!(
        run(&mut stop_client, &["stop", "--run", &stop_text]).code,
        exit::OK
    );
    let cancelled = run(
        &mut stop_client,
        &[
            "wait",
            "--session",
            &stop_session.to_string(),
            "--until",
            "terminal",
            "--timeout",
            "10",
        ],
    );
    assert_eq!(cancelled.code, exit::OK, "{}", cancelled.stderr);
    assert_eq!(cancelled.stdout, format!("run {stop_run} cancelled\n"));
    let cancelled_json = run(
        &mut stop_client,
        &[
            "wait",
            "--session",
            &stop_session.to_string(),
            "--until",
            "terminal",
            "--timeout",
            "10",
            "--json",
        ],
    );
    assert_eq!(cancelled_json.code, exit::OK, "{}", cancelled_json.stderr);
    let envelope = json_envelope(&cancelled_json);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["data"]["state"], "cancelled");
    assert_eq!(envelope["data"]["terminal"], true);
    assert_eq!(envelope["data"]["blocked"], false);

    // A session with no run has nothing to observe, so the bound reports a
    // timeout instead of waiting forever.
    let idle_fixture = fixture();
    let mut idle_client = InProcessClient::new(&idle_fixture.backend);
    let idle = run(
        &mut idle_client,
        &[
            "wait",
            "--session",
            &idle_fixture.session.id.to_string(),
            "--until",
            "terminal",
            "--timeout",
            "1",
        ],
    );
    assert_eq!(idle.code, exit::TIMEOUT, "{}", idle.stderr);
    assert!(idle.stderr.contains("deadline_exceeded"), "{}", idle.stderr);
}

#[test]
fn status_prints_its_lines_and_the_derived_declaration() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    let session_text = session_id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    let idle = run(&mut client, &["status", "--session", &session_text]);
    assert_eq!(idle.code, exit::OK, "{}", idle.stderr);
    assert_eq!(
        idle.stdout,
        format!("session {session_id} idle {}\n", fixture.session.name)
    );
    let idle_verb = run(
        &mut client,
        &["status", "--session", &session_text, "--format", "verb"],
    );
    assert_eq!(idle_verb.stdout, "done: idle -\n");

    pin_default_policy(&fixture.control, session_id);
    let run_id = start_run(&fixture.control, session_id);
    let projection = await_run_state(
        &fixture.control,
        session_id,
        AgentRunState::AwaitingApproval,
    );
    let call = projection
        .active_run
        .as_ref()
        .and_then(|active| active.pending_approval.as_ref())
        .map(|call| call.id)
        .expect("a pending approval");
    let blocked = run(&mut client, &["status", "--session", &session_text]);
    assert_eq!(blocked.code, exit::OK, "{}", blocked.stderr);
    assert_eq!(
        blocked.stdout,
        format!(
            "session {session_id} awaiting_approval {}\nrun {run_id} awaiting_approval\npending {call}\n",
            fixture.session.name
        )
    );
    let verb = run(
        &mut client,
        &[
            "status",
            "--session",
            &session_text,
            "--format",
            "verb",
            "--json",
        ],
    );
    assert_eq!(verb.code, exit::OK, "{}", verb.stderr);
    let envelope = json_envelope(&verb);
    assert_eq!(envelope["data"]["verdict"], "blocked");
    assert_eq!(
        envelope["data"]["declaration"],
        format!("blocked: awaiting_approval {run_id}")
    );
    assert_eq!(envelope["data"]["state"], "awaiting_approval");
}

/// A session metadata projection of a run that is executing `activities`,
/// which is the answer `status` reads.
fn active_run_projection(
    session_id: AgentSessionId,
    run_id: RunId,
    activities: Vec<AgentActivityRecord>,
) -> AgentSessionSnapshotProjection {
    AgentSessionSnapshotProjection {
        session: AgentSessionSnapshot {
            id: session_id,
            workspace_id: WorkspaceId::new(),
            name: "running tool".to_owned(),
            goal: None,
            state: AgentSessionState::Executing,
            created_at: synthetic_time(),
            updated_at: synthetic_time(),
            title_source: Default::default(),
            intended_model: None,
            intended_thinking: None,
        },
        active_run: Some(AgentRunSnapshotProjection {
            run: AgentRunSnapshot {
                id: run_id,
                attempt_id: RunAttemptId::new(),
                control_revision: 1,
                session_id,
                task: "run the tests".to_owned(),
                model: ModelId::new("deterministic/demo"),
                thinking: None,
                state: AgentRunState::Executing,
                started_at: synthetic_time(),
                updated_at: synthetic_time(),
                completed_at: None,
                summary: None,
                evidence: Vec::new(),
                approval_policy: None,
                jev: None,
            },
            plan: Vec::new(),
            plan_progress: Default::default(),
            messages: Vec::new(),
            pending_approval: None,
            pending_input: None,
            usage: Default::default(),
            activities,
            message_timeline_ordinals: Vec::new(),
        }),
        latest_sequence: EventSequence::default(),
        approval_policy: ApprovalPolicy::default(),
        auto_approve_actions: true,
    }
}

/// A client that answers the session metadata read with `projection`, which is
/// how a run executing a tool is produced without a provider that stalls.
fn scripted_status_client(
    backend: &Arc<InProcessBackend>,
    projection: AgentSessionSnapshotProjection,
) -> Wrapped<InProcessClient> {
    let projection = Rc::new(projection);
    Wrapped::new(InProcessClient::new(backend)).after(move |request, response| {
        if matches!(
            request,
            ClientRequest::Session(SessionRequest::GetAgentSessionSnapshotMetadata { .. })
        ) {
            response.result = Ok(ServerResponse::Session(
                SessionResponse::AgentSessionSnapshot(Box::new(projection.as_ref().clone())),
            ));
        }
    })
}

/// A command activity of `call` in `status`, which is the kind a shell call
/// records.
fn command_activity(
    run_id: RunId,
    call: &ToolCall,
    status: AgentActivityStatus,
    started_at: Timestamp,
) -> AgentActivityRecord {
    AgentActivityRecord {
        id: ActivityId::new(),
        run_id,
        timeline_ordinal: 1,
        parent_id: None,
        step_id: None,
        kind: AgentActivityKind::Command,
        status,
        started_at,
        completed_at: None,
        elapsed_ms: None,
        data: AgentActivityData::Command {
            call: call.clone(),
            command: "cargo".to_owned(),
            args: vec!["test".to_owned()],
            cwd: None,
            result: None,
        },
    }
}

/// A model turn of `run_id`, which carries no tool call at all.
fn model_turn_activity(run_id: RunId, status: AgentActivityStatus) -> AgentActivityRecord {
    AgentActivityRecord {
        id: ActivityId::new(),
        run_id,
        timeline_ordinal: 1,
        parent_id: None,
        step_id: None,
        kind: AgentActivityKind::ModelTurn,
        status,
        started_at: synthetic_time(),
        completed_at: None,
        elapsed_ms: None,
        data: AgentActivityData::ModelTurn {
            model: ModelId::new("deterministic/demo"),
        },
    }
}

#[test]
fn status_reports_the_running_tool_call_and_how_long_it_has_run() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    let run_id = RunId::new();
    let call = ToolCall {
        id: ToolCallId::new(),
        name: "run_command".to_owned(),
        arguments: serde_json::json!({ "command": "cargo", "args": ["test"] }),
    };
    // Started 65 seconds ago, so the label is the minute-and-seconds form.
    let started_at = Timestamp::from_unix_millis(Timestamp::now().as_unix_millis() - 65_000);
    let mut client = scripted_status_client(
        &fixture.backend,
        active_run_projection(
            session_id,
            run_id,
            vec![command_activity(
                run_id,
                &call,
                AgentActivityStatus::Started,
                started_at,
            )],
        ),
    );

    let status = run(
        &mut client,
        &["status", "--session", &session_id.to_string()],
    );
    assert_eq!(status.code, exit::OK, "{}", status.stderr);
    let lines: Vec<&str> = status.stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{}", status.stdout);
    assert_eq!(lines[1], format!("run {run_id} executing"));
    assert!(
        lines[2].starts_with(&format!("tool run_command {} 1m 5s ", call.id)),
        "{}",
        lines[2]
    );
    assert!(lines[2].contains("\"command\":\"cargo\""), "{}", lines[2]);

    let envelope = json_envelope(&run(
        &mut client,
        &["status", "--session", &session_id.to_string(), "--json"],
    ));
    assert_eq!(envelope["data"]["running_tool"]["name"], "run_command");
    assert_eq!(
        envelope["data"]["running_tool"]["tool_call_id"],
        call.id.to_string()
    );
    assert_eq!(envelope["data"]["running_tool"]["elapsed"], "1m 5s");
    assert!(
        envelope["data"]["running_tool"]["elapsed_ms"]
            .as_u64()
            .unwrap_or_default()
            >= 65_000,
        "{}",
        envelope["data"]["running_tool"]
    );
    assert!(
        envelope["data"]["running_tool"]["arguments"]
            .as_str()
            .unwrap_or_default()
            .contains("cargo"),
        "{}",
        envelope["data"]["running_tool"]
    );
}

#[test]
fn status_reports_no_running_tool_when_none_is_executing() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    let run_id = RunId::new();
    let call = ToolCall {
        id: ToolCallId::new(),
        name: "run_command".to_owned(),
        arguments: serde_json::json!({ "command": "cargo" }),
    };
    // A finished call, a call awaiting a decision, and a model turn are not a
    // running tool, whatever order the activities are in.
    for activities in [
        vec![command_activity(
            run_id,
            &call,
            AgentActivityStatus::Completed,
            synthetic_time(),
        )],
        vec![command_activity(
            run_id,
            &call,
            AgentActivityStatus::AwaitingApproval,
            synthetic_time(),
        )],
        vec![model_turn_activity(run_id, AgentActivityStatus::Started)],
    ] {
        let mut client = scripted_status_client(
            &fixture.backend,
            active_run_projection(session_id, run_id, activities),
        );
        let status = run(
            &mut client,
            &["status", "--session", &session_id.to_string()],
        );
        assert_eq!(status.code, exit::OK, "{}", status.stderr);
        assert_eq!(
            status.stdout,
            format!("session {session_id} executing running tool\nrun {run_id} executing\n")
        );
        let envelope = json_envelope(&run(
            &mut client,
            &["status", "--session", &session_id.to_string(), "--json"],
        ));
        assert_eq!(envelope["data"]["running_tool"], serde_json::Value::Null);
    }
}

#[test]
fn status_never_prints_a_secret_in_the_running_arguments() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    let run_id = RunId::new();
    let call = ToolCall {
        id: ToolCallId::new(),
        name: "run_command".to_owned(),
        arguments: serde_json::json!({
            "command": "gh auth login --with-token",
            "api_key": "sk-live-0123456789",
            "path": "src/lib.rs",
            "output": "0123456789".repeat(64),
        }),
    };
    let mut client = scripted_status_client(
        &fixture.backend,
        active_run_projection(
            session_id,
            run_id,
            vec![command_activity(
                run_id,
                &call,
                AgentActivityStatus::Started,
                synthetic_time(),
            )],
        ),
    );

    let status = run(
        &mut client,
        &["status", "--session", &session_id.to_string()],
    );
    assert_eq!(status.code, exit::OK, "{}", status.stderr);
    assert!(status.stdout.contains("[redacted]"), "{}", status.stdout);
    assert!(
        !status.stdout.contains("sk-live-0123456789"),
        "{}",
        status.stdout
    );
    assert!(status.stdout.contains("bytes omitted"), "{}", status.stdout);
    assert!(status.stdout.contains("src/lib.rs"), "{}", status.stdout);

    let envelope = json_envelope(&run(
        &mut client,
        &["status", "--session", &session_id.to_string(), "--json"],
    ));
    let arguments = envelope["data"]["running_tool"]["arguments"]
        .as_str()
        .unwrap_or_default();
    assert!(!arguments.contains("sk-live-0123456789"), "{arguments}");
    assert!(arguments.contains("[redacted]"), "{arguments}");
}

/// A token without `ReadUsage`, or an older worker, never grants the usage
/// read, and `status` must still report the session with Jev unknown (null).
#[test]
fn status_without_read_usage_reports_the_session_with_jev_unknown() {
    let fixture = fixture();
    let session_text = fixture.session.id.to_string();
    let mut client = Wrapped::new(InProcessClient::new(&fixture.backend)).before(|envelope| {
        if let ClientRequest::Control(ControlRequest::Negotiate { capabilities, .. }) =
            &mut envelope.request
        {
            *capabilities = CapabilitySet::new(
                capabilities
                    .iter()
                    .copied()
                    .filter(|capability| *capability != Capability::ReadUsage),
            );
        }
    });

    let text = run(&mut client, &["status", "--session", &session_text]);
    assert_eq!(text.code, exit::OK, "{}", text.stderr);
    assert!(text.stdout.starts_with("session "), "{}", text.stdout);
    assert!(!text.stdout.contains("jev"), "{}", text.stdout);

    let envelope = json_envelope(&run(
        &mut client,
        &["status", "--session", &session_text, "--json"],
    ));
    for field in [
        "jev_calls",
        "jev_tokens",
        "jev_input_tokens",
        "jev_output_tokens",
        "jev_cached_input_tokens",
        "jev_model",
    ] {
        assert_eq!(envelope["data"][field], serde_json::Value::Null, "{field}");
    }
}

/// A server older than Jev accounting sends usage without a `decider` bucket;
/// `status` reports every `jev_*` field as null (unknown), never 0.
#[test]
fn status_reports_unknown_jev_usage_against_an_older_server() {
    let fixture = fixture();
    let session_text = fixture.session.id.to_string();
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(|request, response| {
            if matches!(request, ClientRequest::Usage(_))
                && let Ok(loom_protocol::ServerResponse::Usage(
                    loom_protocol::UsageResponse::SessionUsage { usage, .. },
                )) = &mut response.result
            {
                // Re-decode the usage as an older server would have sent it.
                let mut value = serde_json::to_value(&*usage).unwrap();
                value.as_object_mut().unwrap().remove("decider");
                *usage = serde_json::from_value(value).unwrap();
            }
        });

    let envelope = json_envelope(&run(
        &mut client,
        &["status", "--session", &session_text, "--json"],
    ));
    for field in [
        "jev_calls",
        "jev_tokens",
        "jev_input_tokens",
        "jev_output_tokens",
        "jev_cached_input_tokens",
        "jev_model",
    ] {
        assert_eq!(envelope["data"][field], serde_json::Value::Null, "{field}");
    }
    let text = run(&mut client, &["status", "--session", &session_text]);
    assert!(!text.stdout.contains("jev"), "{}", text.stdout);
}

/// A usage read the worker refuses is treated as unknown, not as a failure.
#[test]
fn status_survives_a_refused_usage_read() {
    let fixture = fixture();
    let session_text = fixture.session.id.to_string();
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(|request, response| {
            if matches!(request, ClientRequest::Usage(_)) {
                response.result = Err(loom_core::LoomError::new(
                    loom_core::ErrorCode::CapabilityDenied,
                    "denied",
                    false,
                ));
            }
        });

    let json = run(
        &mut client,
        &["status", "--session", &session_text, "--json"],
    );
    assert_eq!(json.code, exit::OK, "{}", json.stderr);
    let envelope = json_envelope(&json);
    assert_eq!(envelope["data"]["jev_calls"], serde_json::Value::Null);

    // With the read granted and answered, a session that made no decide call
    // reports zero rather than unknown.
    let mut plain = InProcessClient::new(&fixture.backend);
    let envelope = json_envelope(&run(
        &mut plain,
        &["status", "--session", &session_text, "--json"],
    ));
    assert_eq!(envelope["data"]["jev_calls"], 0);
    assert_eq!(envelope["data"]["jev_cached_input_tokens"], 0);
    assert_eq!(envelope["data"]["jev_model"], serde_json::Value::Null);
}

#[test]
fn status_tree_reports_a_standalone_session_as_a_one_agent_project() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    let session_text = session_id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    // A session that no project records is a one-agent project of its own, and
    // its project id is its own id.
    let tree = run(
        &mut client,
        &["status", "--session", &session_text, "--tree"],
    );
    assert_eq!(tree.code, exit::OK, "{}", tree.stderr);
    assert_eq!(
        tree.stdout,
        format!(
            "session {session_id} idle {}\nproject {session_id} done\nroot {session_id}\nagent {session_id} 1 idle done -\n",
            fixture.session.name
        )
    );

    let json = run(
        &mut client,
        &["status", "--session", &session_text, "--tree", "--json"],
    );
    assert_eq!(json.code, exit::OK, "{}", json.stderr);
    let envelope = json_envelope(&json);
    let project = &envelope["data"]["project"];
    assert_eq!(project["id"], session_text.as_str());
    assert_eq!(project["root_session_id"], session_text.as_str());
    assert_eq!(project["parent_project_id"], serde_json::Value::Null);
    assert_eq!(project["verdict"], "done");
    assert_eq!(
        project["counts"],
        serde_json::json!({"agents": 1, "tasks": 0, "worktrees": 0, "decisions": 0})
    );
    assert_eq!(project["agents"][0]["session_id"], session_text.as_str());
    assert_eq!(project["agents"][0]["depth"], 1);
    assert_eq!(project["agents"][0]["state"], "idle");
    assert_eq!(project["agents"][0]["verdict"], "done");
    assert_eq!(
        project["agents"][0]["task_summary"],
        serde_json::Value::Null
    );
    assert!(project["tasks"].as_array().unwrap().is_empty());
    assert!(project["worktrees"].as_array().unwrap().is_empty());
    assert!(project["decisions"].as_array().unwrap().is_empty());
    // The keys of the plain payload stay as they are.
    assert_eq!(envelope["data"]["state"], "idle");
    assert_eq!(envelope["data"]["verdict"], "done");
    assert_eq!(
        envelope["data"]["pending_tool_call"],
        serde_json::Value::Null
    );
}

#[test]
fn liveness_reports_each_verdict_with_its_exit_code() {
    let fixture = fixture();
    let session_text = fixture.session.id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    let alive = run(&mut client, &["liveness", "--session", &session_text]);
    assert_eq!(alive.code, exit::OK, "{}", alive.stderr);
    assert_eq!(
        alive.stdout,
        format!("liveness alive {}\n", fixture.session.id)
    );

    // An archived session is dead, not gone: the worker knows it.
    let archived = fixture
        .control
        .request(RequestEnvelope::new(ClientRequest::Session(
            SessionRequest::ArchiveAgentSession {
                session_id: fixture.session.id,
            },
        )));
    assert!(matches!(
        archived.result,
        Ok(ServerResponse::Session(
            SessionResponse::AgentSessionArchived(_)
        ))
    ));
    let dead = run(&mut client, &["liveness", "--session", &session_text]);
    assert_eq!(dead.code, exit::OK, "{}", dead.stderr);
    assert_eq!(
        dead.stdout,
        format!("liveness dead {}\n", fixture.session.id)
    );

    // An id the worker does not know is gone.
    let unknown_id = AgentSessionId::new();
    let gone = run(
        &mut client,
        &["liveness", "--session", &unknown_id.to_string()],
    );
    assert_eq!(gone.code, exit::GONE, "{}", gone.stderr);
    assert_eq!(gone.stdout, format!("liveness gone {unknown_id}\n"));

    // A transport failure is unknown, never gone.
    let mut unreachable = Wrapped::new(InProcessClient::new(&fixture.backend)).fail_on(|request| {
        matches!(
            request,
            ClientRequest::Session(SessionRequest::GetAgentSessionSnapshotMetadata { .. })
        )
        .then(|| {
            loom_core::LoomError::new(
                loom_core::ErrorCode::Internal,
                "the connection dropped",
                true,
            )
        })
    });
    let unknown = run(
        &mut unreachable,
        &["liveness", "--session", &session_text, "--json"],
    );
    assert_eq!(unknown.code, exit::UNREACHABLE, "{}", unknown.stderr);
    let envelope = json_envelope(&unknown);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["data"]["verdict"], "unknown");
    assert_eq!(envelope["data"]["state"], serde_json::Value::Null);
}

// 9. Operator verbs: worker node status, archive retention, and deletion.

fn scripted_node() -> loom_protocol::WorkerNodeStatus {
    loom_protocol::WorkerNodeStatus {
        node_id: "node-1".to_owned(),
        name: "worker".to_owned(),
        online: true,
        capabilities: CapabilitySet::new([
            Capability::ReadWorkerNodeStatus,
            Capability::JsonProtocol,
        ]),
        resources: loom_protocol::WorkerNodeResources {
            cpu_count: 8,
            cpu_usage_percent: Some(42),
            memory_usage_percent: None,
            memory_total_bytes: Some(17_179_869_184),
            memory_available_bytes: Some(8_589_934_592),
            disk_total_bytes: Some(512_110_190_592),
            disk_available_bytes: None,
        },
    }
}

#[test]
fn node_prints_one_line_per_field_and_the_json_envelope() {
    let fixture = fixture();
    let node = scripted_node();
    let scripted = node.clone();
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(move |request, response| {
            if matches!(
                request,
                ClientRequest::Control(ControlRequest::GetWorkerNodeStatus)
            ) {
                response.result = Ok(ServerResponse::Control(ControlResponse::WorkerNodeStatus(
                    scripted.clone(),
                )));
            }
        });

    let text = run(&mut client, &["node"]);
    assert_eq!(text.code, exit::OK, "{}", text.stderr);
    assert_eq!(text.stderr, "");
    assert_eq!(
        text.stdout,
        "node_id node-1\n\
         name worker\n\
         online true\n\
         capabilities 2 read_worker_node_status,json_protocol\n\
         cpu_count 8\n\
         cpu_usage_percent 42\n\
         memory_usage_percent unknown\n\
         memory_total_bytes 17179869184\n\
         memory_available_bytes 8589934592\n\
         disk_total_bytes 512110190592\n\
         disk_available_bytes unknown\n"
    );

    let envelope = run(&mut client, &["node", "--json"]);
    assert_eq!(envelope.code, exit::OK, "{}", envelope.stderr);
    let value = json_envelope(&envelope);
    assert_eq!(value["verb"], "node");
    assert_eq!(value["data"], serde_json::to_value(&node).unwrap());
}

#[test]
fn retention_get_and_set_report_and_persist_the_worker_policy() {
    let directory = temporary_path("retention");
    std::fs::create_dir_all(&directory).unwrap();
    let database = directory.join("state.sqlite");

    {
        let backend = InProcessBackend::new_persistent(&database).unwrap();
        let mut client = InProcessClient::new(&backend);

        let default = run(&mut client, &["retention", "get"]);
        assert_eq!(default.code, exit::OK, "{}", default.stderr);
        assert_eq!(
            default.stdout,
            "window 7d\nforce-discard false\nsub-agent 7d\n"
        );

        let set = run(
            &mut client,
            &[
                "retention",
                "set",
                "--window",
                "14d",
                "--force-discard",
                "true",
                "--sub-agent",
                "10m",
            ],
        );
        assert_eq!(set.code, exit::OK, "{}", set.stderr);
        assert_eq!(
            set.stdout,
            "window 14d\nforce-discard true\nsub-agent 10m\n\
             stored for this worker; the next sweep applies it\n"
        );

        let read_back = run(&mut client, &["retention", "get", "--json"]);
        assert_eq!(read_back.code, exit::OK, "{}", read_back.stderr);
        let envelope = json_envelope(&read_back);
        assert_eq!(envelope["verb"], "retention get");
        assert_eq!(envelope["data"]["window"], "14d");
        assert_eq!(envelope["data"]["force_discard_worktrees"], true);
        assert_eq!(envelope["data"]["sub_agent"], "10m");
        backend.shutdown().unwrap();
    }

    // A restart on the same state database keeps the stored policy without a
    // flag, exactly as the server flags promise.
    {
        let reopened = InProcessBackend::new_persistent(&database).unwrap();
        let mut client = InProcessClient::new(&reopened);
        let persisted = run(&mut client, &["retention", "get"]);
        assert_eq!(persisted.code, exit::OK, "{}", persisted.stderr);
        assert_eq!(
            persisted.stdout,
            "window 14d\nforce-discard true\nsub-agent 10m\n"
        );

        let set_json = run(
            &mut client,
            &["retention", "set", "--window", "off", "--json"],
        );
        assert_eq!(set_json.code, exit::OK, "{}", set_json.stderr);
        let envelope = json_envelope(&set_json);
        assert_eq!(envelope["verb"], "retention set");
        assert_eq!(envelope["data"]["window"], "off");
        assert_eq!(envelope["data"]["force_discard_worktrees"], true);
        assert_eq!(envelope["data"]["applies_from"], "next_sweep");

        let off = run(&mut client, &["retention", "get"]);
        assert_eq!(
            off.stdout,
            "window off\nforce-discard true\nsub-agent 10m\n"
        );
        reopened.shutdown().unwrap();
    }

    // The disabled window is durable too, and the other fields keep their
    // stored values because the update only named the window.
    {
        let reopened = InProcessBackend::new_persistent(&database).unwrap();
        let mut client = InProcessClient::new(&reopened);
        let persisted = run(&mut client, &["retention", "get"]);
        assert_eq!(persisted.code, exit::OK, "{}", persisted.stderr);
        assert_eq!(
            persisted.stdout,
            "window off\nforce-discard true\nsub-agent 10m\n"
        );
        reopened.shutdown().unwrap();
    }
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn retention_set_rejects_a_bad_duration_and_an_empty_update() {
    let fixture = fixture();
    let mut client = InProcessClient::new(&fixture.backend);

    let bad = run(&mut client, &["retention", "set", "--window", "later"]);
    assert_eq!(bad.code, exit::USAGE);
    assert_eq!(bad.stdout, "");
    for expected in ["--window", "30s", "14d", "off", "later"] {
        assert!(bad.stderr.contains(expected), "{}", bad.stderr);
    }

    let bad_sub_agent = run(&mut client, &["retention", "set", "--sub-agent", "2x"]);
    assert_eq!(bad_sub_agent.code, exit::USAGE);
    assert!(bad_sub_agent.stderr.contains("--sub-agent"));

    let bad_force = run(
        &mut client,
        &["retention", "set", "--force-discard", "sometimes"],
    );
    assert_eq!(bad_force.code, exit::USAGE);
    assert!(bad_force.stderr.contains("--force-discard"));

    let empty = run(&mut client, &["retention", "set"]);
    assert_eq!(empty.code, exit::USAGE);
    assert!(
        empty.stderr.contains("requires --window"),
        "{}",
        empty.stderr
    );

    let unknown = run(&mut client, &["retention", "show"]);
    assert_eq!(unknown.code, exit::USAGE);
    assert!(unknown.stderr.contains("get or set"), "{}", unknown.stderr);

    let no_sub_verb = run(&mut client, &["retention"]);
    assert_eq!(no_sub_verb.code, exit::USAGE);
    assert!(
        no_sub_verb.stderr.contains("requires 'get' or 'set'"),
        "{}",
        no_sub_verb.stderr
    );
}

#[test]
fn cache_prune_lists_sizes_and_states_and_removes_only_dead_caches() {
    let fixture = fixture();
    let workspace_id = fixture.workspace.id;
    let active = create_session(&fixture.control, workspace_id, "cache active");
    let archived = create_session(&fixture.control, workspace_id, "cache archived");
    let archive = fixture
        .control
        .request(RequestEnvelope::new(ClientRequest::Session(
            SessionRequest::ArchiveAgentSession {
                session_id: archived.id,
            },
        )));
    assert!(
        archive.result.is_ok(),
        "archive failed: {:?}",
        archive.result
    );

    let root = temporary_cache_root("prune");
    let vanished = AgentSessionId::new();
    write_cache(&root, &active.id.to_string(), 10);
    write_cache(&root, &archived.id.to_string(), 20);
    write_cache(&root, &vanished.to_string(), 30);
    // A name no session owns is listed, and is never removed.
    std::fs::create_dir_all(root.join("not-a-session")).unwrap();
    let root_argument = root.to_string_lossy().into_owned();
    let mut client = InProcessClient::new(&fixture.backend);

    // A dry run is the default: everything is listed, nothing is removed.
    let dry = run(
        &mut client,
        &["cache", "prune", "--cache-root", &root_argument],
    );
    assert_eq!(dry.code, exit::OK, "{}", dry.stderr);
    assert_eq!(
        dry.stdout,
        format!(
            "root {root_argument}\n\
             cache {vanished} missing 30 remove\n\
             cache {} archived 20 remove\n\
             cache {} idle 10 keep\n\
             cache not-a-session unrecognized 0 keep\n\
             total caches 4 bytes 60\n\
             reclaimable 2 bytes 50\n\
             dry-run; pass --yes to remove 2 caches\n",
            archived.id, active.id
        )
    );
    assert!(root.join(active.id.to_string()).is_dir());
    assert!(root.join(archived.id.to_string()).is_dir());
    assert!(root.join(vanished.to_string()).is_dir());
    assert!(root.join("not-a-session").is_dir());

    // `--yes` removes the archived and the vanished caches and nothing else.
    let pruned = run(
        &mut client,
        &["cache", "prune", "--cache-root", &root_argument, "--yes"],
    );
    assert_eq!(pruned.code, exit::OK, "{}", pruned.stderr);
    assert!(
        pruned.stdout.contains("removed 2 bytes 50\n"),
        "{}",
        pruned.stdout
    );
    assert!(!root.join(archived.id.to_string()).exists());
    assert!(!root.join(vanished.to_string()).exists());
    assert!(
        root.join(active.id.to_string())
            .join("debug/artifact")
            .is_file(),
        "a living session keeps its cache: {}",
        pruned.stdout
    );
    assert!(root.join("not-a-session").is_dir());

    // The JSON envelope reports the same listing and removal.
    write_cache(&root, &vanished.to_string(), 5);
    let json = run(
        &mut client,
        &[
            "cache",
            "prune",
            "--cache-root",
            &root_argument,
            "--yes",
            "--json",
        ],
    );
    assert_eq!(json.code, exit::OK, "{}", json.stderr);
    let envelope = json_envelope(&json);
    assert_eq!(envelope["verb"], "cache prune");
    assert_eq!(envelope["data"]["root"], root_argument.as_str());
    assert_eq!(envelope["data"]["dry_run"], false);
    assert_eq!(envelope["data"]["totals"]["caches"], 3);
    assert_eq!(envelope["data"]["totals"]["reclaimable"], 1);
    assert_eq!(envelope["data"]["removed_bytes"], 5);
    assert_eq!(
        envelope["data"]["removed"][0]["session_id"],
        vanished.to_string()
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cache_prune_of_an_absent_root_is_an_empty_listing() {
    let fixture = fixture();
    let root = temporary_cache_root("absent");
    let absent = root.join("never-created");
    let absent_argument = absent.to_string_lossy().into_owned();
    let mut client = InProcessClient::new(&fixture.backend);

    let listing = run(
        &mut client,
        &["cache", "prune", "--cache-root", &absent_argument],
    );
    assert_eq!(listing.code, exit::OK, "{}", listing.stderr);
    assert_eq!(
        listing.stdout,
        format!(
            "root {}\ntotal caches 0 bytes 0\nreclaimable 0 bytes 0\n\
             dry-run; pass --yes to remove 0 caches\n",
            absent.display()
        )
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cache_prune_rejects_an_unknown_sub_verb_a_stray_flag_and_a_remote_worker() {
    let fixture = fixture();
    let mut client = InProcessClient::new(&fixture.backend);

    let unknown = run(&mut client, &["cache", "sweep"]);
    assert_eq!(unknown.code, exit::USAGE);
    assert!(
        unknown.stderr.contains("unknown cache sub-verb 'sweep'"),
        "{}",
        unknown.stderr
    );

    let no_sub_verb = run(&mut client, &["cache"]);
    assert_eq!(no_sub_verb.code, exit::USAGE);
    assert!(
        no_sub_verb.stderr.contains("cache requires 'prune'"),
        "{}",
        no_sub_verb.stderr
    );

    // A flag of another verb is refused instead of being ignored.
    let stray = run(&mut client, &["cache", "prune", "--window", "14d"]);
    assert_eq!(stray.code, exit::USAGE);
    assert!(stray.stderr.contains("--window"), "{}", stray.stderr);

    // The caches of a remote worker are not at a path derived from its address.
    let remote = run(
        &mut client,
        &["cache", "prune", "--connect", "wss://worker.example/ws"],
    );
    assert_eq!(remote.code, exit::USAGE);
    assert!(remote.stderr.contains("--cache-root"), "{}", remote.stderr);
    assert_eq!(remote.stdout, "");
}

#[test]
fn cache_prune_keeps_a_cache_whose_session_the_worker_refuses_to_report() {
    let fixture = fixture();
    let workspace_id = fixture.workspace.id;
    let live = create_session(&fixture.control, workspace_id, "cache unreadable");
    let root = temporary_cache_root("unreadable");
    write_cache(&root, &live.id.to_string(), 7);
    let root_argument = root.to_string_lossy().into_owned();

    // A worker that answers a live session's metadata request with an
    // authorization failure, which is what a scoped token meets outside its
    // grants. Its cache must be listed as unreadable and kept, never removed as
    // a session that no longer exists.
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(move |request, response| {
            if matches!(
                request,
                ClientRequest::Session(SessionRequest::GetAgentSessionSnapshotMetadata {
                    session_id,
                    ..
                }) if *session_id == live.id
            ) {
                response.result = Err(loom_core::LoomError::new(
                    loom_core::ErrorCode::AuthorizationDenied,
                    format!("token is not authorized for session {}", live.id),
                    false,
                ));
            }
        });

    let listing = run(
        &mut client,
        &["cache", "prune", "--cache-root", &root_argument],
    );
    assert_eq!(listing.code, exit::OK, "{}", listing.stderr);
    assert_eq!(
        listing.stdout,
        format!(
            "root {root_argument}\n\
             cache {} unreadable 7 keep\n\
             total caches 1 bytes 7\n\
             reclaimable 0 bytes 0\n\
             dry-run; pass --yes to remove 0 caches\n",
            live.id
        )
    );

    let pruned = run(
        &mut client,
        &["cache", "prune", "--cache-root", &root_argument, "--yes"],
    );
    assert_eq!(pruned.code, exit::OK, "{}", pruned.stderr);
    assert!(
        pruned.stdout.contains("removed 0 bytes 0\n"),
        "{}",
        pruned.stdout
    );
    assert!(
        root.join(live.id.to_string())
            .join("debug/artifact")
            .is_file(),
        "an unreadable session keeps its cache: {}",
        pruned.stdout
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn providers_list_prints_credentials_without_secrets_and_set_key_stores_them() {
    let (fixture, directory) = persistent_fixture("providers");
    let database = directory.join("state.sqlite");
    fixture
        .backend
        .provider_registry()
        .register(loom_providers::ProviderConfig::openai("gpt-test"))
        .unwrap();
    fixture
        .backend
        .provider_registry()
        .register(loom_providers::ProviderConfig::deepseek("deepseek-test"))
        .unwrap();

    let openai_secret = "sk-openai-loom-cli-test-secret";
    let deepseek_secret = "sk-deepseek-loom-cli-test-secret";
    let compatible_secret = "sk-compatible-loom-cli-test-secret";
    let key_file = directory.join("deepseek.key");
    let compatible_file = directory.join("compatible.key");
    std::fs::write(&key_file, format!("{deepseek_secret}\n")).unwrap();
    std::fs::write(&compatible_file, compatible_secret).unwrap();
    // SAFETY: this variable is named only by this test, and the value is a fixture.
    unsafe { std::env::set_var("LOOM_CLI_PROVIDER_KEY_TEST", openai_secret) };

    let mut client = InProcessClient::new(&fixture.backend);
    let listed = run(&mut client, &["providers", "list"]);
    assert_eq!(listed.code, exit::OK, "{}", listed.stderr);
    assert_eq!(listed.stderr, "");
    for secret in [openai_secret, deepseek_secret, compatible_secret] {
        assert!(!listed.stdout.contains(secret), "{}", listed.stdout);
    }
    for line in [
        "id=deepseek kind=deepseek credential=false api-key-configurable=true\n",
        "id=deterministic kind=deterministic credential=false api-key-configurable=false\n",
        "id=ollama kind=ollama credential=false api-key-configurable=false\n",
        "id=openai kind=open_ai credential=false api-key-configurable=true\n",
        "id=openai-compatible kind=open_ai_compatible credential=false api-key-configurable=true\n",
    ] {
        assert!(
            listed.stdout.contains(line),
            "{}\nmissing {line}",
            listed.stdout
        );
    }

    let set_openai = run(
        &mut client,
        &[
            "providers",
            "set-key",
            "--provider",
            "openai",
            "--from-env",
            "LOOM_CLI_PROVIDER_KEY_TEST",
        ],
    );
    assert_eq!(set_openai.code, exit::OK, "{}", set_openai.stderr);
    assert_eq!(set_openai.stdout, "provider openai credential set\n");
    assert!(!set_openai.stdout.contains(openai_secret));
    assert!(!set_openai.stderr.contains(openai_secret));

    let set_deepseek = run(
        &mut client,
        &[
            "providers",
            "set-key",
            "--provider",
            "deepseek",
            "--key-file",
            key_file.to_str().unwrap(),
        ],
    );
    assert_eq!(set_deepseek.code, exit::OK, "{}", set_deepseek.stderr);
    assert_eq!(set_deepseek.stdout, "provider deepseek credential set\n");
    assert!(!set_deepseek.stdout.contains(deepseek_secret));
    assert!(!set_deepseek.stderr.contains(deepseek_secret));

    let set_compatible = run(
        &mut client,
        &[
            "providers",
            "set-key",
            "--provider",
            "openai-compatible",
            "--key-file",
            compatible_file.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(set_compatible.code, exit::OK, "{}", set_compatible.stderr);
    let envelope = json_envelope(&set_compatible);
    assert_eq!(envelope["verb"], "providers set-key");
    assert_eq!(envelope["data"]["provider"], "openai-compatible");
    assert_eq!(envelope["data"]["has_credential"], true);
    assert!(envelope["data"].get("api_key").is_none());
    assert!(!set_compatible.stdout.contains(compatible_secret));

    let after = run(&mut client, &["providers", "list", "--json"]);
    assert_eq!(after.code, exit::OK, "{}", after.stderr);
    let envelope = json_envelope(&after);
    assert_eq!(envelope["verb"], "providers list");
    let providers = envelope["data"]["providers"].as_array().unwrap();
    for (id, expected) in [
        ("openai", true),
        ("deepseek", true),
        ("openai-compatible", true),
        ("deterministic", false),
        ("ollama", false),
    ] {
        let provider = providers
            .iter()
            .find(|provider| provider["id"] == id)
            .unwrap_or_else(|| panic!("missing {id}"));
        assert_eq!(provider["has_credential"], expected, "{provider}");
        assert!(provider.get("credential_id").is_none(), "{provider}");
        assert!(provider.get("api_key").is_none(), "{provider}");
    }
    for secret in [openai_secret, deepseek_secret, compatible_secret] {
        assert!(!after.stdout.contains(secret));
    }

    let refused = run(
        &mut client,
        &[
            "providers",
            "set-key",
            "--provider",
            "deterministic",
            "--from-env",
            "LOOM_CLI_PROVIDER_KEY_TEST",
        ],
    );
    assert_eq!(refused.code, exit::INTERNAL, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("API keys can only be configured"),
        "{}",
        refused.stderr
    );
    assert!(!refused.stderr.contains(openai_secret));

    let missing = run(
        &mut client,
        &[
            "providers",
            "set-key",
            "--provider",
            "no-such-provider",
            "--key-file",
            key_file.to_str().unwrap(),
        ],
    );
    assert_eq!(missing.code, exit::GONE, "{}", missing.stderr);
    assert!(!missing.stderr.contains(deepseek_secret));

    drop(client);
    fixture.backend.shutdown().unwrap();
    drop(fixture);

    let credential_bytes = std::fs::read(database.with_extension("credentials.json")).unwrap();
    let database_bytes = std::fs::read(&database).unwrap();
    for secret in [openai_secret, deepseek_secret, compatible_secret] {
        let needle = secret.as_bytes();
        assert!(
            credential_bytes
                .windows(needle.len())
                .any(|window| window == needle),
            "{secret} was not stored in the worker credential file"
        );
        assert!(
            !database_bytes
                .windows(needle.len())
                .any(|window| window == needle),
            "{secret} was written into the state database"
        );
    }

    let reopened = InProcessBackend::new_persistent(&database).unwrap();
    let mut client = InProcessClient::new(&reopened);
    let persisted = run(&mut client, &["providers", "list"]);
    assert_eq!(persisted.code, exit::OK, "{}", persisted.stderr);
    assert!(
        persisted
            .stdout
            .contains("id=openai kind=open_ai credential=true api-key-configurable=true\n")
    );
    assert!(
        persisted
            .stdout
            .contains("id=deepseek kind=deepseek credential=true api-key-configurable=true\n")
    );
    assert!(persisted.stdout.contains(
        "id=openai-compatible kind=open_ai_compatible credential=true \
         api-key-configurable=true\n"
    ));
    for secret in [openai_secret, deepseek_secret, compatible_secret] {
        assert!(!persisted.stdout.contains(secret));
    }
    reopened.shutdown().unwrap();
    // SAFETY: this variable is named only by this test.
    unsafe { std::env::remove_var("LOOM_CLI_PROVIDER_KEY_TEST") };
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn providers_add_parses_and_sends_an_openai_compatible_registration() {
    let add = invocation(&[
        "providers",
        "add",
        "--id",
        "opencode-go",
        "--kind",
        "openai-compatible",
        "--endpoint",
        "https://opencode.ai/inference/go/openai/v1/chat/completions",
        "--model",
        "qwen3.8-flash",
        "--model",
        "glm-5.3-flash",
        "--default-model",
        "glm-5.3-flash",
    ]);
    let Verb::ProvidersAdd(args) = add.verb else {
        panic!("providers add parses as providers add");
    };
    assert_eq!(args.provider, "opencode-go");
    assert_eq!(args.models, ["qwen3.8-flash", "glm-5.3-flash"]);
    // The default model is stored first, so it is the one `run` derives.
    assert_eq!(args.ordered_models(), ["glm-5.3-flash", "qwen3.8-flash"]);

    // An underscore spelling of the kind is the same kind.
    assert!(matches!(
        invocation(&[
            "providers",
            "add",
            "--id",
            "opencode-go",
            "--kind",
            "openai_compatible",
            "--endpoint",
            "https://opencode.ai/inference/go/openai/v1/chat/completions",
            "--model",
            "qwen3.8-flash",
        ])
        .verb,
        Verb::ProvidersAdd(_)
    ));

    assert!(matches!(
        invocation(&["providers", "remove", "--id", "opencode-go"]).verb,
        Verb::ProvidersRemove { provider } if provider == "opencode-go"
    ));
    assert!(matches!(
        invocation(&["providers", "discover", "--provider", "opencode-go"]).verb,
        Verb::ProvidersDiscover { provider } if provider == "opencode-go"
    ));

    assert!(parse_error(&["providers", "add", "--id", "x"]).contains("requires --kind"));
    assert!(
        parse_error(&[
            "providers",
            "add",
            "--id",
            "x",
            "--kind",
            "deepseek",
            "--endpoint",
            "https://example.test/v1/chat/completions",
            "--model",
            "m",
        ])
        .contains("supports --kind openai-compatible")
    );
    assert!(
        parse_error(&[
            "providers",
            "add",
            "--id",
            "x",
            "--kind",
            "openai-compatible",
            "--endpoint",
            "opencode.ai/inference",
            "--model",
            "m",
        ])
        .contains("must be an http:// or https:// URL")
    );
    assert!(
        parse_error(&[
            "providers",
            "add",
            "--id",
            "x",
            "--kind",
            "openai-compatible",
            "--endpoint",
            "https://example.test/v1/chat/completions",
        ])
        .contains("at least one --model")
    );
    assert!(
        parse_error(&[
            "providers",
            "add",
            "--id",
            "x",
            "--kind",
            "openai-compatible",
            "--endpoint",
            "https://example.test/v1/chat/completions",
            "--model",
            "m",
            "--default-model",
            "other",
        ])
        .contains("is not one of the --model ids")
    );
    assert!(parse_error(&["providers", "remove"]).contains("requires --id"));
    assert!(parse_error(&["providers", "discover"]).contains("requires --provider"));
    assert!(parse_error(&["providers", "add", "--key", "sk-secret"]).contains("--from-env"));
    assert!(parse_error(&["providers", "nope"]).contains("list, add, remove, discover"));
}

#[test]
fn providers_add_registers_models_in_order_and_remove_drops_the_provider() {
    let fixture = fixture();
    let endpoint = "https://opencode.ai/inference/go/openai/v1/chat/completions";
    let mut client = InProcessClient::new(&fixture.backend);
    let registration = run(
        &mut client,
        &[
            "providers",
            "add",
            "--id",
            "opencode-go",
            "--kind",
            "openai-compatible",
            "--endpoint",
            endpoint,
            "--model",
            "qwen3.8-flash",
            "--model",
            "glm-5.3-flash",
            "--default-model",
            "glm-5.3-flash",
        ],
    );
    assert_eq!(registration.code, exit::OK, "{}", registration.stderr);
    assert_eq!(
        registration.stdout,
        "provider opencode-go kind=openai-compatible\n\
         model=glm-5.3-flash default=true\n\
         model=qwen3.8-flash default=false\n"
    );
    let provider = fixture
        .backend
        .provider_registry()
        .list_providers()
        .unwrap()
        .into_iter()
        .find(|provider| provider.id.as_str() == "opencode-go")
        .expect("the added provider is listed");
    assert_eq!(provider.credential_id, None);
    assert!(provider.api_key_configurable);
    assert_eq!(
        provider
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        ["glm-5.3-flash", "qwen3.8-flash"]
    );

    // The key is stored through the request every other API-key provider uses.
    let key_file = temporary_path("opencode-key");
    std::fs::write(&key_file, "opencode-secret\n").unwrap();
    let keyed = run(
        &mut client,
        &[
            "providers",
            "set-key",
            "--provider",
            "opencode-go",
            "--key-file",
            key_file.to_str().unwrap(),
        ],
    );
    assert_eq!(keyed.code, exit::OK, "{}", keyed.stderr);
    let listed = run(&mut client, &["providers", "list"]);
    assert!(
        listed.stdout.contains(
            "id=opencode-go kind=open_ai_compatible credential=true api-key-configurable=true\n"
        ),
        "{}",
        listed.stdout
    );
    assert!(!listed.stdout.contains("opencode-secret"));

    // `models list` marks the stored default, not the alphabetically first one.
    let models = run(
        &mut client,
        &["models", "list", "--provider", "opencode-go"],
    );
    assert_eq!(
        models.stdout,
        "provider=opencode-go model=glm-5.3-flash default=true\n\
         provider=opencode-go model=qwen3.8-flash default=false\n"
    );
    // `run` without --model derives the model this list marks, so the stored
    // default is what a plain `run` starts.
    let models_json = json_envelope(&run(
        &mut client,
        &["models", "list", "--provider", "opencode-go", "--json"],
    ));
    let marked = models_json["data"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["default"] == true)
        .expect("one model is marked as the default");
    assert_eq!(marked["id"], "glm-5.3-flash");

    let removed = run(&mut client, &["providers", "remove", "--id", "opencode-go"]);
    assert_eq!(removed.code, exit::OK, "{}", removed.stderr);
    assert_eq!(removed.stdout, "provider opencode-go removed\n");
    assert!(
        fixture
            .backend
            .provider_registry()
            .list_providers()
            .unwrap()
            .iter()
            .all(|provider| provider.id.as_str() != "opencode-go")
    );
    // A built-in provider is refused by the worker, and the client reports it.
    let refused = run(&mut client, &["providers", "remove", "--id", "ollama"]);
    assert_eq!(refused.code, exit::INTERNAL, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("cannot be removed"),
        "{}",
        refused.stderr
    );
    let _ = std::fs::remove_file(key_file);
}

#[test]
fn providers_set_key_rejects_a_blank_key_before_sending_it() {
    let fixture = fixture();
    let saw_key = Rc::new(Cell::new(false));
    let flag = Rc::clone(&saw_key);
    let mut client = Wrapped::new(InProcessClient::new(&fixture.backend)).before(move |envelope| {
        if matches!(
            &envelope.request,
            ClientRequest::Provider(loom_protocol::ProviderRequest::ConfigureApiKeyProvider { .. })
        ) {
            flag.set(true);
        }
    });
    let blank = temporary_path("blank-key");
    std::fs::write(&blank, " \n").unwrap();
    let empty = run(
        &mut client,
        &[
            "providers",
            "set-key",
            "--provider",
            "openai-compatible",
            "--key-file",
            blank.to_str().unwrap(),
        ],
    );
    assert_eq!(empty.code, exit::USAGE, "{}", empty.stderr);
    assert_eq!(empty.stdout, "");
    assert!(
        empty.stderr.contains("must not be empty"),
        "{}",
        empty.stderr
    );
    assert!(!saw_key.get());

    let unset = run(
        &mut client,
        &[
            "providers",
            "set-key",
            "--provider",
            "openai-compatible",
            "--from-env",
            "LOOM_CLI_PROVIDER_KEY_UNSET",
        ],
    );
    assert_eq!(unset.code, exit::USAGE, "{}", unset.stderr);
    assert!(unset.stderr.contains("is not set"), "{}", unset.stderr);
    assert!(!saw_key.get());
    let _ = std::fs::remove_file(blank);
}

#[test]
fn models_list_marks_one_default_per_provider_and_filters_by_provider() {
    let fixture = fixture();
    fixture
        .backend
        .provider_registry()
        .register(loom_providers::ProviderConfig::openai("gpt-test"))
        .unwrap();
    fixture
        .backend
        .provider_registry()
        .register(loom_providers::ProviderConfig::deepseek("deepseek-test"))
        .unwrap();
    // The declared DeepSeek default, added beside the test model so the
    // declared-default rule and the fallback rule can both be read from one run.
    fixture
        .backend
        .provider_registry()
        .add_model(
            &ProviderId::new("deepseek"),
            ModelDescriptor {
                id: ModelId::new("deepseek-flash"),
                provider: ProviderId::new("deepseek"),
                display_name: "DeepSeek Flash".to_owned(),
                context_window: Some(1_000_000),
                max_input_tokens: None,
                max_output_tokens: Some(8_192),
                capabilities: ModelCapabilities {
                    streaming: true,
                    tool_calling: true,
                    vision: false,
                    json_mode: true,
                },
            },
        )
        .unwrap();
    let mut client = InProcessClient::new(&fixture.backend);

    let listed = run(&mut client, &["models", "list"]);
    assert_eq!(listed.code, exit::OK, "{}", listed.stderr);
    assert_eq!(listed.stderr, "");
    assert_eq!(
        listed.stdout,
        [
            "provider=deepseek model=deepseek-flash default=true\n",
            "provider=deepseek model=deepseek-test default=false\n",
            "provider=deterministic model=deterministic/demo default=true\n",
            "provider=ollama model=llama3.2 default=true\n",
            "provider=openai model=gpt-test default=true\n",
            "provider=openai-compatible model=openai-compatible/demo default=true\n",
        ]
        .concat(),
        "sorted by provider id, then by model id"
    );

    // Exactly one model of every provider is the default.
    let mut defaults: std::collections::BTreeMap<&str, u32> = std::collections::BTreeMap::new();
    for line in listed.stdout.lines() {
        let mut provider = None;
        let mut default = None;
        for field in line.split(' ') {
            if let Some(value) = field.strip_prefix("provider=") {
                provider = Some(value);
            }
            if let Some(value) = field.strip_prefix("default=") {
                default = Some(value);
            }
        }
        if default == Some("true") {
            *defaults
                .entry(provider.expect("a provider field"))
                .or_default() += 1;
        }
    }
    assert_eq!(defaults.len(), 5, "{defaults:?}");
    for (provider, count) in &defaults {
        assert_eq!(*count, 1, "{provider} marks {count} defaults");
    }

    let filtered = run(&mut client, &["models", "list", "--provider", "deepseek"]);
    assert_eq!(filtered.code, exit::OK, "{}", filtered.stderr);
    assert_eq!(
        filtered.stdout,
        "provider=deepseek model=deepseek-flash default=true\n\
         provider=deepseek model=deepseek-test default=false\n"
    );

    let envelope = json_envelope(&run(&mut client, &["models", "list", "--json"]));
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["verb"], "models list");
    assert_eq!(envelope["data"]["provider"], serde_json::Value::Null);
    let models = envelope["data"]["models"].as_array().unwrap();
    assert_eq!(models.len(), 6);
    fn row<'a>(models: &'a [serde_json::Value], provider: &str, id: &str) -> &'a serde_json::Value {
        models
            .iter()
            .find(|model| model["provider"] == provider && model["id"] == id)
            .unwrap_or_else(|| panic!("missing {provider}/{id}"))
    }
    let flash = row(models, "deepseek", "deepseek-flash");
    assert_eq!(flash["default"], true);
    assert_eq!(flash["display_name"], "DeepSeek Flash");
    assert_eq!(flash["context_window"], 1_000_000);
    assert_eq!(flash["max_output_tokens"], 8_192);
    assert_eq!(
        row(models, "deepseek", "deepseek-test")["default"],
        false,
        "the declared default wins over the fallback"
    );
    // The declared OpenAI default is absent here, so the only model is marked.
    let openai = row(models, "openai", "gpt-test");
    assert_eq!(openai["default"], true);
    assert_eq!(openai["context_window"], serde_json::Value::Null);
    assert_eq!(openai["max_output_tokens"], serde_json::Value::Null);
    // A model catalog carries no credential, secret, or opaque reference.
    for model in models {
        for field in ["credential", "credential_id", "api_key", "has_credential"] {
            assert!(model.get(field).is_none(), "{model}");
        }
    }

    // A provider the worker does not have is an empty list, not an error.
    for json in [false, true] {
        let arguments: Vec<&str> = if json {
            vec!["models", "list", "--provider", "no-such-provider", "--json"]
        } else {
            vec!["models", "list", "--provider", "no-such-provider"]
        };
        let unknown = run(&mut client, &arguments);
        assert_eq!(unknown.code, exit::OK, "{}", unknown.stderr);
        if json {
            let envelope = json_envelope(&unknown);
            assert_eq!(envelope["data"]["provider"], "no-such-provider");
            assert_eq!(envelope["data"]["models"], serde_json::json!([]));
        } else {
            assert_eq!(unknown.stdout, "");
        }
    }
}

fn archive_session(connection: &InProcessConnection, session_id: AgentSessionId) {
    let archived = connection.request(RequestEnvelope::new(ClientRequest::Session(
        SessionRequest::ArchiveAgentSession { session_id },
    )));
    assert!(matches!(
        archived.result,
        Ok(ServerResponse::Session(
            SessionResponse::AgentSessionArchived(_)
        ))
    ));
}

fn fake_project(
    root: AgentSessionId,
    agents: &[AgentSessionId],
    worktrees: Vec<ProjectWorktreeRecord>,
) -> ProjectSnapshot {
    ProjectSnapshot {
        project_id: ProjectId::from_uuid(*root.as_uuid()),
        root_session_id: root,
        parent_project_id: None,
        agents: agents
            .iter()
            .map(|session_id| ProjectAgentRecord {
                session_id: *session_id,
                project_id: ProjectId::from_uuid(*root.as_uuid()),
                parent_session_id: (*session_id != root).then_some(root),
                depth: if *session_id == root { 1 } else { 2 },
                state: AgentSessionState::Archived,
                task_summary: None,
                output_cursor: EventSequence::default(),
                updated_at: Timestamp::now(),
            })
            .collect(),
        tasks: Vec::new(),
        worktrees,
    }
}

fn fake_task(
    project_id: ProjectId,
    requester: AgentSessionId,
    target: AgentSessionId,
    name: &str,
) -> DelegatedTaskRecord {
    DelegatedTaskRecord {
        task_id: TaskId::new(),
        project_id,
        requester_session_id: requester,
        target_session_id: target,
        child_name: name.to_owned(),
        intent: "review the change".to_owned(),
        model_id: "deterministic/demo".to_owned(),
        thinking: None,
        context_references: Vec::new(),
        dependencies: Vec::new(),
        code_change: true,
        permissions: ProjectAgentPermissions::default(),
        status: DelegatedTaskStatus::Running,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    }
}

fn fake_worktree(
    parent: AgentSessionId,
    child: AgentSessionId,
    name: &str,
    path: &str,
) -> ProjectWorktreeRecord {
    ProjectWorktreeRecord {
        project_id: ProjectId::from_uuid(*parent.as_uuid()),
        task_id: TaskId::new(),
        parent_session_id: parent,
        child_session_id: child,
        parent_repository_id: RepositoryId::new(),
        child_repository_id: RepositoryId::new(),
        relative_path: path.to_owned(),
        worktree_name: name.to_owned(),
        branch_name: "loom/test".to_owned(),
        base_revision: "0".repeat(40),
        base_refresh: None,
        result_revision: None,
        integrated_revision: None,
        landed_by: None,
        landed_evidence: None,
        scope: None,
        scope_override: None,
        rebase: None,
        integration: None,
        status: ProjectWorktreeStatus::Ready,
        conflict_paths: Vec::new(),
        error: None,
        cleanup_disposition: None,
        created_at: Timestamp::now(),
        updated_at: Timestamp::now(),
    }
}

fn with_project_snapshot(
    client: Wrapped<InProcessClient>,
    target: AgentSessionId,
    project: ProjectSnapshot,
) -> Wrapped<InProcessClient> {
    client.after(move |request, response| {
        if matches!(
            request,
            ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession { session_id })
                if *session_id == target
        ) {
            response.result = Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshot(
                project.clone(),
            )));
        }
    })
}

#[test]
fn status_tree_projects_agents_tasks_worktrees_and_decisions() {
    let fixture = fixture();
    let root = fixture.session.id;
    let child = create_session(&fixture.control, fixture.workspace.id, "project child").id;
    pin_default_policy(&fixture.control, child);
    let run_id = start_run(&fixture.control, child);
    let projection = await_run_state(&fixture.control, child, AgentRunState::AwaitingApproval);
    let approval = projection
        .active_run
        .as_ref()
        .and_then(|active| active.pending_approval.as_ref())
        .expect("a pending approval");
    let (call, tool_name) = (approval.id, approval.name.clone());

    let mut project = fake_project(root, &[root, child], Vec::new());
    project.parent_project_id = Some(ProjectId::new());
    project.agents[0].state = AgentSessionState::Idle;
    project.agents[1].state = AgentSessionState::AwaitingApproval;
    project.agents[1].task_summary = Some("wire the status tree".to_owned());
    project.tasks = vec![fake_task(project.project_id, root, child, "reviewer")];
    let task_id = project.tasks[0].task_id;
    let mut worktree = fake_worktree(root, child, "wt-1", "project-worktrees/child");
    worktree.status = ProjectWorktreeStatus::Conflict;
    worktree.result_revision = Some("1".repeat(40));
    worktree.integrated_revision = Some("2".repeat(40));
    worktree.conflict_paths = vec!["src/main.rs".to_owned()];
    project.worktrees = vec![worktree];
    let project_id = project.project_id;
    let parent_project_id = project.parent_project_id.expect("a parent project");
    let (base_revision, worktree_task_id, result_revision, integrated_revision) = (
        project.worktrees[0].base_revision.clone(),
        project.worktrees[0].task_id,
        "1".repeat(40),
        "2".repeat(40),
    );

    let mut client = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        child,
        project,
    );
    let child_text = child.to_string();
    let tree = run(&mut client, &["status", "--session", &child_text, "--tree"]);
    assert_eq!(tree.code, exit::OK, "{}", tree.stderr);
    let expected = [
        format!("session {child} awaiting_approval project child"),
        format!("run {run_id} awaiting_approval"),
        format!("project {project_id} blocked"),
        format!("parent {parent_project_id}"),
        format!("root {root}"),
        format!("agent {root} 1 idle done -"),
        format!("agent {child} 2 awaiting_approval blocked wire the status tree"),
        format!("task {task_id} running reviewer"),
        format!(
            "worktree wt-1 project-worktrees/child conflict {worktree_task_id} {base_revision} \
             {result_revision} {integrated_revision}"
        ),
        "conflict wt-1 src/main.rs".to_owned(),
        format!("decision approval {child} {run_id} {call} {tool_name}"),
    ]
    .join("\n");
    assert_eq!(tree.stdout, format!("{expected}\n"));

    let json = run(
        &mut client,
        &["status", "--session", &child_text, "--tree", "--json"],
    );
    assert_eq!(json.code, exit::OK, "{}", json.stderr);
    let envelope = json_envelope(&json);
    let project = &envelope["data"]["project"];
    assert_eq!(project["id"], project_id.to_string().as_str());
    assert_eq!(project["root_session_id"], root.to_string().as_str());
    assert_eq!(
        project["parent_project_id"],
        parent_project_id.to_string().as_str()
    );
    assert_eq!(project["verdict"], "blocked");
    assert_eq!(
        project["counts"],
        serde_json::json!({"agents": 2, "tasks": 1, "worktrees": 1, "decisions": 1})
    );
    assert_eq!(project["agents"][0]["verdict"], "done");
    assert_eq!(project["agents"][1]["verdict"], "blocked");
    assert_eq!(project["agents"][1]["state"], "awaiting_approval");
    assert_eq!(project["agents"][1]["task_summary"], "wire the status tree");
    assert_eq!(project["tasks"][0]["task_id"], task_id.to_string().as_str());
    assert_eq!(project["tasks"][0]["status"], "running");
    assert_eq!(project["tasks"][0]["child_name"], "reviewer");
    assert_eq!(project["worktrees"][0]["worktree_name"], "wt-1");
    assert_eq!(project["worktrees"][0]["status"], "conflict");
    assert_eq!(
        project["worktrees"][0]["relative_path"],
        "project-worktrees/child"
    );
    assert_eq!(
        project["worktrees"][0]["base_revision"],
        base_revision.as_str()
    );
    assert_eq!(
        project["worktrees"][0]["result_revision"],
        result_revision.as_str()
    );
    assert_eq!(
        project["worktrees"][0]["integrated_revision"],
        integrated_revision.as_str()
    );
    assert_eq!(
        project["worktrees"][0]["conflict_paths"],
        serde_json::json!(["src/main.rs"])
    );
    assert_eq!(project["decisions"][0]["session_id"], child_text.as_str());
    assert_eq!(
        project["decisions"][0]["run_id"],
        run_id.to_string().as_str()
    );
    assert_eq!(project["decisions"][0]["run_state"], "awaiting_approval");
    assert_eq!(project["decisions"][0]["kind"], "approval");
    assert_eq!(
        project["decisions"][0]["tool_call_id"],
        call.to_string().as_str()
    );
    assert_eq!(project["decisions"][0]["tool_name"], tool_name.as_str());
    assert_eq!(envelope["data"]["verdict"], "blocked");
    assert_eq!(
        envelope["data"]["declaration"],
        format!("blocked: awaiting_approval {run_id}")
    );
    assert_eq!(envelope["data"]["run"]["id"], run_id.to_string().as_str());
    assert_eq!(
        envelope["data"]["pending_tool_call"],
        call.to_string().as_str()
    );
}

#[test]
fn status_tree_reports_a_question_decision() {
    let fixture = fixture();
    let root = fixture.session.id;
    let child = create_session(&fixture.control, fixture.workspace.id, "question child").id;
    pin_default_policy(&fixture.control, child);
    start_run(&fixture.control, child);
    let mut projection = await_run_state(&fixture.control, child, AgentRunState::AwaitingApproval);
    // A question blocks a run the same way an approval does, so the real
    // projection carries the other blocked shape with one rewrite instead of
    // provoking a provider question.
    let active = projection.active_run.as_mut().expect("a run");
    active.pending_approval = None;
    active.pending_input = Some("which branch should I use?".to_owned());
    active.run.state = AgentRunState::NeedsInput;
    projection.session.state = AgentSessionState::NeedsInput;
    let child_run = projection.active_run.as_ref().expect("a run").run.id;

    let mut blocked_project = fake_project(root, &[root, child], Vec::new());
    blocked_project.agents[0].state = AgentSessionState::Idle;
    blocked_project.agents[1].state = AgentSessionState::NeedsInput;
    // A snapshot that does not list the requested session still reports its own
    // decision, which is the second half of this test.
    let mut unlisted_project = fake_project(root, &[root], Vec::new());
    unlisted_project.agents[0].state = AgentSessionState::Idle;
    let doctored = projection.clone();
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(move |request, response| {
            match request {
                ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession {
                    session_id,
                }) if *session_id == root => {
                    response.result = Ok(ServerResponse::Project(
                        ProjectResponse::ProjectSnapshot(blocked_project.clone()),
                    ));
                }
                ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession {
                    session_id,
                }) if *session_id == child => {
                    response.result = Ok(ServerResponse::Project(
                        ProjectResponse::ProjectSnapshot(unlisted_project.clone()),
                    ));
                }
                ClientRequest::Session(SessionRequest::GetAgentSessionSnapshotMetadata {
                    session_id,
                    ..
                }) if *session_id == child => {
                    response.result = Ok(ServerResponse::Session(
                        SessionResponse::AgentSessionSnapshot(Box::new(doctored.clone())),
                    ));
                }
                _ => {}
            }
        });

    // The requested root has no run, so the decision of the child it does not
    // own comes from the one extra metadata read.
    let root_text = root.to_string();
    let tree = run(&mut client, &["status", "--session", &root_text, "--tree"]);
    assert_eq!(tree.code, exit::OK, "{}", tree.stderr);
    let expected = [
        format!("session {root} idle {}", fixture.session.name),
        format!("project {root} blocked"),
        format!("root {root}"),
        format!("agent {root} 1 idle done -"),
        format!("agent {child} 2 needs_input blocked -"),
        format!("decision question {child} {child_run} which branch should I use?"),
    ]
    .join("\n");
    assert_eq!(tree.stdout, format!("{expected}\n"));
    let json = run(
        &mut client,
        &["status", "--session", &root_text, "--tree", "--json"],
    );
    assert_eq!(json.code, exit::OK, "{}", json.stderr);
    let envelope = json_envelope(&json);
    let decisions = &envelope["data"]["project"]["decisions"];
    assert_eq!(envelope["data"]["project"]["verdict"], "blocked");
    assert_eq!(decisions[0]["kind"], "question");
    assert_eq!(decisions[0]["session_id"], child.to_string().as_str());
    assert_eq!(decisions[0]["run_id"], child_run.to_string().as_str());
    assert_eq!(decisions[0]["run_state"], "needs_input");
    assert_eq!(decisions[0]["question"], "which branch should I use?");

    // A snapshot that does not list the requested session reports its own
    // decision after the listed agents.
    let child_text = child.to_string();
    let tree = run(&mut client, &["status", "--session", &child_text, "--tree"]);
    assert_eq!(tree.code, exit::OK, "{}", tree.stderr);
    let expected = [
        format!("session {child} needs_input question child"),
        format!("run {child_run} needs_input"),
        format!("project {root} done"),
        format!("root {root}"),
        format!("agent {root} 1 idle done -"),
        format!("decision question {child} {child_run} which branch should I use?"),
    ]
    .join("\n");
    assert_eq!(tree.stdout, format!("{expected}\n"));
    let json = run(
        &mut client,
        &["status", "--session", &child_text, "--tree", "--json"],
    );
    let envelope = json_envelope(&json);
    let decisions = &envelope["data"]["project"]["decisions"];
    assert_eq!(decisions.as_array().unwrap().len(), 1);
    assert_eq!(decisions[0]["session_id"], child_text.as_str());
    assert_eq!(decisions[0]["kind"], "question");
}

#[test]
fn status_tree_prints_dashes_for_an_unintegrated_worktree() {
    let fixture = fixture();
    let root = fixture.session.id;
    let child = create_session(&fixture.control, fixture.workspace.id, "fresh child").id;
    let mut project = fake_project(root, &[root], Vec::new());
    project.agents[0].state = AgentSessionState::Idle;
    project.worktrees = vec![fake_worktree(
        root,
        child,
        "wt-2",
        "project-worktrees/fresh",
    )];
    let base_revision = project.worktrees[0].base_revision.clone();
    let task_id = project.worktrees[0].task_id;

    // A worktree with no result or integrated revision prints a dash for each,
    // and an empty conflict list prints no conflict line.
    let mut client = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        root,
        project,
    );
    let root_text = root.to_string();
    let tree = run(&mut client, &["status", "--session", &root_text, "--tree"]);
    assert_eq!(tree.code, exit::OK, "{}", tree.stderr);
    let expected = [
        format!("session {root} idle {}", fixture.session.name),
        format!("project {root} done"),
        format!("root {root}"),
        format!("agent {root} 1 idle done -"),
        format!("worktree wt-2 project-worktrees/fresh ready {task_id} {base_revision} - -"),
    ]
    .join("\n");
    assert_eq!(tree.stdout, format!("{expected}\n"));

    let json = run(
        &mut client,
        &["status", "--session", &root_text, "--tree", "--json"],
    );
    assert_eq!(json.code, exit::OK, "{}", json.stderr);
    let envelope = json_envelope(&json);
    let worktree = &envelope["data"]["project"]["worktrees"][0];
    assert_eq!(worktree["result_revision"], serde_json::Value::Null);
    assert_eq!(worktree["integrated_revision"], serde_json::Value::Null);
    assert_eq!(worktree["conflict_paths"], serde_json::json!([]));
}

#[test]
fn status_tree_and_project_worktrees_print_one_worktree_line() {
    let fixture = fixture();
    let root = fixture.session.id;
    let mut worktree = fake_worktree(
        root,
        AgentSessionId::new(),
        "wt-1",
        "project-worktrees/child",
    );
    worktree.result_revision = Some("1".repeat(40));
    let (task_id, base_revision, result_revision) = (
        worktree.task_id,
        worktree.base_revision.clone(),
        worktree.result_revision.clone().expect("a result revision"),
    );

    // Both verbs project one record, so both print the same `worktree` line.
    let expected = format!(
        "worktree wt-1 project-worktrees/child ready {task_id} {base_revision} {result_revision} -"
    );
    let project = fake_project(root, &[root], vec![worktree]);
    let mut client = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        root,
        project,
    );
    let root_text = root.to_string();
    let tree = run(&mut client, &["status", "--session", &root_text, "--tree"]);
    assert_eq!(tree.code, exit::OK, "{}", tree.stderr);
    let listed = run(&mut client, &["project", "worktrees", &root_text]);
    assert_eq!(listed.code, exit::OK, "{}", listed.stderr);

    let worktree_lines = |stdout: &str| {
        stdout
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(worktree_lines(&tree.stdout), vec![expected]);
    assert_eq!(
        worktree_lines(&listed.stdout),
        worktree_lines(&tree.stdout),
        "status --tree and project worktrees print the one worktree line"
    );
}

#[test]
fn status_tree_fails_when_the_project_read_fails() {
    let fixture = fixture();
    let session_text = fixture.session.id.to_string();
    let mut client = Wrapped::new(InProcessClient::new(&fixture.backend)).fail_on(|request| {
        matches!(request, ClientRequest::Project(_)).then(|| {
            loom_core::LoomError::new(
                loom_core::ErrorCode::Internal,
                "the connection dropped",
                true,
            )
        })
    });

    // The verb reports the failed read as its own failure and prints nothing,
    // because no line is written before the request it reports succeeded.
    let tree = run(
        &mut client,
        &["status", "--session", &session_text, "--tree"],
    );
    assert_eq!(tree.code, exit::UNREACHABLE, "{}", tree.stderr);
    assert_eq!(tree.stdout, "");
    assert!(
        tree.stderr.contains("connection dropped"),
        "{}",
        tree.stderr
    );
}

#[test]
fn delete_removes_an_archived_session_and_refuses_a_live_one() {
    let (fixture, directory) = persistent_fixture("delete-removes");
    let session = fixture.session.id;
    archive_session(&fixture.control, session);
    let mut client = InProcessClient::new(&fixture.backend);

    let deleted = run(&mut client, &["delete", &session.to_string()]);
    assert_eq!(deleted.code, exit::OK, "{}", deleted.stderr);
    assert_eq!(deleted.stdout, format!("deleted {session}\n"));
    let gone = run(&mut client, &["get", &session.to_string()]);
    assert_eq!(gone.code, exit::GONE, "{}", gone.stderr);

    // A second session is not archived, so the worker refuses it and its
    // durable state is unchanged.
    let live = create_session(&fixture.control, fixture.workspace.id, "live session");
    let refused = run(&mut client, &["delete", &live.id.to_string()]);
    assert_eq!(refused.code, exit::GONE, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("invalid_state"),
        "{}",
        refused.stderr
    );
    assert_eq!(
        session_snapshot(&fixture.control, live.id).state,
        AgentSessionState::Idle
    );

    // A force deletion with no worktree still says explicitly that it discarded
    // none, so an operator can tell a clean removal from an unperformed one.
    archive_session(&fixture.control, live.id);
    let forced = run(
        &mut client,
        &["delete", &live.id.to_string(), "--force", "--yes"],
    );
    assert_eq!(forced.code, exit::OK, "{}", forced.stderr);
    assert_eq!(
        forced.stdout,
        format!("deleted {}\ndiscarded 0 worktrees\n", live.id)
    );
    drop(client);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn delete_requires_yes_before_a_cascade_or_a_force_discard() {
    let (fixture, directory) = persistent_fixture("delete-yes");
    let session = fixture.session.id;
    archive_session(&fixture.control, session);

    // `--force` without `--yes` is refused before a connection is even used.
    let mut offline = OfflineClient;
    let refused = run(&mut offline, &["delete", &session.to_string(), "--force"]);
    assert_eq!(refused.code, exit::USAGE, "{}", refused.stderr);
    assert!(refused.stderr.contains("--yes"), "{}", refused.stderr);

    // A project root that cascades is refused after the read-only preflight and
    // before the delete request: the fail hook would turn a sent delete into an
    // internal error.
    let child = AgentSessionId::new();
    let project = fake_project(session, &[session, child], Vec::new());
    let mut cascade = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        session,
        project.clone(),
    )
    .fail_on(|request| {
        matches!(
            request,
            ClientRequest::Session(SessionRequest::DeleteAgentSession { .. })
        )
        .then(|| {
            loom_core::LoomError::new(
                loom_core::ErrorCode::Internal,
                "the delete request reached the worker",
                false,
            )
        })
    });
    let refused = run(&mut cascade, &["delete", &session.to_string()]);
    assert_eq!(refused.code, exit::USAGE, "{}", refused.stderr);
    assert!(refused.stderr.contains("2 sessions"), "{}", refused.stderr);
    assert!(refused.stderr.contains("--yes"), "{}", refused.stderr);

    // With `--yes` the same cascade proceeds and names every session it removed.
    let mut confirmed = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        session,
        project,
    );
    let deleted = run(
        &mut confirmed,
        &["delete", &session.to_string(), "--yes", "--json"],
    );
    assert_eq!(deleted.code, exit::OK, "{}", deleted.stderr);
    let envelope = json_envelope(&deleted);
    assert_eq!(envelope["verb"], "delete");
    assert_eq!(envelope["data"]["force"], false);
    assert_eq!(
        envelope["data"]["deleted_sessions"],
        serde_json::json!([session.to_string(), child.to_string()])
    );
    drop(cascade);
    drop(confirmed);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn delete_force_reports_the_worktrees_it_discards() {
    let (fixture, directory) = persistent_fixture("delete-force");
    let session = fixture.session.id;
    archive_session(&fixture.control, session);
    let child = AgentSessionId::new();
    let project = fake_project(
        session,
        &[session],
        vec![fake_worktree(session, child, "wt-1", "repo")],
    );
    let mut client = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        session,
        project,
    );

    let deleted = run(
        &mut client,
        &["delete", &session.to_string(), "--force", "--yes"],
    );
    assert_eq!(deleted.code, exit::OK, "{}", deleted.stderr);
    assert_eq!(
        deleted.stdout,
        format!("deleted {session}\ndiscarded worktree wt-1 repo\n")
    );

    let again = run(
        &mut client,
        &["delete", &session.to_string(), "--force", "--yes", "--json"],
    );
    assert_eq!(again.code, exit::GONE, "{}", again.stderr);
    drop(client);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn delete_replays_its_answer_under_the_same_key() {
    let (fixture, directory) = persistent_fixture("delete-replay");
    let session = fixture.session.id;
    archive_session(&fixture.control, session);
    // The pre-read is a lookup, not the keyed mutation: a deleted session has no
    // snapshot left to read, so the wrapper answers it for both invocations and
    // the second one reaches the keyed deletion.
    let mut client = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        session,
        fake_project(session, &[session], Vec::new()),
    );
    let session_text = session.to_string();
    let request_id = RequestId::new().to_string();
    let arguments = [
        "delete",
        "--json",
        &session_text,
        "--request-id",
        &request_id,
    ];

    let first = run(&mut client, &arguments);
    assert_eq!(first.code, exit::OK, "{}", first.stderr);
    let first_envelope = json_envelope(&first);
    assert_eq!(first_envelope["replayed"], false);
    assert_eq!(
        first_envelope["data"]["deleted_sessions"],
        serde_json::json!([session_text.clone()])
    );
    let gone = run(&mut client, &["get", &session_text]);
    assert_eq!(gone.code, exit::GONE, "{}", gone.stderr);

    // The session no longer exists to delete again, so the answer can only come
    // from the worker's cache, and it says so.
    let replay = run(&mut client, &arguments);
    assert_eq!(replay.code, exit::OK, "{}", replay.stderr);
    let replay_envelope = json_envelope(&replay);
    assert_eq!(replay_envelope["replayed"], true);
    assert_eq!(replay_envelope["data"], first_envelope["data"]);

    drop(client);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn the_parser_covers_the_operator_verbs() {
    let session = AgentSessionId::new().to_string();

    assert!(matches!(invocation(&["node"]).verb, Verb::Node));
    assert!(matches!(
        invocation(&["retention", "get"]).verb,
        Verb::RetentionGet
    ));
    let Verb::RetentionSet(set) = invocation(&[
        "retention",
        "set",
        "--window",
        "14d",
        "--force-discard=true",
        "--sub-agent",
        "10m",
    ])
    .verb
    else {
        panic!("retention set parses as retention set");
    };
    assert_eq!(set.window_ms, Some(Some(1_209_600_000)));
    assert_eq!(set.force_discard_worktrees, Some(true));
    assert_eq!(set.sub_agent_ms, Some(Some(600_000)));

    let Verb::RetentionSet(off) = invocation(&["retention", "set", "--window=off"]).verb else {
        panic!("retention set parses as retention set");
    };
    assert_eq!(off.window_ms, Some(None));
    assert_eq!(off.force_discard_worktrees, None);
    assert_eq!(off.sub_agent_ms, None);

    assert!(matches!(
        invocation(&["delete", &session]).verb,
        Verb::Delete {
            force: false,
            yes: false,
            ..
        }
    ));
    assert!(matches!(
        invocation(&["delete", &session, "--force", "--yes"]).verb,
        Verb::Delete {
            force: true,
            yes: true,
            ..
        }
    ));

    assert!(parse_error(&["node", "extra"]).contains("takes no positional"));
    assert!(parse_error(&["retention"]).contains("requires 'get' or 'set'"));
    assert!(parse_error(&["retention", "nope"]).contains("get or set"));
    assert!(parse_error(&["retention", "get", "set"]).contains("one sub-verb"));
    assert!(parse_error(&["retention", "set"]).contains("requires --window"));
    assert!(parse_error(&["retention", "get", "--window", "1d"]).contains("does not apply"));

    assert!(matches!(
        invocation(&["providers", "list"]).verb,
        Verb::ProvidersList
    ));
    let Verb::ProvidersSetKey(from_env) = invocation(&[
        "providers",
        "set-key",
        "--provider",
        " openai ",
        "--from-env",
        "OPENAI_API_KEY",
    ])
    .verb
    else {
        panic!("providers set-key parses as providers set-key");
    };
    assert_eq!(from_env.provider, "openai");
    assert!(matches!(
        from_env.source,
        ProviderKeySource::Env(name) if name == "OPENAI_API_KEY"
    ));
    let Verb::ProvidersSetKey(from_file) = invocation(&[
        "providers",
        "set-key",
        "--provider=deepseek",
        "--key-file",
        "keys/deepseek",
    ])
    .verb
    else {
        panic!("providers set-key parses as providers set-key");
    };
    assert_eq!(from_file.provider, "deepseek");
    assert!(matches!(from_file.source, ProviderKeySource::File(_)));

    assert!(parse_error(&["providers"]).contains(
        "requires 'list', 'add', 'remove', 'discover', 'set-key', 'login', or 'login-status'"
    ));
    assert!(
        parse_error(&["providers", "show"])
            .contains("use list, add, remove, discover, set-key, login, or login-status")
    );
    assert!(parse_error(&["providers", "list", "extra"]).contains("one sub-verb"));
    assert!(
        parse_error(&["providers", "set-key", "--provider", "openai"])
            .contains("requires --from-env <NAME> or --key-file <path>")
    );
    assert!(
        parse_error(&[
            "providers",
            "set-key",
            "--provider",
            "openai",
            "--from-env",
            "OPENAI_API_KEY",
            "--key-file",
            "key.txt",
        ])
        .contains("not both")
    );
    assert!(
        parse_error(&[
            "providers",
            "set-key",
            "--provider",
            "openai",
            "--from-env",
            "OPENAI-API-KEY",
        ])
        .contains("not an environment variable name")
    );
    assert!(
        parse_error(&["providers", "set-key", "--provider", " "]).contains("must not be empty")
    );
    let leaked = "sk-this-must-not-appear";
    let rejected = parse_error(&["providers", "set-key", "--key", leaked]);
    assert!(rejected.contains("--from-env"), "{rejected}");
    assert!(!rejected.contains(leaked), "{rejected}");
    let rejected_inline = parse_error(&["providers", "set-key", &format!("--api-key={leaked}")]);
    assert!(rejected_inline.contains("--from-env"), "{rejected_inline}");
    assert!(!rejected_inline.contains(leaked), "{rejected_inline}");
    assert!(parse_error(&["providers", "list", "--provider", "openai"]).contains("does not apply"));
    assert!(parse_error(&["retention", "set", "--window", "soon"]).contains("30s, 5m, 12h, 14d"));
    assert!(parse_error(&["delete"]).contains("requires a <session-id>"));
    assert!(parse_error(&["delete", &session, &session]).contains("one session id"));
    assert!(parse_error(&["delete", &session, "--force"]).contains("pass --yes to confirm"));
}

#[test]
fn the_parser_covers_the_models_verb() {
    assert!(matches!(
        invocation(&["models", "list"]).verb,
        Verb::ModelsList { provider: None }
    ));
    let Verb::ModelsList { provider } =
        invocation(&["models", "list", "--provider", "deepseek", "--json"]).verb
    else {
        panic!("models list parses as models list");
    };
    assert_eq!(provider.as_deref(), Some("deepseek"));
    let spaced = invocation(&["models", "list", "--provider= openai "]);
    assert!(
        matches!(spaced.verb, Verb::ModelsList { provider: Some(id) } if id == "openai"),
        "a provider id is trimmed"
    );
    assert!(parse_error(&["models"]).contains("requires 'list'"));
    assert!(parse_error(&["models", "show"]).contains("list"));
    assert!(parse_error(&["models", "list", "extra"]).contains("one sub-verb"));
    assert!(parse_error(&["models", "list", "--provider", " "]).contains("must not be empty"));
}

#[test]
fn the_parser_covers_the_lifecycle_verbs() {
    let session = AgentSessionId::new().to_string();
    let task = TaskId::new().to_string();

    assert!(matches!(
        invocation(&["session", "archive", &session]).verb,
        Verb::SessionArchive { yes: false, .. }
    ));
    assert!(matches!(
        invocation(&["session", "archive", &session, "--yes"]).verb,
        Verb::SessionArchive { yes: true, .. }
    ));
    assert!(matches!(
        invocation(&["session", "delete", &session]).verb,
        Verb::SessionDelete {
            force: false,
            yes: false,
            ..
        }
    ));
    assert!(matches!(
        invocation(&["session", "delete", &session, "--force", "--yes"]).verb,
        Verb::SessionDelete {
            force: true,
            yes: true,
            ..
        }
    ));
    assert!(matches!(
        invocation(&["project", "archive", &session]).verb,
        Verb::ProjectArchive { .. }
    ));
    assert!(matches!(
        invocation(&["project", "delete", &session, "--yes"]).verb,
        Verb::ProjectDelete {
            force: false,
            yes: true,
            ..
        }
    ));

    let cleanup = |flag: &str| {
        let Verb::ProjectWorktreeCleanup {
            task: parsed_task,
            disposition,
            ..
        } = invocation(&[
            "project", "worktree", "cleanup", &session, "--task", &task, flag,
        ])
        .verb
        else {
            panic!("'project worktree cleanup' parses as its own verb");
        };
        assert_eq!(parsed_task.to_string(), task);
        disposition
    };
    assert_eq!(cleanup("--keep"), WorktreeDisposition::Keep);
    assert_eq!(cleanup("--remove"), WorktreeDisposition::Remove);
    assert!(matches!(
        invocation(&[
            "project",
            "worktree",
            "cleanup",
            &session,
            "--task",
            &task,
            "--discard",
            "--yes",
        ])
        .verb,
        Verb::ProjectWorktreeCleanup {
            disposition: WorktreeDisposition::Discard,
            ..
        }
    ));

    assert!(parse_error(&["session"]).contains("requires 'archive' or 'delete'"));
    assert!(parse_error(&["session", "nope"]).contains("use archive or delete"));
    assert!(parse_error(&["session", "archive"]).contains("requires a <session-id>"));
    assert!(parse_error(&["session", "archive", &session, &session]).contains("one session id"));
    assert!(
        parse_error(&["session", "delete", &session, "--force"]).contains("pass --yes to confirm")
    );
    assert!(
        parse_error(&["project", "delete", &session, "--force"]).contains("pass --yes to confirm")
    );
    assert!(parse_error(&["project"]).contains(
        "requires 'get', 'tree', 'tasks', 'children', 'messages', 'send', 'child', 'archive', \
             'delete', 'worktrees', 'worktree', or 'models'"
    ));
    assert!(parse_error(&["project", "nope"]).contains(
        "use get, tree, tasks, children, messages, send, child, archive, delete, worktrees, \
                 worktree, or models"
    ));
    assert!(
        parse_error(&["project", "worktree"])
            .contains("requires 'get', 'diff', 'integrate', or 'cleanup'")
    );
    assert!(
        parse_error(&["project", "worktree", "nope"])
            .contains("use get, diff, integrate, or cleanup")
    );
    assert!(
        parse_error(&["project", "worktree", "cleanup", &session, "--keep"])
            .contains("requires --task")
    );
    assert!(
        parse_error(&["project", "worktree", "cleanup", &session, "--task", &task])
            .contains("requires --keep, --remove, or --discard")
    );
    assert!(
        parse_error(&[
            "project", "worktree", "cleanup", &session, "--task", &task, "--keep", "--remove",
        ])
        .contains("accepts one of --keep, --remove, or --discard")
    );
    assert!(
        parse_error(&[
            "project",
            "worktree",
            "cleanup",
            &session,
            "--task",
            &task,
            "--discard",
        ])
        .contains("pass --yes to confirm")
    );
    assert!(parse_error(&["project", "archive", &session, "--yes"]).contains("does not apply"));
    assert!(
        parse_error(&[
            "project", "worktree", "cleanup", &session, "--task", "nope", "--keep"
        ])
        .contains("not a valid task id")
    );
}

#[test]
fn the_parser_covers_worktree_inspection_and_integration() {
    let session = AgentSessionId::new().to_string();
    let task = TaskId::new().to_string();
    let revision = "a".repeat(40);

    let Verb::ProjectWorktrees {
        session: parsed_session,
    } = invocation(&["project", "worktrees", &session]).verb
    else {
        panic!("'project worktrees' parses as its own verb");
    };
    assert_eq!(parsed_session.to_string(), session);

    for sub_verb in ["get", "diff"] {
        let verb = invocation(&["project", "worktree", sub_verb, &session, "--task", &task]).verb;
        match (sub_verb, verb) {
            (
                "get",
                Verb::ProjectWorktreeGet {
                    session: parsed_session,
                    task: parsed_task,
                },
            )
            | (
                "diff",
                Verb::ProjectWorktreeDiff {
                    session: parsed_session,
                    task: parsed_task,
                },
            ) => {
                assert_eq!(parsed_session.to_string(), session);
                assert_eq!(parsed_task.to_string(), task);
            }
            (_, other) => panic!("'{sub_verb}' parses as {other:?}"),
        }
    }

    // The expected parent revision is absent when the flag is, so the verb
    // falls back to the revision the record itself names.
    let Verb::ProjectWorktreeIntegrate {
        task: parsed_task,
        expected_parent_revision,
        ..
    } = invocation(&[
        "project",
        "worktree",
        "integrate",
        &session,
        "--task",
        &task,
    ])
    .verb
    else {
        panic!("'project worktree integrate' parses as its own verb");
    };
    assert_eq!(parsed_task.to_string(), task);
    assert_eq!(expected_parent_revision, None);
    let Verb::ProjectWorktreeIntegrate {
        expected_parent_revision,
        ..
    } = invocation(&[
        "project",
        "worktree",
        "integrate",
        &session,
        "--task",
        &task,
        "--expected-parent-revision",
        &revision,
    ])
    .verb
    else {
        panic!("'project worktree integrate' parses as its own verb");
    };
    assert_eq!(expected_parent_revision, Some(revision.clone()));

    // A missing session id, an extra positional word, and a flag the sub-verb
    // does not use are all usage errors.
    assert!(parse_error(&["project", "worktrees"]).contains("requires a <session-id>"));
    assert!(parse_error(&["project", "worktrees", &session, &session]).contains("one session id"));
    assert!(
        parse_error(&["project", "worktrees", &session, "--task", &task])
            .contains("does not apply")
    );
    for sub_verb in ["get", "diff", "integrate"] {
        assert!(
            parse_error(&["project", "worktree", sub_verb]).contains("requires a <session-id>"),
            "{sub_verb}"
        );
        assert!(
            parse_error(&["project", "worktree", sub_verb, &session]).contains("requires --task"),
            "{sub_verb}"
        );
        assert!(
            parse_error(&[
                "project", "worktree", sub_verb, &session, &session, "--task", &task
            ])
            .contains("one session id"),
            "{sub_verb}"
        );
    }
    assert!(
        parse_error(&[
            "project",
            "worktree",
            "get",
            &session,
            "--task",
            &task,
            "--expected-parent-revision",
            &revision,
        ])
        .contains("does not apply")
    );
    assert!(
        parse_error(&[
            "project",
            "worktree",
            "integrate",
            &session,
            "--task",
            "nope"
        ])
        .contains("not a valid task id")
    );
}

#[test]
fn session_archive_archives_one_session_and_keeps_its_worktrees() {
    let (fixture, directory) = persistent_fixture("session-archive");
    let session = fixture.session.id;
    let mut client = InProcessClient::new(&fixture.backend);

    let archived = run(&mut client, &["session", "archive", &session.to_string()]);
    assert_eq!(archived.code, exit::OK, "{}", archived.stderr);
    assert_eq!(
        archived.stdout,
        format!("archived {session}\nretained 0 worktrees\n")
    );
    assert_eq!(
        session_snapshot(&fixture.control, session).state,
        AgentSessionState::Archived
    );

    // Archiving is a state change, not a deletion: the record is still there,
    // and the worker refuses to archive it twice.
    let again = run(&mut client, &["session", "archive", &session.to_string()]);
    assert_eq!(again.code, exit::GONE, "{}", again.stderr);
    assert!(again.stderr.contains("invalid_state"), "{}", again.stderr);
    assert_eq!(
        session_snapshot(&fixture.control, session).state,
        AgentSessionState::Archived
    );
    drop(client);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn session_archive_replays_its_answer_under_the_same_key() {
    let (fixture, directory) = persistent_fixture("archive-replay");
    let session = fixture.session.id;
    let session_text = session.to_string();
    let mut client = InProcessClient::new(&fixture.backend);
    let request_id = RequestId::new().to_string();
    let arguments = [
        "session",
        "archive",
        "--json",
        &session_text,
        "--request-id",
        &request_id,
    ];

    let first = run(&mut client, &arguments);
    assert_eq!(first.code, exit::OK, "{}", first.stderr);
    let first_envelope = json_envelope(&first);
    assert_eq!(first_envelope["verb"], "session archive");
    assert_eq!(first_envelope["replayed"], false);
    assert_eq!(first_envelope["data"]["session_id"], session_text.as_str());
    assert_eq!(
        session_snapshot(&fixture.control, session).state,
        AgentSessionState::Archived
    );

    // Archiving is terminal, so the second answer can only come from the
    // worker's cache, and it says so.
    let replay = run(&mut client, &arguments);
    assert_eq!(replay.code, exit::OK, "{}", replay.stderr);
    let replay_envelope = json_envelope(&replay);
    assert_eq!(replay_envelope["replayed"], true);
    assert_eq!(replay_envelope["data"], first_envelope["data"]);

    // The journal records the archive once, which is what the key promises: a
    // repeated command is answered, not applied again.
    let archives = journal(&fixture.control, session)
        .iter()
        .filter(|envelope| {
            matches!(
                envelope.event,
                ServerEvent::AgentSessionArchived { session_id: archived } if archived == session
            )
        })
        .count();
    assert_eq!(archives, 1, "the session is archived exactly once");
    drop(client);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn session_archive_requires_yes_before_a_project_cascade() {
    let (fixture, directory) = persistent_fixture("archive-yes");
    let session = fixture.session.id;
    let child = AgentSessionId::new();
    let mut project = fake_project(
        session,
        &[session, child],
        vec![fake_worktree(session, child, "wt-1", "repo")],
    );
    // A live member is what the worker cascades to; an archived one is skipped.
    project.agents[1].state = AgentSessionState::Idle;

    // The preflight refuses before the archive request: the fail hook would turn
    // a sent request into an internal error.
    let mut cascade = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        session,
        project.clone(),
    )
    .fail_on(|request| {
        matches!(
            request,
            ClientRequest::Session(SessionRequest::ArchiveAgentSession { .. })
        )
        .then(|| {
            loom_core::LoomError::new(
                loom_core::ErrorCode::Internal,
                "the archive request reached the worker",
                false,
            )
        })
    });
    let refused = run(&mut cascade, &["session", "archive", &session.to_string()]);
    assert_eq!(refused.code, exit::USAGE, "{}", refused.stderr);
    assert!(refused.stderr.contains("2 sessions"), "{}", refused.stderr);
    assert!(refused.stderr.contains("--yes"), "{}", refused.stderr);
    assert_eq!(
        session_snapshot(&fixture.control, session).state,
        AgentSessionState::Idle
    );

    // With --yes the same command archives the tree and names what it kept.
    let mut text = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        session,
        project,
    );
    let printed = run(
        &mut text,
        &["session", "archive", &session.to_string(), "--yes"],
    );
    assert_eq!(printed.code, exit::OK, "{}", printed.stderr);
    assert_eq!(
        printed.stdout,
        format!("archived {session}\narchived {child}\nretained worktree wt-1 repo\n")
    );

    // The envelope states the same facts. It archives a session of its own, so
    // the run above does not have to be undone first.
    let second = create_session(&fixture.control, fixture.workspace.id, "second session");
    let mut second_project = fake_project(
        second.id,
        &[second.id, child],
        vec![fake_worktree(second.id, child, "wt-1", "repo")],
    );
    second_project.agents[1].state = AgentSessionState::Idle;
    let mut confirmed = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        second.id,
        second_project,
    );
    let archived = run(
        &mut confirmed,
        &[
            "session",
            "archive",
            &second.id.to_string(),
            "--yes",
            "--json",
        ],
    );
    assert_eq!(archived.code, exit::OK, "{}", archived.stderr);
    let envelope = json_envelope(&archived);
    assert_eq!(envelope["verb"], "session archive");
    assert_eq!(envelope["data"]["session_id"], second.id.to_string());
    assert_eq!(envelope["data"]["cascade"], true);
    assert_eq!(
        envelope["data"]["archived_sessions"],
        serde_json::json!([second.id.to_string(), child.to_string()])
    );
    assert_eq!(
        envelope["data"]["retained_worktrees"],
        serde_json::json!([{"name": "wt-1", "path": "repo"}])
    );
    drop(cascade);
    drop(confirmed);
    drop(text);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn session_archive_of_a_project_member_stays_on_that_session() {
    let (fixture, directory) = persistent_fixture("archive-member");
    let session = fixture.session.id;
    let root = AgentSessionId::new();
    // The member is not the root, so the worker archives only this session even
    // though the project owns another live member and a checkout for it.
    let mut project = fake_project(
        root,
        &[root, session],
        vec![fake_worktree(root, session, "wt-1", "repo")],
    );
    project.agents[0].state = AgentSessionState::Idle;
    let mut client = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        session,
        project,
    );
    let archived = run(&mut client, &["session", "archive", &session.to_string()]);
    assert_eq!(archived.code, exit::OK, "{}", archived.stderr);
    assert_eq!(
        archived.stdout,
        format!("archived {session}\nretained worktree wt-1 repo\n")
    );
    drop(client);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn session_delete_is_the_same_operation_as_delete() {
    let (fixture, directory) = persistent_fixture("session-delete");
    let first = fixture.session.id;
    let second = create_session(&fixture.control, fixture.workspace.id, "second session");
    archive_session(&fixture.control, first);
    archive_session(&fixture.control, second.id);
    let mut client = InProcessClient::new(&fixture.backend);

    let explicit = run(
        &mut client,
        &["session", "delete", &first.to_string(), "--json"],
    );
    assert_eq!(explicit.code, exit::OK, "{}", explicit.stderr);
    let envelope = json_envelope(&explicit);
    assert_eq!(envelope["verb"], "session delete");
    assert_eq!(
        envelope["data"]["deleted_sessions"],
        serde_json::json!([first.to_string()])
    );

    // The original spelling is the same operation, and keeps its own verb name.
    let alias = run(&mut client, &["delete", &second.id.to_string()]);
    assert_eq!(alias.code, exit::OK, "{}", alias.stderr);
    assert_eq!(alias.stdout, format!("deleted {}\n", second.id));

    // A rejected command line still names the verb the caller typed.
    let missing_id = run(&mut client, &["session", "archive", "--json"]);
    assert_eq!(missing_id.code, exit::USAGE, "{}", missing_id.stderr);
    assert_eq!(json_envelope(&missing_id)["verb"], "session");
    let unknown_sub_verb = run(&mut client, &["project", "nope", "--json"]);
    assert_eq!(
        unknown_sub_verb.code,
        exit::USAGE,
        "{}",
        unknown_sub_verb.stderr
    );
    assert_eq!(json_envelope(&unknown_sub_verb)["verb"], "project");
    drop(client);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn session_delete_replays_its_answer_under_the_same_key() {
    let (fixture, directory) = persistent_fixture("session-delete-replay");
    let session = fixture.session.id;
    archive_session(&fixture.control, session);
    // A deleted session has no snapshot left to read, so the wrapper answers
    // the pre-read for both invocations and the second one reaches the keyed
    // deletion.
    let mut client = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        session,
        fake_project(session, &[session], Vec::new()),
    );
    let session_text = session.to_string();
    let request_id = RequestId::new().to_string();
    let arguments = [
        "session",
        "delete",
        "--json",
        &session_text,
        "--request-id",
        &request_id,
    ];

    let first = run(&mut client, &arguments);
    assert_eq!(first.code, exit::OK, "{}", first.stderr);
    let first_envelope = json_envelope(&first);
    assert_eq!(first_envelope["verb"], "session delete");
    assert_eq!(first_envelope["replayed"], false);
    let gone = run(&mut client, &["get", &session_text]);
    assert_eq!(gone.code, exit::GONE, "{}", gone.stderr);

    let replay = run(&mut client, &arguments);
    assert_eq!(replay.code, exit::OK, "{}", replay.stderr);
    let replay_envelope = json_envelope(&replay);
    assert_eq!(
        replay_envelope["replayed"], true,
        "the answer is served from the worker's cache"
    );
    assert_eq!(replay_envelope["data"], first_envelope["data"]);

    drop(client);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn project_archive_and_delete_require_a_project_root() {
    let (fixture, directory) = persistent_fixture("project-root");
    let session = fixture.session.id;
    let session_text = session.to_string();

    // A plain session is not a project root, so the project spelling refuses it
    // before sending any mutation.
    let mut plain = Wrapped::new(InProcessClient::new(&fixture.backend)).fail_on(|request| {
        matches!(
            request,
            ClientRequest::Session(SessionRequest::ArchiveAgentSession { .. })
                | ClientRequest::Session(SessionRequest::DeleteAgentSession { .. })
        )
        .then(|| {
            loom_core::LoomError::new(
                loom_core::ErrorCode::Internal,
                "a project mutation reached the worker",
                false,
            )
        })
    });
    let refused_archive = run(&mut plain, &["project", "archive", &session_text]);
    assert_eq!(
        refused_archive.code,
        exit::USAGE,
        "{}",
        refused_archive.stderr
    );
    assert!(
        refused_archive.stderr.contains("not a project root"),
        "{}",
        refused_archive.stderr
    );
    assert!(
        refused_archive.stderr.contains("session archive"),
        "{}",
        refused_archive.stderr
    );
    let refused_delete = run(&mut plain, &["project", "delete", &session_text, "--yes"]);
    assert_eq!(
        refused_delete.code,
        exit::USAGE,
        "{}",
        refused_delete.stderr
    );
    assert!(
        refused_delete.stderr.contains("session delete"),
        "{}",
        refused_delete.stderr
    );

    // A real project root is archived, and then deleted, through the project
    // spelling. Neither command needs --yes for the archive, because the verb
    // itself names the tree; the delete needs it because it is irreversible.
    let child = AgentSessionId::new();
    let mut project = fake_project(session, &[session, child], Vec::new());
    project.agents[1].state = AgentSessionState::Idle;
    let mut root = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        session,
        project.clone(),
    );
    let archived = run(&mut root, &["project", "archive", &session_text]);
    assert_eq!(archived.code, exit::OK, "{}", archived.stderr);
    assert_eq!(
        archived.stdout,
        format!("archived {session}\narchived {child}\nretained 0 worktrees\n")
    );
    assert_eq!(
        session_snapshot(&fixture.control, session).state,
        AgentSessionState::Archived
    );

    let deleted = run(&mut root, &["project", "delete", &session_text, "--yes"]);
    assert_eq!(deleted.code, exit::OK, "{}", deleted.stderr);
    assert_eq!(
        deleted.stdout,
        format!("deleted {session}\ndeleted {child}\n")
    );
    let gone = run(&mut root, &["get", &session_text]);
    assert_eq!(gone.code, exit::GONE, "{}", gone.stderr);
    drop(root);
    drop(plain);
    close_persistent_fixture(fixture, directory);
}

/// A client whose project snapshot and cleanup answer are decided by the test.
fn cleanup_client(
    backend: &Arc<InProcessBackend>,
    session: AgentSessionId,
    project: ProjectSnapshot,
    answer: ProjectWorktreeRecord,
    sent: Rc<RefCell<Vec<ClientRequest>>>,
) -> Wrapped<InProcessClient> {
    Wrapped::new(InProcessClient::new(backend))
        .before(move |envelope| sent.borrow_mut().push(envelope.request.clone()))
        .after(move |request, response| match request {
            ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession { session_id })
                if *session_id == session =>
            {
                response.result = Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshot(
                    project.clone(),
                )));
            }
            ClientRequest::Project(ProjectRequest::CleanupProjectChildWorktree { .. }) => {
                response.result = Ok(ServerResponse::Project(
                    ProjectResponse::ProjectChildWorktreeUpdated(Box::new(answer.clone())),
                ));
            }
            _ => {}
        })
}

#[test]
fn project_worktree_cleanup_reports_what_it_kept_or_removed() {
    let (fixture, directory) = persistent_fixture("worktree-cleanup");
    let session = fixture.session.id;
    let task = TaskId::new();
    let mut worktree = fake_worktree(session, AgentSessionId::new(), "wt-1", "repo");
    worktree.task_id = task;
    let project = fake_project(session, &[session], vec![worktree.clone()]);
    let session_text = session.to_string();
    let task_text = task.to_string();

    // A task without a worktree record is refused after the preflight read and
    // before any cleanup request.
    let missing_sent = Rc::new(RefCell::new(Vec::new()));
    let mut missing = cleanup_client(
        &fixture.backend,
        session,
        fake_project(session, &[session], Vec::new()),
        worktree.clone(),
        Rc::clone(&missing_sent),
    );
    let refused = run(
        &mut missing,
        &[
            "project",
            "worktree",
            "cleanup",
            &session_text,
            "--task",
            &task_text,
            "--keep",
        ],
    );
    assert_eq!(refused.code, exit::USAGE, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("no project worktree is recorded"),
        "{}",
        refused.stderr
    );
    assert!(
        !missing_sent.borrow().iter().any(|request| matches!(
            request,
            ClientRequest::Project(ProjectRequest::CleanupProjectChildWorktree { .. })
        )),
        "a refused cleanup must not reach the worker"
    );

    // --keep retains the checkout the snapshot records, and the request carries
    // the record's own project and manager, not what the caller typed.
    let kept_sent = Rc::new(RefCell::new(Vec::new()));
    let mut retained = worktree.clone();
    retained.status = ProjectWorktreeStatus::Retained;
    retained.cleanup_disposition = Some(ProjectWorktreeCleanupDisposition::Retain);
    let mut keep = cleanup_client(
        &fixture.backend,
        session,
        project.clone(),
        retained,
        Rc::clone(&kept_sent),
    );
    let kept = run(
        &mut keep,
        &[
            "project",
            "worktree",
            "cleanup",
            &session_text,
            "--task",
            &task_text,
            "--keep",
            "--json",
        ],
    );
    assert_eq!(kept.code, exit::OK, "{}", kept.stderr);
    let envelope = json_envelope(&kept);
    assert_eq!(envelope["verb"], "project worktree cleanup");
    assert_eq!(envelope["data"]["disposition"], "keep");
    assert_eq!(envelope["data"]["task_id"], task_text);
    assert_eq!(envelope["data"]["worktree"]["status"], "retained");
    let cleanup = kept_sent
        .borrow()
        .iter()
        .find_map(|request| match request {
            ClientRequest::Project(ProjectRequest::CleanupProjectChildWorktree {
                project_id,
                manager_session_id,
                task_id,
                disposition,
            }) => Some((*project_id, *manager_session_id, *task_id, *disposition)),
            _ => None,
        })
        .expect("a cleanup request reached the worker");
    assert_eq!(
        cleanup,
        (
            worktree.project_id,
            session,
            task,
            ProjectWorktreeCleanupDisposition::Retain
        )
    );

    // --remove reports the removed checkout, and --discard also reports what it
    // threw away, because that loss has nowhere else to be seen.
    for (flag, disposition, note) in [
        (
            "--remove",
            ProjectWorktreeCleanupDisposition::RemoveClean,
            None,
        ),
        (
            "--discard",
            ProjectWorktreeCleanupDisposition::DiscardChanges,
            Some(
                "the manager discarded this checkout, so its 2 uncommitted path(s) will not be landed",
            ),
        ),
    ] {
        let sent = Rc::new(RefCell::new(Vec::new()));
        let mut removed = worktree.clone();
        removed.status = ProjectWorktreeStatus::Removed;
        removed.cleanup_disposition = Some(disposition);
        removed.error = note.map(str::to_owned);
        let mut client = cleanup_client(
            &fixture.backend,
            session,
            project.clone(),
            removed,
            Rc::clone(&sent),
        );
        let mut arguments = vec![
            "project",
            "worktree",
            "cleanup",
            &session_text,
            "--task",
            &task_text,
            flag,
        ];
        if note.is_some() {
            arguments.push("--yes");
        }
        let outcome = run_owned(
            &mut client,
            &arguments
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>(),
        );
        assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
        let mut expected = String::from("removed worktree wt-1 repo\n");
        if let Some(note) = note {
            expected.push_str(&format!("note {note}\n"));
        }
        assert_eq!(outcome.stdout, expected);
        let cleanup = sent
            .borrow()
            .iter()
            .find_map(|request| match request {
                ClientRequest::Project(ProjectRequest::CleanupProjectChildWorktree {
                    disposition,
                    ..
                }) => Some(*disposition),
                _ => None,
            })
            .expect("a cleanup request reached the worker");
        assert_eq!(cleanup, disposition);
    }
    drop(missing);
    drop(keep);
    close_persistent_fixture(fixture, directory);
}

/// What a test decides the review or integration answer is.
enum ProjectAnswer {
    /// The review of one checkout, as the worker reports it.
    Review {
        worktree: Box<ProjectWorktreeRecord>,
        status: Box<GitRepositoryStatus>,
        diff: Box<GitDiff>,
    },
    /// The updated record an integration reports.
    Updated(Box<ProjectWorktreeRecord>),
    /// The error the worker answers the verb with.
    Refused(loom_core::LoomError),
}

fn review_answer(
    worktree: &ProjectWorktreeRecord,
    status: &GitRepositoryStatus,
    diff: &GitDiff,
) -> ProjectAnswer {
    ProjectAnswer::Review {
        worktree: Box::new(worktree.clone()),
        status: Box::new(status.clone()),
        diff: Box::new(diff.clone()),
    }
}

/// A client whose project snapshot and review or integration answer are decided
/// by the test, recording every request it sent.
fn worktree_client(
    backend: &Arc<InProcessBackend>,
    session: AgentSessionId,
    project: ProjectSnapshot,
    answer: ProjectAnswer,
    sent: Rc<RefCell<Vec<ClientRequest>>>,
) -> Wrapped<InProcessClient> {
    Wrapped::new(InProcessClient::new(backend))
        .before(move |envelope| sent.borrow_mut().push(envelope.request.clone()))
        .after(move |request, response| match request {
            ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession { session_id })
                if *session_id == session =>
            {
                response.result = Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshot(
                    project.clone(),
                )));
            }
            ClientRequest::Project(ProjectRequest::GetProjectChildReview { .. }) => {
                if let ProjectAnswer::Review {
                    worktree,
                    status,
                    diff,
                } = &answer
                {
                    response.result = Ok(ServerResponse::Project(
                        ProjectResponse::ProjectChildReview {
                            worktree: worktree.clone(),
                            status: (**status).clone(),
                            diff: (**diff).clone(),
                        },
                    ));
                }
            }
            ClientRequest::Project(ProjectRequest::IntegrateProjectChild { .. }) => match &answer {
                ProjectAnswer::Updated(worktree) => {
                    response.result = Ok(ServerResponse::Project(
                        ProjectResponse::ProjectChildWorktreeUpdated(worktree.clone()),
                    ));
                }
                ProjectAnswer::Refused(error) => response.result = Err(error.clone()),
                _ => {}
            },
            _ => {}
        })
}

/// The review requests a test client sent, as their project, manager, and task.
fn review_requests(
    sent: &Rc<RefCell<Vec<ClientRequest>>>,
) -> Vec<(ProjectId, AgentSessionId, TaskId)> {
    sent.borrow()
        .iter()
        .filter_map(|request| match request {
            ClientRequest::Project(ProjectRequest::GetProjectChildReview {
                project_id,
                manager_session_id,
                task_id,
            }) => Some((*project_id, *manager_session_id, *task_id)),
            _ => None,
        })
        .collect()
}

/// The integration requests a test client sent, with the revision each expected.
fn integrate_requests(
    sent: &Rc<RefCell<Vec<ClientRequest>>>,
) -> Vec<(ProjectId, AgentSessionId, TaskId, String)> {
    sent.borrow()
        .iter()
        .filter_map(|request| match request {
            ClientRequest::Project(ProjectRequest::IntegrateProjectChild {
                project_id,
                manager_session_id,
                task_id,
                expected_parent_revision,
            }) => Some((
                *project_id,
                *manager_session_id,
                *task_id,
                expected_parent_revision.clone(),
            )),
            _ => None,
        })
        .collect()
}

/// One changed file of a review.
fn fake_file(path: &str, status: GitFileStatusKind, conflicted: bool) -> GitFileStatus {
    GitFileStatus {
        path: path.to_owned(),
        original_path: None,
        index: status,
        worktree: status,
        conflicted,
        index_additions: 0,
        index_deletions: 0,
        worktree_additions: 0,
        worktree_deletions: 0,
    }
}

/// The status of a review: two changed paths, the second one conflicted.
fn fake_status() -> GitRepositoryStatus {
    GitRepositoryStatus {
        root: "repo".to_owned(),
        branch: Some("loom/test".to_owned()),
        head: Some("c".repeat(40)),
        files: vec![
            fake_file("src/lib.rs", GitFileStatusKind::Modified, false),
            fake_file("README.md", GitFileStatusKind::Deleted, true),
        ],
        conflicts: Vec::new(),
        clean: false,
        captured_at: Timestamp::now(),
    }
}

/// A diff with one hunk holding a context, two added, and one removed line.
fn fake_diff() -> GitDiff {
    GitDiff {
        path: None,
        staged: false,
        patch: String::new(),
        binary: false,
        hunks: vec![GitDiffHunk {
            old_start: 1,
            old_lines: 2,
            new_start: 1,
            new_lines: 3,
            lines: vec![
                GitDiffLine {
                    kind: GitDiffLineKind::Context,
                    old_line: Some(1),
                    new_line: Some(1),
                    content: "fn main() {".to_owned(),
                },
                GitDiffLine {
                    kind: GitDiffLineKind::Added,
                    old_line: None,
                    new_line: Some(2),
                    content: "\tprintln!(\"hi\");".to_owned(),
                },
                GitDiffLine {
                    kind: GitDiffLineKind::Added,
                    old_line: None,
                    new_line: Some(3),
                    content: "let value = 1;".to_owned(),
                },
                GitDiffLine {
                    kind: GitDiffLineKind::Removed,
                    old_line: Some(2),
                    new_line: None,
                    content: "old();".to_owned(),
                },
            ],
        }],
        truncated: false,
    }
}

#[test]
fn project_worktree_cleanup_answers_a_repeated_key_the_same_way() {
    let (fixture, directory) = persistent_fixture("worktree-cleanup-replay");
    let session = fixture.session.id;
    let task = TaskId::new();
    let mut worktree = fake_worktree(session, AgentSessionId::new(), "wt-1", "repo");
    worktree.task_id = task;
    let project = fake_project(session, &[session], vec![worktree.clone()]);
    let mut removed = worktree.clone();
    removed.status = ProjectWorktreeStatus::Removed;
    removed.cleanup_disposition = Some(ProjectWorktreeCleanupDisposition::RemoveClean);
    // Every cleanup request the verb sent, by the id it was sent under.
    let keys = Rc::new(RefCell::new(Vec::new()));
    let recorded = Rc::clone(&keys);
    let mut client = Wrapped::new(InProcessClient::new(&fixture.backend))
        .before(move |envelope| {
            if matches!(
                envelope.request,
                ClientRequest::Project(ProjectRequest::CleanupProjectChildWorktree { .. })
            ) {
                recorded.borrow_mut().push(envelope.request_id);
            }
        })
        .after(move |request, response| match request {
            ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession { session_id })
                if *session_id == session =>
            {
                response.result = Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshot(
                    project.clone(),
                )));
            }
            ClientRequest::Project(ProjectRequest::CleanupProjectChildWorktree { .. }) => {
                response.result = Ok(ServerResponse::Project(
                    ProjectResponse::ProjectChildWorktreeUpdated(Box::new(removed.clone())),
                ));
            }
            _ => {}
        });
    let session_text = session.to_string();
    let task_text = task.to_string();
    let request_id = RequestId::new().to_string();
    let arguments = [
        "project",
        "worktree",
        "cleanup",
        "--json",
        &session_text,
        "--task",
        &task_text,
        "--remove",
        "--request-id",
        &request_id,
    ];

    let first = run(&mut client, &arguments);
    assert_eq!(first.code, exit::OK, "{}", first.stderr);
    let first_envelope = json_envelope(&first);
    assert_eq!(first_envelope["verb"], "project worktree cleanup");
    assert_eq!(first_envelope["data"]["worktree"]["status"], "removed");

    // A repeated key sends the cleanup under the same id, so a worker that
    // already answered it replays that answer instead of cleaning up twice.
    // Both the project snapshot and the cleanup answer are the test's own here,
    // because a git-backed project with a terminal delegated task is what only
    // the server's project tests build; the archive and delete replay tests
    // cover the worker's cache itself.
    let replay = run(&mut client, &arguments);
    assert_eq!(replay.code, exit::OK, "{}", replay.stderr);
    let replay_envelope = json_envelope(&replay);
    assert_eq!(
        replay_envelope["data"], first_envelope["data"],
        "the answer, including the worktree status, is the same"
    );
    assert_eq!(
        replay_envelope["data"]["worktree"]["status"], first_envelope["data"]["worktree"]["status"],
        "the reported status did not change with the repetition"
    );
    let key = request_id.parse::<RequestId>().unwrap();
    assert_eq!(
        *keys.borrow(),
        vec![key, key],
        "both cleanups carry the caller's key"
    );

    drop(client);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn project_worktree_cleanup_states_every_status_in_text() {
    let (fixture, directory) = persistent_fixture("worktree-status");
    let session = fixture.session.id;
    let task = TaskId::new();
    let mut worktree = fake_worktree(session, AgentSessionId::new(), "wt-1", "repo");
    worktree.task_id = task;
    let project = fake_project(session, &[session], vec![worktree.clone()]);
    let task_text = task.to_string();

    let cases = [
        (ProjectWorktreeStatus::Retained, "retained"),
        (ProjectWorktreeStatus::Removed, "removed"),
        (ProjectWorktreeStatus::Creating, "creating"),
        (ProjectWorktreeStatus::Ready, "ready"),
        (ProjectWorktreeStatus::Stale, "stale"),
        (ProjectWorktreeStatus::Conflict, "conflict"),
        (ProjectWorktreeStatus::Integrating, "integrating"),
        (ProjectWorktreeStatus::Integrated, "integrated"),
        (ProjectWorktreeStatus::RecoveryRequired, "recovery_required"),
        (ProjectWorktreeStatus::CleanupPending, "cleanup_pending"),
    ];
    for (status, word) in cases {
        let mut answer = worktree.clone();
        answer.status = status;
        answer.cleanup_disposition = Some(ProjectWorktreeCleanupDisposition::RemoveClean);
        let mut client = cleanup_client(
            &fixture.backend,
            session,
            project.clone(),
            answer,
            Rc::new(RefCell::new(Vec::new())),
        );
        let outcome = run(
            &mut client,
            &[
                "project",
                "worktree",
                "cleanup",
                &session.to_string(),
                "--task",
                &task_text,
                "--remove",
            ],
        );
        assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
        let expected = match status {
            ProjectWorktreeStatus::Retained | ProjectWorktreeStatus::Removed => {
                format!("{word} worktree wt-1 repo\n")
            }
            _ => format!("worktree wt-1 repo {word}\n"),
        };
        assert_eq!(outcome.stdout, expected);
    }
    close_persistent_fixture(fixture, directory);
}

#[test]
fn project_worktrees_lists_the_snapshot_records() {
    let (fixture, directory) = persistent_fixture("worktrees-list");
    let session = fixture.session.id;
    let child = AgentSessionId::new();
    let first = fake_worktree(session, child, "wt-1", "repo");
    let mut second = fake_worktree(session, child, "wt-2", "repo-b");
    second.status = ProjectWorktreeStatus::Stale;
    let project = fake_project(session, &[session], vec![first.clone(), second.clone()]);
    let session_text = session.to_string();
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut client = worktree_client(
        &fixture.backend,
        session,
        project.clone(),
        ProjectAnswer::Updated(Box::new(first.clone())),
        Rc::clone(&sent),
    );

    let listed = run(&mut client, &["project", "worktrees", &session_text]);
    assert_eq!(listed.code, exit::OK, "{}", listed.stderr);
    assert_eq!(
        listed.stdout,
        format!(
            "project {}\nworktrees 2\nworktree wt-1 repo ready {} {} - -\n\
             worktree wt-2 repo-b stale {} {} - -\n",
            project.project_id,
            first.task_id,
            first.base_revision,
            second.task_id,
            second.base_revision
        )
    );

    let payload = run(
        &mut client,
        &["project", "worktrees", &session_text, "--json"],
    );
    assert_eq!(payload.code, exit::OK, "{}", payload.stderr);
    let envelope = json_envelope(&payload);
    assert_eq!(envelope["verb"], "project worktrees");
    assert_eq!(envelope["data"]["session_id"], session_text);
    assert_eq!(
        envelope["data"]["project_id"],
        project.project_id.to_string()
    );
    assert_eq!(envelope["data"]["root_session_id"], session_text);
    assert_eq!(envelope["data"]["worktrees"][0]["worktree_name"], "wt-1");
    assert_eq!(envelope["data"]["worktrees"][1]["status"], "stale");
    assert_eq!(envelope["data"]["worktrees"][1]["branch_name"], "loom/test");
    // Listing is one read per run: the handshake and the snapshot alone.
    assert_eq!(sent.borrow().len(), 4, "two runs of one read each");
    drop(client);

    // A project with no checkout says so explicitly.
    let empty = fake_project(session, &[session], Vec::new());
    let mut empty_client = worktree_client(
        &fixture.backend,
        session,
        empty.clone(),
        ProjectAnswer::Updated(Box::new(first.clone())),
        Rc::new(RefCell::new(Vec::new())),
    );
    let none = run(&mut empty_client, &["project", "worktrees", &session_text]);
    assert_eq!(none.code, exit::OK, "{}", none.stderr);
    assert_eq!(
        none.stdout,
        format!("project {}\nworktrees 0\n", empty.project_id)
    );
    drop(empty_client);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn project_worktree_get_reports_the_durable_record() {
    let (fixture, directory) = persistent_fixture("worktree-get");
    let session = fixture.session.id;
    let child = AgentSessionId::new();
    let task = TaskId::new();
    let result_revision = "a".repeat(40);
    let integrated_revision = "b".repeat(40);
    let mut worktree = fake_worktree(session, child, "wt-1", "repo");
    worktree.task_id = task;
    worktree.result_revision = Some(result_revision.clone());
    worktree.integrated_revision = Some(integrated_revision.clone());
    worktree.conflict_paths = vec!["src/lib.rs".to_owned(), "README.md".to_owned()];
    worktree.cleanup_disposition = Some(ProjectWorktreeCleanupDisposition::DiscardChanges);
    worktree.error = Some("the manager discarded this checkout".to_owned());
    let project = fake_project(session, &[session], vec![worktree.clone()]);
    let session_text = session.to_string();
    let task_text = task.to_string();

    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut client = worktree_client(
        &fixture.backend,
        session,
        project.clone(),
        ProjectAnswer::Updated(Box::new(worktree.clone())),
        Rc::clone(&sent),
    );
    let reported = run(
        &mut client,
        &[
            "project",
            "worktree",
            "get",
            &session_text,
            "--task",
            &task_text,
        ],
    );
    assert_eq!(reported.code, exit::OK, "{}", reported.stderr);
    assert_eq!(
        reported.stdout,
        format!(
            "worktree wt-1 repo\n\
             task {task}\n\
             project {project}\n\
             owner {owner}\n\
             child {child}\n\
             parent-repository {parent_repository}\n\
             child-repository {child_repository}\n\
             branch loom/test\n\
             parent-revision {base}\n\
             child-revision {result_revision}\n\
             integrated-revision {integrated_revision}\n\
             status ready\n\
             conflict src/lib.rs\n\
             conflict README.md\n\
             cleanup discard_changes\n\
             note {note}\n",
            task = worktree.task_id,
            project = worktree.project_id,
            owner = worktree.parent_session_id,
            child = worktree.child_session_id,
            parent_repository = worktree.parent_repository_id,
            child_repository = worktree.child_repository_id,
            base = worktree.base_revision,
            note = worktree.error.clone().unwrap_or_default(),
        )
    );

    // The record is reported from the snapshot alone, so nothing opens the
    // checkout.
    assert!(review_requests(&sent).is_empty());
    assert!(integrate_requests(&sent).is_empty());

    let payload = run(
        &mut client,
        &[
            "project",
            "worktree",
            "get",
            &session_text,
            "--task",
            &task_text,
            "--json",
        ],
    );
    assert_eq!(payload.code, exit::OK, "{}", payload.stderr);
    let envelope = json_envelope(&payload);
    assert_eq!(envelope["verb"], "project worktree get");
    assert_eq!(envelope["data"]["session_id"], session_text);
    assert_eq!(envelope["data"]["task_id"], task_text);
    assert_eq!(envelope["data"]["worktree"]["status"], "ready");
    assert_eq!(
        envelope["data"]["worktree"]["conflict_paths"][1],
        "README.md"
    );
    assert_eq!(
        envelope["data"]["worktree"]["cleanup_disposition"],
        "discard_changes"
    );
    drop(client);

    // A bare record states the absent revisions and disposition as `-`.
    let mut bare = fake_worktree(session, child, "wt-1", "repo");
    bare.task_id = task;
    let mut bare_client = worktree_client(
        &fixture.backend,
        session,
        fake_project(session, &[session], vec![bare.clone()]),
        ProjectAnswer::Updated(Box::new(bare.clone())),
        Rc::new(RefCell::new(Vec::new())),
    );
    let bare_outcome = run(
        &mut bare_client,
        &[
            "project",
            "worktree",
            "get",
            &session_text,
            "--task",
            &task_text,
        ],
    );
    assert_eq!(bare_outcome.code, exit::OK, "{}", bare_outcome.stderr);
    assert_eq!(
        bare_outcome.stdout,
        format!(
            "worktree wt-1 repo\n\
             task {task}\n\
             project {project}\n\
             owner {owner}\n\
             child {child}\n\
             parent-repository {parent_repository}\n\
             child-repository {child_repository}\n\
             branch loom/test\n\
             parent-revision {base}\n\
             child-revision -\n\
             integrated-revision -\n\
             status ready\n\
             cleanup -\n",
            task = bare.task_id,
            project = bare.project_id,
            owner = bare.parent_session_id,
            child = bare.child_session_id,
            parent_repository = bare.parent_repository_id,
            child_repository = bare.child_repository_id,
            base = bare.base_revision,
        )
    );
    drop(bare_client);

    // A task without a record is a usage error after the snapshot, before any
    // other request.
    let missing_sent = Rc::new(RefCell::new(Vec::new()));
    let mut missing = worktree_client(
        &fixture.backend,
        session,
        fake_project(session, &[session], Vec::new()),
        ProjectAnswer::Updated(Box::new(worktree.clone())),
        Rc::clone(&missing_sent),
    );
    let refused = run(
        &mut missing,
        &[
            "project",
            "worktree",
            "get",
            &session_text,
            "--task",
            &task_text,
        ],
    );
    assert_eq!(refused.code, exit::USAGE, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("no project worktree is recorded"),
        "{}",
        refused.stderr
    );
    assert_eq!(
        missing_sent.borrow().len(),
        2,
        "a refused get stops after the snapshot"
    );
    drop(missing);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn project_worktree_diff_reports_the_worker_review() {
    let (fixture, directory) = persistent_fixture("worktree-diff");
    let session = fixture.session.id;
    let child = AgentSessionId::new();
    let task = TaskId::new();
    let mut worktree = fake_worktree(session, child, "wt-1", "repo");
    worktree.task_id = task;
    let project = fake_project(session, &[session], vec![worktree.clone()]);
    let status = fake_status();
    let diff = fake_diff();
    let session_text = session.to_string();
    let task_text = task.to_string();

    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut client = worktree_client(
        &fixture.backend,
        session,
        project.clone(),
        review_answer(&worktree, &status, &diff),
        Rc::clone(&sent),
    );
    let reviewed = run(
        &mut client,
        &[
            "project",
            "worktree",
            "diff",
            &session_text,
            "--task",
            &task_text,
        ],
    );
    assert_eq!(reviewed.code, exit::OK, "{}", reviewed.stderr);
    assert_eq!(
        reviewed.stdout,
        format!(
            "worktree wt-1 repo\n\
             branch loom/test\n\
             head {head}\n\
             parent-revision {base}\n\
             status ready\n\
             diffstat 2 2 1\n\
             changed modified src/lib.rs\n\
             changed deleted README.md\n\
             diff context fn main() {{\n\
             diff added \\tprintln!(\"hi\");\n\
             diff added let value = 1;\n\
             diff removed old();\n",
            head = status.head.clone().unwrap_or_default(),
            base = worktree.base_revision,
        )
    );

    // The review request carries the record's own project and manager.
    assert_eq!(
        review_requests(&sent),
        vec![(worktree.project_id, session, task)]
    );

    let payload = run(
        &mut client,
        &[
            "project",
            "worktree",
            "diff",
            &session_text,
            "--task",
            &task_text,
            "--json",
        ],
    );
    assert_eq!(payload.code, exit::OK, "{}", payload.stderr);
    let envelope = json_envelope(&payload);
    assert_eq!(envelope["verb"], "project worktree diff");
    assert_eq!(envelope["data"]["task_id"], task_text);
    assert_eq!(envelope["data"]["worktree"]["worktree_name"], "wt-1");
    assert_eq!(envelope["data"]["status"]["branch"], "loom/test");
    assert_eq!(
        envelope["data"]["diffstat"],
        serde_json::json!({"files": 2, "added": 2, "removed": 1})
    );
    assert_eq!(envelope["data"]["changed_paths"][0]["path"], "src/lib.rs");
    assert_eq!(envelope["data"]["changed_paths"][0]["status"], "modified");
    assert_eq!(envelope["data"]["changed_paths"][1]["status"], "deleted");
    assert_eq!(envelope["data"]["changed_paths"][1]["conflicted"], true);
    assert_eq!(
        envelope["data"]["diff"]["hunks"][0]["lines"]
            .as_array()
            .map(Vec::len),
        Some(4)
    );
    drop(client);

    // The markers say what the worker's bound did, each reachable on its own.
    for (case, marker) in [
        (
            GitDiff {
                binary: true,
                hunks: Vec::new(),
                ..fake_diff()
            },
            "diff binary\n",
        ),
        (
            GitDiff {
                truncated: true,
                ..fake_diff()
            },
            "diff truncated\n",
        ),
        (
            GitDiff {
                hunks: Vec::new(),
                ..fake_diff()
            },
            "diff none\n",
        ),
    ] {
        let mut bounded = worktree_client(
            &fixture.backend,
            session,
            project.clone(),
            review_answer(&worktree, &status, &case),
            Rc::new(RefCell::new(Vec::new())),
        );
        let outcome = run(
            &mut bounded,
            &[
                "project",
                "worktree",
                "diff",
                &session_text,
                "--task",
                &task_text,
            ],
        );
        assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
        assert!(outcome.stdout.contains(marker), "{}", outcome.stdout);
    }

    // A task without a record is refused before the review request.
    let missing_sent = Rc::new(RefCell::new(Vec::new()));
    let mut missing = worktree_client(
        &fixture.backend,
        session,
        fake_project(session, &[session], Vec::new()),
        review_answer(&worktree, &status, &diff),
        Rc::clone(&missing_sent),
    );
    let refused = run(
        &mut missing,
        &[
            "project",
            "worktree",
            "diff",
            &session_text,
            "--task",
            &task_text,
        ],
    );
    assert_eq!(refused.code, exit::USAGE, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("no project worktree is recorded"),
        "{}",
        refused.stderr
    );
    assert!(review_requests(&missing_sent).is_empty());
    drop(missing);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn project_worktree_integrate_sends_one_request_and_never_retries_a_conflict() {
    let (fixture, directory) = persistent_fixture("worktree-integrate");
    let session = fixture.session.id;
    let child = AgentSessionId::new();
    let task = TaskId::new();
    let result_revision = "a".repeat(40);
    let mut worktree = fake_worktree(session, child, "wt-1", "repo");
    worktree.task_id = task;
    let project = fake_project(session, &[session], vec![worktree.clone()]);
    let mut integrated = worktree.clone();
    integrated.status = ProjectWorktreeStatus::Integrated;
    integrated.result_revision = Some(result_revision.clone());
    integrated.integrated_revision = Some(result_revision.clone());
    let session_text = session.to_string();
    let task_text = task.to_string();

    // Without the flag the request expects the revision the checkout and the
    // review were created from.
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut client = worktree_client(
        &fixture.backend,
        session,
        project.clone(),
        ProjectAnswer::Updated(Box::new(integrated.clone())),
        Rc::clone(&sent),
    );
    let outcome = run(
        &mut client,
        &[
            "project",
            "worktree",
            "integrate",
            &session_text,
            "--task",
            &task_text,
        ],
    );
    assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!(
            "integrated worktree wt-1 repo\n\
             child-revision {result_revision}\n\
             integrated-revision {result_revision}\n"
        )
    );
    assert_eq!(
        integrate_requests(&sent),
        vec![(
            worktree.project_id,
            session,
            task,
            worktree.base_revision.clone(),
        )]
    );
    drop(client);

    // The flag replaces the record's base revision, and the payload reports the
    // revision it was accepted against.
    let expected = "d".repeat(40);
    let flagged_sent = Rc::new(RefCell::new(Vec::new()));
    let mut flagged = worktree_client(
        &fixture.backend,
        session,
        project.clone(),
        ProjectAnswer::Updated(Box::new(integrated.clone())),
        Rc::clone(&flagged_sent),
    );
    let payload = run(
        &mut flagged,
        &[
            "project",
            "worktree",
            "integrate",
            &session_text,
            "--task",
            &task_text,
            "--expected-parent-revision",
            &expected,
            "--json",
        ],
    );
    assert_eq!(payload.code, exit::OK, "{}", payload.stderr);
    let envelope = json_envelope(&payload);
    assert_eq!(envelope["verb"], "project worktree integrate");
    assert_eq!(envelope["data"]["expected_parent_revision"], expected);
    assert_eq!(envelope["data"]["worktree"]["status"], "integrated");
    assert_eq!(
        integrate_requests(&flagged_sent),
        vec![(worktree.project_id, session, task, expected.clone())]
    );
    drop(flagged);

    // A conflict is reported as the failure it is, after exactly one request.
    let conflict_sent = Rc::new(RefCell::new(Vec::new()));
    let mut conflict = worktree_client(
        &fixture.backend,
        session,
        project.clone(),
        ProjectAnswer::Refused(loom_core::LoomError::new(
            loom_core::ErrorCode::Conflict,
            "the parent moved past the expected revision; conflicting paths: src/lib.rs",
            false,
        )),
        Rc::clone(&conflict_sent),
    );
    let refused = run(
        &mut conflict,
        &[
            "project",
            "worktree",
            "integrate",
            &session_text,
            "--task",
            &task_text,
        ],
    );
    assert_eq!(refused.code, exit::INTERNAL, "{}", refused.stderr);
    assert!(refused.stderr.contains("conflict"), "{}", refused.stderr);
    assert!(
        refused.stderr.contains("conflicting paths: src/lib.rs"),
        "{}",
        refused.stderr
    );
    assert_eq!(
        integrate_requests(&conflict_sent).len(),
        1,
        "a conflict is never retried"
    );
    drop(conflict);

    // A task without a record is refused before the integration request.
    let missing_sent = Rc::new(RefCell::new(Vec::new()));
    let mut missing = worktree_client(
        &fixture.backend,
        session,
        fake_project(session, &[session], Vec::new()),
        ProjectAnswer::Updated(Box::new(integrated.clone())),
        Rc::clone(&missing_sent),
    );
    let refused = run(
        &mut missing,
        &[
            "project",
            "worktree",
            "integrate",
            &session_text,
            "--task",
            &task_text,
        ],
    );
    assert_eq!(refused.code, exit::USAGE, "{}", refused.stderr);
    assert!(
        refused.stderr.contains("no project worktree is recorded"),
        "{}",
        refused.stderr
    );
    assert!(integrate_requests(&missing_sent).is_empty());
    drop(missing);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn project_worktree_integrate_answers_a_repeated_key_the_same_way() {
    let (fixture, directory) = persistent_fixture("worktree-integrate-replay");
    let session = fixture.session.id;
    let task = TaskId::new();
    let result_revision = "a".repeat(40);
    let mut worktree = fake_worktree(session, AgentSessionId::new(), "wt-1", "repo");
    worktree.task_id = task;
    let project = fake_project(session, &[session], vec![worktree.clone()]);
    let mut integrated = worktree.clone();
    integrated.status = ProjectWorktreeStatus::Integrated;
    integrated.result_revision = Some(result_revision.clone());
    integrated.integrated_revision = Some(result_revision);
    // Every integration request and snapshot pre-read the verb sent, by the id
    // each was sent under.
    let keys = Rc::new(RefCell::new(Vec::new()));
    let reads = Rc::new(RefCell::new(Vec::new()));
    let recorded = Rc::clone(&keys);
    let recorded_reads = Rc::clone(&reads);
    // A worker answers a repeated key from its cache and says so with
    // `replayed`, which the test sets on the second integration answer.
    let answered = Rc::new(Cell::new(0usize));
    let mut client = Wrapped::new(InProcessClient::new(&fixture.backend))
        .before(move |envelope| match &envelope.request {
            ClientRequest::Project(ProjectRequest::IntegrateProjectChild { .. }) => {
                recorded.borrow_mut().push(envelope.request_id);
            }
            ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession { .. }) => {
                recorded_reads.borrow_mut().push(envelope.request_id);
            }
            _ => {}
        })
        .after(move |request, response| match request {
            ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession { session_id })
                if *session_id == session =>
            {
                response.result = Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshot(
                    project.clone(),
                )));
            }
            ClientRequest::Project(ProjectRequest::IntegrateProjectChild { .. }) => {
                response.result = Ok(ServerResponse::Project(
                    ProjectResponse::ProjectChildWorktreeUpdated(Box::new(integrated.clone())),
                ));
                let count = answered.get() + 1;
                answered.set(count);
                response.replayed = count > 1;
            }
            _ => {}
        });
    let session_text = session.to_string();
    let task_text = task.to_string();
    let request_id = RequestId::new().to_string();
    let arguments = [
        "project",
        "worktree",
        "integrate",
        "--json",
        &session_text,
        "--task",
        &task_text,
        "--request-id",
        &request_id,
    ];

    let first = run(&mut client, &arguments);
    assert_eq!(first.code, exit::OK, "{}", first.stderr);
    let first_envelope = json_envelope(&first);
    assert_eq!(first_envelope["verb"], "project worktree integrate");
    assert_eq!(first_envelope["data"]["worktree"]["status"], "integrated");
    assert_eq!(first_envelope["replayed"], false);

    // A repeated key sends the integration under the same id, so a worker that
    // already answered it replays that answer instead of fast-forwarding the
    // parent a second time. Both the snapshot and the integration answer are the
    // test's own here, because a git-backed project with a terminal delegated
    // task is what only the server's project tests build; the archive and delete
    // replay tests cover the worker's cache itself.
    let replay = run(&mut client, &arguments);
    assert_eq!(replay.code, exit::OK, "{}", replay.stderr);
    let replay_envelope = json_envelope(&replay);
    assert_eq!(
        replay_envelope["data"], first_envelope["data"],
        "the replay repeats the first answer instead of integrating again"
    );
    assert_eq!(
        replay_envelope["replayed"], true,
        "a cache hit is reported as a replay"
    );
    let key = request_id.parse::<RequestId>().unwrap();
    assert_eq!(
        *keys.borrow(),
        vec![key, key],
        "both integration requests carry the caller's key"
    );
    assert!(
        reads.borrow().iter().all(|read| *read != key),
        "the snapshot pre-read never carries the key"
    );

    drop(client);
    close_persistent_fixture(fixture, directory);
}
// 10. The project verbs: the hierarchy, tasks, children, messages, and child
// control.

/// The moment every synthetic record is stamped with, so a projection built
/// from them is stable across runs.
fn synthetic_time() -> Timestamp {
    Timestamp::from_unix_millis(1_760_000_000_000)
}

/// The project a `project` verb test drives: a root, two direct children, a
/// completed task, a blocked task whose second dependency the snapshot does not
/// carry, one child parked on an approval, one parked on a question, and two
/// ordered messages.
///
/// `create_project_child` is `pub(crate)` in `loom-server`, so a hierarchy is
/// only ever produced here by rewriting the answers of the project and session
/// reads with [`Wrapped`].
struct SyntheticProject {
    snapshot: ProjectSnapshot,
    root: AgentSessionId,
    first: AgentSessionId,
    second: AgentSessionId,
    completed: TaskId,
    blocked: TaskId,
    missing: TaskId,
    approval: ToolCallId,
    question: String,
    first_run: RunId,
    second_run: RunId,
    controlled_run: RunId,
    messages: Vec<AgentMessageRecord>,
    next: Option<u64>,
}

impl SyntheticProject {
    /// The session ids the synthetic snapshot carries.
    fn members(&self) -> Vec<AgentSessionId> {
        self.snapshot
            .agents
            .iter()
            .map(|agent| agent.session_id)
            .collect()
    }

    /// The session metadata projection of one member: the two seeded children
    /// are parked on a blocking state, and every other member is idle.
    fn projection(&self, session_id: AgentSessionId) -> AgentSessionSnapshotProjection {
        let (state, blocking) = if session_id == self.first {
            (
                AgentSessionState::AwaitingApproval,
                AgentRunState::AwaitingApproval,
            )
        } else if session_id == self.second {
            (AgentSessionState::NeedsInput, AgentRunState::NeedsInput)
        } else {
            return AgentSessionSnapshotProjection {
                session: self.session(session_id, AgentSessionState::Idle),
                active_run: None,
                latest_sequence: EventSequence::default(),
                approval_policy: ApprovalPolicy::default(),
                auto_approve_actions: true,
            };
        };
        let run_id = if session_id == self.first {
            self.first_run
        } else {
            self.second_run
        };
        let pending_approval = (session_id == self.first).then(|| ToolCall {
            id: self.approval,
            name: "fs.write".to_owned(),
            arguments: serde_json::json!({ "path": "src/lib.rs" }),
        });
        let pending_input = (session_id == self.second).then(|| self.question.clone());
        AgentSessionSnapshotProjection {
            session: self.session(session_id, state),
            active_run: Some(AgentRunSnapshotProjection {
                run: self.run(session_id, run_id, blocking),
                plan: Vec::new(),
                plan_progress: Default::default(),
                messages: Vec::new(),
                pending_approval,
                pending_input,
                usage: Default::default(),
                activities: Vec::new(),
                message_timeline_ordinals: Vec::new(),
            }),
            latest_sequence: EventSequence::default(),
            approval_policy: ApprovalPolicy::default(),
            auto_approve_actions: true,
        }
    }

    fn session(
        &self,
        session_id: AgentSessionId,
        state: AgentSessionState,
    ) -> AgentSessionSnapshot {
        AgentSessionSnapshot {
            id: session_id,
            workspace_id: WorkspaceId::new(),
            name: format!("child {session_id}"),
            goal: None,
            state,
            created_at: synthetic_time(),
            updated_at: synthetic_time(),
            title_source: Default::default(),
            intended_model: None,
            intended_thinking: None,
        }
    }

    fn run(
        &self,
        session_id: AgentSessionId,
        run_id: RunId,
        state: AgentRunState,
    ) -> AgentRunSnapshot {
        AgentRunSnapshot {
            id: run_id,
            attempt_id: RunAttemptId::new(),
            control_revision: 0,
            session_id,
            task: "delegate the work".to_owned(),
            model: ModelId::new("deterministic/demo"),
            thinking: None,
            state,
            started_at: synthetic_time(),
            updated_at: synthetic_time(),
            completed_at: None,
            summary: None,
            evidence: Vec::new(),
            approval_policy: None,
            jev: None,
        }
    }

    /// The task a successful control answers with: the blocked task, now
    /// running, with a paused run.
    fn controlled_task(&self) -> DelegatedTaskRecord {
        let mut task = self.snapshot.tasks[1].clone();
        task.status = DelegatedTaskStatus::Running;
        task
    }

    fn controlled_run_snapshot(&self) -> AgentRunSnapshot {
        self.run(self.second, self.controlled_run, AgentRunState::Paused)
    }
}

fn synthetic_project() -> SyntheticProject {
    let root = AgentSessionId::new();
    let first = AgentSessionId::new();
    let second = AgentSessionId::new();
    let project_id = ProjectId::from_uuid(*root.as_uuid());
    let completed = TaskId::new();
    let blocked = TaskId::new();
    let missing = TaskId::new();
    let approval = ToolCallId::new();
    let first_run = RunId::new();
    let second_run = RunId::new();
    let controlled_run = RunId::new();
    let question = "which migration should land first?".to_owned();
    let timestamp = synthetic_time();
    let agent = |session_id, parent_session_id, depth, state, task_summary: Option<&str>| {
        ProjectAgentRecord {
            session_id,
            project_id,
            parent_session_id,
            depth,
            state,
            task_summary: task_summary.map(str::to_owned),
            output_cursor: EventSequence::default(),
            updated_at: timestamp,
        }
    };
    let task = |task_id, target_session_id, intent: &str, dependencies: Vec<TaskId>, status| {
        DelegatedTaskRecord {
            task_id,
            project_id,
            requester_session_id: root,
            target_session_id,
            child_name: "child".to_owned(),
            intent: intent.to_owned(),
            model_id: "deterministic/demo".to_owned(),
            thinking: None,
            context_references: Vec::new(),
            dependencies,
            code_change: false,
            permissions: ProjectAgentPermissions::default(),
            status,
            created_at: timestamp,
            updated_at: timestamp,
        }
    };
    let message =
        |project_sequence, task_id, sender_session_id, target_session_id, kind, body: &str| {
            AgentMessageRecord {
                message_id: AgentMessageId::new(),
                project_id,
                task_id,
                sender_session_id,
                target_session_id,
                kind,
                project_sequence,
                accepted_at: timestamp,
                body: body.to_owned(),
            }
        };
    SyntheticProject {
        snapshot: ProjectSnapshot {
            project_id,
            root_session_id: root,
            parent_project_id: None,
            agents: vec![
                agent(root, None, 1, AgentSessionState::Executing, None),
                agent(
                    first,
                    Some(root),
                    2,
                    AgentSessionState::AwaitingApproval,
                    Some("review the schema"),
                ),
                agent(second, Some(root), 2, AgentSessionState::NeedsInput, None),
            ],
            tasks: vec![
                task(
                    completed,
                    first,
                    "review the schema",
                    Vec::new(),
                    DelegatedTaskStatus::Completed,
                ),
                task(
                    blocked,
                    second,
                    "land the migration",
                    vec![completed, missing],
                    DelegatedTaskStatus::Blocked,
                ),
            ],
            worktrees: Vec::new(),
        },
        root,
        first,
        second,
        completed,
        blocked,
        missing,
        approval,
        question,
        first_run,
        second_run,
        controlled_run,
        messages: vec![
            message(
                3,
                Some(completed),
                root,
                first,
                AgentMessageKind::Direction,
                "review the schema",
            ),
            message(
                4,
                None,
                first,
                root,
                AgentMessageKind::Result,
                "the schema is consistent\nand ready",
            ),
        ],
        next: None,
    }
}

/// A project root with one direct child that has no task record and no run,
/// which the text projection prints as `-`.
fn sparse_project() -> (SyntheticProject, AgentSessionId) {
    let mut project = synthetic_project();
    let child = AgentSessionId::new();
    project.snapshot.agents.truncate(1);
    project.snapshot.agents.push(ProjectAgentRecord {
        session_id: child,
        project_id: project.snapshot.project_id,
        parent_session_id: Some(project.root),
        depth: 2,
        state: AgentSessionState::Idle,
        task_summary: None,
        output_cursor: EventSequence::default(),
        updated_at: synthetic_time(),
    });
    project.snapshot.tasks.clear();
    project.snapshot.worktrees.clear();
    project.messages.clear();
    (project, child)
}

/// Answers every project read and child metadata read from the synthetic
/// project, so the verbs run against an authoritative snapshot that no
/// in-process worker can create.
fn with_synthetic_project(
    client: Wrapped<InProcessClient>,
    project: SyntheticProject,
) -> Wrapped<InProcessClient> {
    client.after(move |request, response| match request {
        ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession { session_id })
            if project.members().contains(session_id) =>
        {
            response.result = Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshot(
                project.snapshot.clone(),
            )));
        }
        ClientRequest::Session(SessionRequest::GetAgentSessionSnapshotMetadata {
            session_id,
            ..
        }) if project.members().contains(session_id) => {
            response.result = Ok(ServerResponse::Session(
                SessionResponse::AgentSessionSnapshot(Box::new(project.projection(*session_id))),
            ));
        }
        ClientRequest::Project(ProjectRequest::ListProjectAgentMessages { .. }) => {
            response.result = Ok(ServerResponse::Project(
                ProjectResponse::ProjectAgentMessages {
                    messages: project.messages.clone(),
                    next_after_project_sequence: project.next,
                },
            ));
        }
        ClientRequest::Project(ProjectRequest::ControlProjectChild { .. }) => {
            response.result = Ok(ServerResponse::Project(
                ProjectResponse::ProjectChildControlled {
                    task: Box::new(project.controlled_task()),
                    run: Some(Box::new(project.controlled_run_snapshot())),
                },
            ));
        }
        _ => {}
    })
}

#[test]
fn project_get_and_tree_print_the_hierarchy() {
    let fixture = fixture();
    let project = synthetic_project();
    let (root, first, second) = (project.root, project.first, project.second);
    let project_id = project.snapshot.project_id;
    let mut client = with_synthetic_project(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        project,
    );
    let root_text = root.to_string();

    let get = run(&mut client, &["project", "get", &root_text]);
    assert_eq!(get.code, exit::OK, "{}", get.stderr);
    assert_eq!(
        get.stdout,
        format!(
            "project {project_id} root {root} parent -\n\
             agent {root} executing depth 1 parent -\n\
             agent {first} awaiting_approval depth 2 parent {root}\n\
             agent {second} needs_input depth 2 parent {root}\n"
        )
    );

    // Every member id addresses the same project.
    let from_child = run(&mut client, &["project", "get", &first.to_string()]);
    assert_eq!(from_child.stdout, get.stdout);

    let tree = run(&mut client, &["project", "tree", &root_text]);
    assert_eq!(tree.code, exit::OK, "{}", tree.stderr);
    assert_eq!(
        tree.stdout,
        format!(
            "project {project_id} root {root} parent -\n{root} executing -\n  {first} awaiting_approval review the schema\n  {second} needs_input -\n"
        )
    );

    // Both reads report the snapshot itself under `--json`.
    let as_json = run(&mut client, &["project", "get", &root_text, "--json"]);
    let envelope = json_envelope(&as_json);
    assert_eq!(envelope["verb"], "project get");
    assert_eq!(envelope["data"]["project_id"], project_id.to_string());
    assert_eq!(envelope["data"]["root_session_id"], root.to_string());
    assert_eq!(
        envelope["data"]["parent_project_id"],
        serde_json::Value::Null
    );
    let agents = envelope["data"]["agents"].as_array().expect("agents");
    assert_eq!(agents.len(), 3);
    assert_eq!(agents[1]["session_id"], first.to_string());
    assert_eq!(agents[1]["depth"], 2);

    let tree_json = run(&mut client, &["project", "tree", &root_text, "--json"]);
    let tree_envelope = json_envelope(&tree_json);
    assert_eq!(tree_envelope["verb"], "project tree");
    assert_eq!(tree_envelope["data"], envelope["data"]);
}

#[test]
fn project_tree_walks_from_the_root_in_sibling_order() {
    let fixture = fixture();
    let mut project = synthetic_project();
    // The snapshot order is deliberately not the hierarchy order, so a tree that
    // simply echoed the snapshot would print the child before its parent.
    project.snapshot.agents.swap(0, 1);
    let (root, first, second) = (project.root, project.first, project.second);
    let project_id = project.snapshot.project_id;
    let mut client = with_synthetic_project(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        project,
    );
    let root_text = root.to_string();

    let tree = run(&mut client, &["project", "tree", &root_text]);
    assert_eq!(
        tree.stdout,
        format!(
            "project {project_id} root {root} parent -\n{root} executing -\n  {first} awaiting_approval review the schema\n  {second} needs_input -\n"
        )
    );

    // `get` still prints the snapshot order it was given.
    let get = run(&mut client, &["project", "get", &root_text]);
    let first_line = format!("agent {first} awaiting_approval depth 2 parent {root}");
    assert_eq!(get.stdout.lines().nth(1), Some(first_line.as_str()));
}

#[test]
fn project_tree_falls_back_to_snapshot_order_for_an_orphan() {
    let fixture = fixture();
    let mut project = synthetic_project();
    // A member whose parent is not in the snapshot cannot be reached by the
    // walk, so every member is printed in snapshot order instead.
    let orphan = AgentSessionId::new();
    project.snapshot.agents.push(ProjectAgentRecord {
        session_id: orphan,
        project_id: project.snapshot.project_id,
        parent_session_id: Some(AgentSessionId::new()),
        depth: 3,
        state: AgentSessionState::Idle,
        task_summary: Some("stranded".to_owned()),
        output_cursor: EventSequence::default(),
        updated_at: synthetic_time(),
    });
    let (root, first, second) = (project.root, project.first, project.second);
    let project_id = project.snapshot.project_id;
    let mut client = with_synthetic_project(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        project,
    );

    let tree = run(&mut client, &["project", "tree", &root.to_string()]);
    assert_eq!(tree.code, exit::OK, "{}", tree.stderr);
    assert_eq!(
        tree.stdout,
        format!(
            "project {project_id} root {root} parent -\n{root} executing -\n  {first} awaiting_approval review the schema\n  {second} needs_input -\n    {orphan} idle stranded\n"
        )
    );
}

#[test]
fn project_tasks_report_status_dependencies_and_intent() {
    let fixture = fixture();
    let project = synthetic_project();
    let (root, first, second) = (project.root, project.first, project.second);
    let (completed, blocked, missing) = (project.completed, project.blocked, project.missing);
    let project_id = project.snapshot.project_id;
    let mut client = with_synthetic_project(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        project,
    );

    let tasks = run(&mut client, &["project", "tasks", &root.to_string()]);
    assert_eq!(tasks.code, exit::OK, "{}", tasks.stderr);
    assert_eq!(
        tasks.stdout,
        format!(
            "project {project_id} tasks 2\n\
             task {completed} completed owner {root} target {first} model deterministic/demo code false blocked-by - intent review the schema\n\
             task {blocked} blocked owner {root} target {second} model deterministic/demo code false blocked-by {missing} intent land the migration\n"
        )
    );

    let as_json = run(
        &mut client,
        &["project", "tasks", &root.to_string(), "--json"],
    );
    let envelope = json_envelope(&as_json);
    assert_eq!(envelope["verb"], "project tasks");
    assert_eq!(envelope["data"]["project_id"], project_id.to_string());
    assert_eq!(
        envelope["data"]["tasks"][0]["task_id"],
        completed.to_string()
    );
    assert_eq!(envelope["data"]["tasks"][0]["status"], "completed");
    assert_eq!(envelope["data"]["tasks"][1]["status"], "blocked");
    assert_eq!(
        envelope["data"]["tasks"][1]["dependencies"],
        serde_json::json!([completed.to_string(), missing.to_string()])
    );
}

#[test]
fn project_tree_escapes_a_task_summary_onto_one_line() {
    let fixture = fixture();
    let mut project = synthetic_project();
    project.snapshot.agents[1].task_summary = Some("review the schema\nand ready".to_owned());
    let (root, first, second) = (project.root, project.first, project.second);
    let project_id = project.snapshot.project_id;
    let mut client = with_synthetic_project(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        project,
    );

    let tree = run(&mut client, &["project", "tree", &root.to_string()]);
    assert_eq!(tree.code, exit::OK, "{}", tree.stderr);
    assert_eq!(
        tree.stdout,
        format!(
            "project {project_id} root {root} parent -\n{root} executing -\n  {first} awaiting_approval review the schema\\nand ready\n  {second} needs_input -\n"
        )
    );
    // The escaped summary keeps one member on one physical line.
    assert_eq!(tree.stdout.lines().count(), 4);
}

#[test]
fn project_tasks_bound_an_over_budget_intent() {
    let fixture = fixture();
    let mut project = synthetic_project();
    let long = "a".repeat(5000);
    project.snapshot.tasks[0].intent = long.clone();
    let (root, first, second) = (project.root, project.first, project.second);
    let (completed, blocked, missing) = (project.completed, project.blocked, project.missing);
    let project_id = project.snapshot.project_id;
    let mut client = with_synthetic_project(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        project,
    );

    let tasks = run(&mut client, &["project", "tasks", &root.to_string()]);
    assert_eq!(tasks.code, exit::OK, "{}", tasks.stderr);
    // 5000 bytes over a 4096-byte budget keeps 2048 bytes at each end and drops
    // the 904 in between, and the line stays on one physical line.
    assert_eq!(
        tasks.stdout,
        format!(
            "project {project_id} tasks 2\n\
             task {completed} completed owner {root} target {first} model deterministic/demo code false blocked-by - intent {}[... 904 bytes omitted ...]{}\n\
             task {blocked} blocked owner {root} target {second} model deterministic/demo code false blocked-by {missing} intent land the migration\n",
            &long[..2048],
            &long[5000 - 2048..],
        )
    );
    assert_eq!(tasks.stdout.lines().count(), 3);
}

#[test]
fn project_children_report_task_run_and_blocking_state() {
    let fixture = fixture();
    let project = synthetic_project();
    let (root, first, second) = (project.root, project.first, project.second);
    let (completed, blocked, question) =
        (project.completed, project.blocked, project.question.clone());
    let (first_run, second_run, approval) =
        (project.first_run, project.second_run, project.approval);
    let project_id = project.snapshot.project_id;
    let mut client = with_synthetic_project(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        project,
    );

    let children = run(&mut client, &["project", "children", &root.to_string()]);
    assert_eq!(children.code, exit::OK, "{}", children.stderr);
    assert_eq!(
        children.stdout,
        format!(
            "project {project_id} children 2\n\
             child {first} task {completed} completed session awaiting_approval run {first_run} awaiting_approval approval {approval} question -\n\
             child {second} task {blocked} blocked session needs_input run {second_run} needs_input approval - question {question}\n"
        )
    );

    // Only direct children are listed, so a child with no children of its own
    // reports none.
    let nested = run(&mut client, &["project", "children", &first.to_string()]);
    assert_eq!(nested.stdout, format!("project {project_id} children 0\n"));

    let as_json = run(
        &mut client,
        &["project", "children", &root.to_string(), "--json"],
    );
    let envelope = json_envelope(&as_json);
    assert_eq!(envelope["verb"], "project children");
    assert_eq!(envelope["data"]["count"], 2);
    assert_eq!(
        envelope["data"]["children"][0]["agent"]["session_id"],
        first.to_string()
    );
    assert_eq!(
        envelope["data"]["children"][0]["task"]["task_id"],
        completed.to_string()
    );
    assert_eq!(
        envelope["data"]["children"][0]["run"]["id"],
        first_run.to_string()
    );
    assert_eq!(
        envelope["data"]["children"][0]["run"]["state"],
        "awaiting_approval"
    );
    assert_eq!(
        envelope["data"]["children"][1]["run"]["state"],
        "needs_input"
    );
}

#[test]
fn project_children_print_an_absent_task_and_run_as_dash() {
    let fixture = fixture();
    let (project, child) = sparse_project();
    let root = project.root;
    let project_id = project.snapshot.project_id;
    let mut client = with_synthetic_project(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        project,
    );

    let children = run(&mut client, &["project", "children", &root.to_string()]);
    assert_eq!(children.code, exit::OK, "{}", children.stderr);
    assert_eq!(
        children.stdout,
        format!(
            "project {project_id} children 1\n\
             child {child} task - - session idle run - - approval - question -\n"
        )
    );

    let as_json = run(
        &mut client,
        &["project", "children", &root.to_string(), "--json"],
    );
    let envelope = json_envelope(&as_json);
    assert_eq!(envelope["data"]["count"], 1);
    assert_eq!(
        envelope["data"]["children"][0]["agent"]["session_id"],
        child.to_string()
    );
    assert_eq!(
        envelope["data"]["children"][0]["task"],
        serde_json::Value::Null
    );
    assert_eq!(
        envelope["data"]["children"][0]["run"],
        serde_json::Value::Null
    );
}

#[test]
fn project_messages_page_the_history() {
    let fixture = fixture();
    let project = synthetic_project();
    let (root, first, completed) = (project.root, project.first, project.completed);
    let project_id = project.snapshot.project_id;
    let captured = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = std::rc::Rc::clone(&captured);
    let client = Wrapped::new(InProcessClient::new(&fixture.backend)).before(move |envelope| {
        sink.borrow_mut().push(envelope.request.clone());
    });
    let mut client = with_synthetic_project(client, project);
    let root_text = root.to_string();

    let page = run(&mut client, &["project", "messages", &root_text]);
    assert_eq!(page.code, exit::OK, "{}", page.stderr);
    assert_eq!(
        page.stdout,
        format!(
            "project {project_id} messages 2\n\
             message 3 direction from {root} to {first} task {completed} review the schema\n\
             message 4 result from {first} to {root} task - the schema is consistent\\nand ready\n"
        )
    );
    // No worker-set continuation means no `next` line.
    assert!(!page.stdout.contains("next "), "{}", page.stdout);

    // The default page asks for the server's order from the start, 100 at a
    // time.
    let default_page = captured
        .borrow()
        .iter()
        .find_map(|request| match request {
            ClientRequest::Project(ProjectRequest::ListProjectAgentMessages {
                project_id,
                session_id,
                after_project_sequence,
                limit,
            }) => Some((*project_id, *session_id, *after_project_sequence, *limit)),
            _ => None,
        })
        .expect("a project message page request");
    assert_eq!(default_page, (project_id, root, None, 100));

    let paged = run(
        &mut client,
        &[
            "project", "messages", &root_text, "--after", "3", "--limit", "2",
        ],
    );
    assert_eq!(paged.code, exit::OK, "{}", paged.stderr);
    let paged_request = captured
        .borrow()
        .iter()
        .rev()
        .find_map(|request| match request {
            ClientRequest::Project(ProjectRequest::ListProjectAgentMessages {
                project_id,
                session_id,
                after_project_sequence,
                limit,
            }) => Some((*project_id, *session_id, *after_project_sequence, *limit)),
            _ => None,
        })
        .expect("a paged message request");
    assert_eq!(paged_request, (project_id, root, Some(3), 2));

    let as_json = run(&mut client, &["project", "messages", &root_text, "--json"]);
    let envelope = json_envelope(&as_json);
    assert_eq!(envelope["verb"], "project messages");
    assert_eq!(envelope["data"]["project_id"], project_id.to_string());
    assert_eq!(envelope["data"]["session_id"], root_text);
    assert_eq!(envelope["data"]["messages"][0]["project_sequence"], 3);
    assert_eq!(envelope["data"]["messages"][0]["kind"], "direction");
    assert_eq!(
        envelope["data"]["messages"][1]["task_id"],
        serde_json::Value::Null
    );
    assert_eq!(
        envelope["data"]["next_after_project_sequence"],
        serde_json::Value::Null
    );
}

#[test]
fn project_messages_print_next_only_when_the_worker_sets_it() {
    let fixture = fixture();
    let mut project = synthetic_project();
    project.next = Some(4);
    let root = project.root;
    let mut client = with_synthetic_project(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        project,
    );
    let root_text = root.to_string();

    let page = run(&mut client, &["project", "messages", &root_text]);
    assert_eq!(page.code, exit::OK, "{}", page.stderr);
    assert_eq!(page.stdout.lines().last(), Some("next 4"));

    let as_json = run(&mut client, &["project", "messages", &root_text, "--json"]);
    let envelope = json_envelope(&as_json);
    assert_eq!(envelope["data"]["next_after_project_sequence"], 4);
}

#[test]
fn project_child_controls_send_the_snapshot_manager() {
    let fixture = fixture();
    let project = synthetic_project();
    let (root, blocked) = (project.root, project.blocked);
    let controlled_run = project.controlled_run;
    let project_id = project.snapshot.project_id;
    let captured = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = std::rc::Rc::clone(&captured);
    let client = Wrapped::new(InProcessClient::new(&fixture.backend)).before(move |envelope| {
        sink.borrow_mut().push(envelope.request.clone());
    });
    let mut client = with_synthetic_project(client, project);
    let root_text = root.to_string();
    let task_text = blocked.to_string();

    for (word, expected) in [
        ("pause", ProjectChildControlAction::Pause),
        ("resume", ProjectChildControlAction::Continue),
        ("interrupt", ProjectChildControlAction::Interrupt),
        ("cancel", ProjectChildControlAction::Cancel),
    ] {
        let outcome = run(
            &mut client,
            &[
                "project",
                "child",
                word,
                &task_text,
                "--session",
                &root_text,
            ],
        );
        assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
        assert_eq!(
            outcome.stdout,
            format!("{word} {blocked} status running run {controlled_run} paused\n")
        );
        let control = captured
            .borrow()
            .iter()
            .rev()
            .find_map(|request| match request {
                ClientRequest::Project(ProjectRequest::ControlProjectChild {
                    project_id,
                    manager_session_id,
                    task_id,
                    action,
                    ..
                }) => Some((*project_id, *manager_session_id, *task_id, *action)),
                _ => None,
            })
            .expect("a control request");
        assert_eq!(control, (project_id, root, blocked, expected));
    }

    let as_json = run(
        &mut client,
        &[
            "project",
            "child",
            "pause",
            &task_text,
            "--session",
            &root_text,
            "--json",
        ],
    );
    let envelope = json_envelope(&as_json);
    assert_eq!(envelope["verb"], "project child pause");
    assert_eq!(envelope["data"]["action"], "pause");
    assert_eq!(envelope["data"]["task"]["task_id"], task_text);
    assert_eq!(envelope["data"]["task"]["status"], "running");
    assert_eq!(envelope["data"]["run"]["id"], controlled_run.to_string());
    assert_eq!(envelope["data"]["run"]["state"], "paused");

    // A task id the project does not name is not found from the snapshot, and
    // no control request is sent for it.
    let before = captured.borrow().len();
    let unknown_task = TaskId::new().to_string();
    let unknown = run(
        &mut client,
        &[
            "project",
            "child",
            "pause",
            &unknown_task,
            "--session",
            &root_text,
        ],
    );
    assert_eq!(unknown.code, exit::GONE, "{}", unknown.stderr);
    assert_eq!(unknown.stdout, "");
    assert!(
        unknown.stderr.contains("delegated task"),
        "{}",
        unknown.stderr
    );
    assert!(
        !captured.borrow()[before..].iter().any(|request| matches!(
            request,
            ClientRequest::Project(ProjectRequest::ControlProjectChild { .. })
        )),
        "no control request is sent for a task the project does not name"
    );
}

#[test]
fn project_send_directs_a_delegated_childs_active_run() {
    let fixture = fixture();
    let (child, run_id, project) = real_delegated_child(&fixture);
    let root = fixture.session.id;
    let child_text = child.to_string();
    let root_text = root.to_string();
    let run_text = run_id.to_string();
    // The revision a client that read the run would direct it against.
    let read_revision = run_revision(&fixture.control, run_id);
    let directs = Rc::new(Cell::new(0usize));
    let carried = Rc::new(RefCell::new(Vec::new()));
    let counted = Rc::clone(&directs);
    let recorded = Rc::clone(&carried);
    let mut client = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        child,
        project,
    )
    .before(move |envelope| {
        if let ClientRequest::Collaboration(CollaborationRequest::DirectAgent {
            expected, ..
        }) = &mut envelope.request
        {
            counted.set(counted.get() + 1);
            // The first direction is deliberately stale, so the worker answers
            // a conflict and the client has to re-read and retry exactly once.
            if counted.get() == 1 {
                expected.action_sequence += 1;
            }
            recorded.borrow_mut().push(*expected);
        }
    });

    // A session that is not the target of a delegated task is a usage error,
    // and it names the verb that lists the children.
    let not_a_child = run(
        &mut client,
        &["project", "send", &root_text, "--text", "go"],
    );
    assert_eq!(not_a_child.code, exit::USAGE, "{}", not_a_child.stderr);
    assert_eq!(not_a_child.stdout, "");
    assert!(
        not_a_child.stderr.contains("project children"),
        "{}",
        not_a_child.stderr
    );
    assert_eq!(
        directs.get(),
        0,
        "nothing is directed for a session that is not a child"
    );

    let directed = run(
        &mut client,
        &[
            "project",
            "send",
            &child_text,
            "--text",
            "prefer the smaller diff",
        ],
    );
    assert_eq!(directed.code, exit::OK, "{}", directed.stderr);
    assert_eq!(directed.stderr, "");
    assert!(
        directed.stdout.starts_with(&format!("sent {run_text} ")),
        "{}",
        directed.stdout
    );
    assert_eq!(directs.get(), 2, "one stale direction and one retry");
    let carried = carried.borrow();
    assert_ne!(
        carried[0], read_revision,
        "the first direction was stale, so the conflict was not accidental"
    );
    assert_eq!(
        carried[1], read_revision,
        "the retry carries the revision the client re-read from the worker"
    );
    drop(carried);

    // The direction reached the child's session and continues its run.
    await_event(&fixture.control, child, |event| {
        matches!(
            event,
            ServerEvent::Agent {
                event: AgentEvent::UserMessage { text, .. }
            } if text.contains("prefer the smaller diff")
        )
    });

    // The same verb in `--json` keeps the `send` payload.
    let as_json = run(
        &mut client,
        &["project", "send", &child_text, "--text", "again", "--json"],
    );
    assert_eq!(as_json.code, exit::OK, "{}", as_json.stderr);
    let envelope = json_envelope(&as_json);
    assert_eq!(envelope["verb"], "project send");
    assert_eq!(envelope["data"]["action"], "send");
    assert_eq!(envelope["data"]["run"]["id"], run_text);
    assert!(envelope["data"]["revision"]["action_sequence"].is_number());
    assert_eq!(
        envelope["replayed"], false,
        "an unkeyed direction is never a replay"
    );
    assert_eq!(directs.get(), 3, "the second direction is a new request");
}

#[test]
fn project_send_refuses_a_child_without_an_active_run() {
    let fixture = fixture();
    let child = create_session(&fixture.control, fixture.workspace.id, "idle child").id;
    let root = fixture.session.id;
    let mut project = fake_project(root, &[root, child], Vec::new());
    project
        .tasks
        .push(fake_task(project.project_id, root, child, "idle child"));
    let directs = Rc::new(Cell::new(0usize));
    let counted = Rc::clone(&directs);
    let mut client = with_project_snapshot(
        Wrapped::new(InProcessClient::new(&fixture.backend)),
        child,
        project,
    )
    .before(move |envelope| {
        if matches!(
            &envelope.request,
            ClientRequest::Collaboration(CollaborationRequest::DirectAgent { .. })
        ) {
            counted.set(counted.get() + 1);
        }
    });

    let child_text = child.to_string();
    let outcome = run(
        &mut client,
        &["project", "send", &child_text, "--text", "go", "--json"],
    );
    assert_eq!(outcome.code, exit::GONE, "{}", outcome.stderr);
    assert_eq!(outcome.stderr, "");
    let envelope = json_envelope(&outcome);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["verb"], "project send");
    assert_eq!(envelope["error"]["code"], "invalid_state");
    assert_eq!(envelope["error"]["exit_code"], 5);
    assert_eq!(envelope["error"]["retryable"], false);
    assert_eq!(
        envelope["request_id"].as_str().map(str::len),
        Some(36),
        "the metadata request id is carried"
    );
    assert!(
        envelope["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("project child resume"),
        "{}",
        envelope["error"]["message"]
    );
    assert_eq!(
        directs.get(),
        0,
        "no direction is sent for a child with no active run"
    );
}

#[test]
fn project_child_keys_the_control_request_alone() {
    let fixture = fixture();
    let project = synthetic_project();
    let (root, blocked, controlled_run) = (project.root, project.blocked, project.controlled_run);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&sent);
    let client = Wrapped::new(InProcessClient::new(&fixture.backend)).before(move |envelope| {
        sink.borrow_mut()
            .push((envelope.request_id, envelope.request.clone()));
    });
    let mut client = with_synthetic_project(client, project);
    let root_text = root.to_string();
    let task_text = blocked.to_string();
    let key = RequestId::new();

    let keyed = run(
        &mut client,
        &[
            "project",
            "child",
            "pause",
            &task_text,
            "--session",
            &root_text,
            "--request-id",
            &key.to_string(),
            "--json",
        ],
    );
    assert_eq!(keyed.code, exit::OK, "{}", keyed.stderr);
    let envelope = json_envelope(&keyed);
    assert_eq!(envelope["verb"], "project child pause");
    assert_eq!(envelope["data"]["run"]["id"], controlled_run.to_string());
    assert_eq!(envelope["replayed"], false, "the control was applied");
    {
        let recorded = sent.borrow();
        let (control_id, _) = recorded
            .iter()
            .rev()
            .find(|(_, request)| {
                matches!(
                    request,
                    ClientRequest::Project(ProjectRequest::ControlProjectChild { .. })
                )
            })
            .expect("a control request");
        assert_eq!(
            *control_id, key,
            "the control request carries the caller's key"
        );
        let (snapshot_id, _) = recorded
            .iter()
            .rev()
            .find(|(_, request)| {
                matches!(
                    request,
                    ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession { .. })
                )
            })
            .expect("a snapshot pre-read");
        assert_ne!(
            *snapshot_id, key,
            "the snapshot pre-read never carries the key"
        );
        let handshake = recorded.first().map(|(id, _)| *id).expect("a handshake");
        assert_eq!(
            envelope["request_id"],
            handshake.to_string(),
            "the envelope reports the verb's primary request"
        );
        assert_ne!(envelope["request_id"], key.to_string());
    }

    // The same command without the flag keeps a fresh id for the control.
    let unkeyed = run(
        &mut client,
        &[
            "project",
            "child",
            "pause",
            &task_text,
            "--session",
            &root_text,
        ],
    );
    assert_eq!(unkeyed.code, exit::OK, "{}", unkeyed.stderr);
    let recorded = sent.borrow();
    let (fresh_id, _) = recorded
        .iter()
        .rev()
        .find(|(_, request)| {
            matches!(
                request,
                ClientRequest::Project(ProjectRequest::ControlProjectChild { .. })
            )
        })
        .expect("a control request");
    assert_ne!(*fresh_id, key, "a command without the flag uses a fresh id");
}

/// A real delegated child: a session with a started run, named as the target of
/// a task in a synthetic snapshot.
///
/// `create_project_child` is `pub(crate)` in `loom-server`, so a test produces
/// the hierarchy by rewriting the project read while the run itself stays real.
fn real_delegated_child(fixture: &Fixture) -> (AgentSessionId, RunId, ProjectSnapshot) {
    let child = create_session(&fixture.control, fixture.workspace.id, "delegated child").id;
    pin_auto_policy(&fixture.control, child);
    let run_id = start_run(&fixture.control, child);
    await_run_state(&fixture.control, child, AgentRunState::Completed);
    let root = fixture.session.id;
    let mut project = fake_project(root, &[root, child], Vec::new());
    project.tasks.push(fake_task(
        project.project_id,
        root,
        child,
        "delegated child",
    ));
    (child, run_id, project)
}

#[test]
fn project_reads_of_a_real_session_use_the_single_root_fallback() {
    let (fixture, directory) = persistent_fixture("project-fallback");
    let session = fixture.session.id;
    let project_id = ProjectId::from_uuid(*session.as_uuid());
    let session_text = session.to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    let get = run(&mut client, &["project", "get", &session_text]);
    assert_eq!(get.code, exit::OK, "{}", get.stderr);
    assert_eq!(
        get.stdout,
        format!(
            "project {project_id} root {session} parent -\n\
             agent {session} idle depth 1 parent -\n\
             child-model default -\n"
        )
    );

    let tree = run(&mut client, &["project", "tree", &session_text]);
    assert_eq!(tree.code, exit::OK, "{}", tree.stderr);
    assert_eq!(
        tree.stdout,
        format!("project {project_id} root {session} parent -\n{session} idle -\n")
    );

    let tasks = run(&mut client, &["project", "tasks", &session_text]);
    assert_eq!(tasks.code, exit::OK, "{}", tasks.stderr);
    assert_eq!(tasks.stdout, format!("project {project_id} tasks 0\n"));

    let children = run(&mut client, &["project", "children", &session_text]);
    assert_eq!(children.code, exit::OK, "{}", children.stderr);
    assert_eq!(
        children.stdout,
        format!("project {project_id} children 0\n")
    );

    let messages = run(&mut client, &["project", "messages", &session_text]);
    assert_eq!(messages.code, exit::OK, "{}", messages.stderr);
    assert_eq!(
        messages.stdout,
        format!("project {project_id} messages 0\n")
    );

    // An unknown session is passed through as the worker's `not_found`.
    let unknown = run(
        &mut client,
        &["project", "get", &AgentSessionId::new().to_string()],
    );
    assert_eq!(unknown.code, exit::GONE, "{}", unknown.stderr);
    assert_eq!(unknown.stdout, "");
    assert!(unknown.stderr.contains("not_found"), "{}", unknown.stderr);

    drop(client);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn the_parser_covers_the_project_verbs() {
    let session_id = AgentSessionId::new();
    let session = session_id.to_string();
    let task_id = TaskId::new();
    let task = task_id.to_string();

    for (arguments, expected) in [
        (vec!["project", "get", &session], "project get"),
        (vec!["project", "tree", &session], "project tree"),
        (vec!["project", "tasks", &session], "project tasks"),
        (vec!["project", "children", &session], "project children"),
        (vec!["project", "messages", &session], "project messages"),
        (
            vec![
                "project",
                "child",
                "interrupt",
                &task,
                "--session",
                &session,
            ],
            "project child interrupt",
        ),
    ] {
        assert_eq!(args::verb_name(&invocation(&arguments).verb), expected);
    }

    assert!(matches!(
        invocation(&["project", "get", &session]).verb,
        Verb::ProjectGet { session: parsed } if parsed == session_id
    ));
    assert!(matches!(
        invocation(&["project", "tree", &session]).verb,
        Verb::ProjectTree { session: parsed } if parsed == session_id
    ));
    assert!(matches!(
        invocation(&["project", "tasks", &session]).verb,
        Verb::ProjectTasks { session: parsed } if parsed == session_id
    ));
    assert!(matches!(
        invocation(&["project", "children", &session]).verb,
        Verb::ProjectChildren { session: parsed } if parsed == session_id
    ));

    let Verb::ProjectMessages {
        session: parsed,
        after,
        limit,
    } = invocation(&["project", "messages", &session]).verb
    else {
        panic!("project messages parses as project messages")
    };
    assert_eq!(parsed, session_id);
    assert_eq!(after, None);
    assert_eq!(limit, 100);

    let Verb::ProjectMessages { after, limit, .. } = invocation(&[
        "project", "messages", &session, "--after", "3", "--limit", "512",
    ])
    .verb
    else {
        panic!("project messages parses as project messages")
    };
    assert_eq!(after, Some(3));
    assert_eq!(limit, 512);

    for (word, expected) in [
        ("pause", ProjectChildAction::Pause),
        ("resume", ProjectChildAction::Resume),
        ("interrupt", ProjectChildAction::Interrupt),
        ("cancel", ProjectChildAction::Cancel),
    ] {
        let Verb::ProjectChild {
            session: parsed,
            task: parsed_task,
            action,
            request_id,
        } = invocation(&["project", "child", word, &task, "--session", &session]).verb
        else {
            panic!("project child parses as project child")
        };
        assert_eq!(parsed, session_id);
        assert_eq!(parsed_task, task_id);
        assert_eq!(action, expected);
        assert_eq!(request_id, None);
    }

    // `project child` keys its control request with the same flag as every
    // other mutation.
    let key = RequestId::new();
    let Verb::ProjectChild { request_id, .. } = invocation(&[
        "project",
        "child",
        "pause",
        &task,
        "--session",
        &session,
        "--request-id",
        &key.to_string(),
    ])
    .verb
    else {
        panic!("project child parses as project child")
    };
    assert_eq!(request_id, Some(key));

    // `project send` takes the direction inline or from a file, never both.
    let text_file = temporary_path("project-send-text.txt");
    std::fs::write(&text_file, "prefer the smaller diff\r\n").unwrap();
    let text_path = text_file.to_string_lossy().into_owned();
    let Verb::ProjectSend {
        session: parsed,
        text,
        request_id,
    } = invocation(&[
        "project",
        "send",
        &session,
        "--text",
        "prefer the smaller diff",
    ])
    .verb
    else {
        panic!("project send parses as project send")
    };
    assert_eq!(parsed, session_id);
    assert_eq!(text, "prefer the smaller diff");
    assert_eq!(request_id, None);

    let Verb::ProjectSend {
        text, request_id, ..
    } = invocation(&[
        "project",
        "send",
        &session,
        "--text-file",
        &text_path,
        "--request-id",
        &key.to_string(),
    ])
    .verb
    else {
        panic!("project send parses as project send")
    };
    assert_eq!(
        text, "prefer the smaller diff",
        "the file's one trailing line ending is dropped"
    );
    assert_eq!(request_id, Some(key));
    std::fs::remove_file(&text_file).ok();

    assert_eq!(
        args::named_verb(&["project".to_owned(), "get".to_owned()]),
        "project"
    );
    assert!(parse_error(&["project"]).contains("requires 'get'"));
    assert!(parse_error(&["project", "nope", &session]).contains("unknown project sub-verb"));
    assert!(parse_error(&["project", "get"]).contains("requires a <session-id>"));
    assert!(parse_error(&["project", "get", &session, &session]).contains("one session id"));
    assert!(parse_error(&["project", "get", &session, "--limit", "5"]).contains("does not apply"));
    assert!(parse_error(&["project", "messages", &session, "--after", "soon"]).contains("--after"));
    for bad in ["0", "513", "many"] {
        let message = parse_error(&["project", "messages", &session, "--limit", bad]);
        assert!(message.contains("--limit"), "{message}");
    }
    assert!(parse_error(&["project", "child", "pause", &task]).contains("requires --session"));
    assert!(parse_error(&["project", "child"]).contains("pause, resume, interrupt, or cancel"));
    assert!(
        parse_error(&["project", "child", "stop", &task, "--session", &session])
            .contains("unknown project child action")
    );
    assert!(
        parse_error(&[
            "project",
            "child",
            "pause",
            &task,
            "--session",
            &session,
            "--text",
            "go"
        ])
        .contains("does not apply")
    );
    assert!(parse_error(&["project", "send", &session]).contains("requires --text"));
    assert!(
        parse_error(&[
            "project",
            "send",
            &session,
            "--text",
            "go",
            "--text-file",
            "/tmp/loom-cli-text.txt"
        ])
        .contains("not both")
    );
    assert!(
        parse_error(&[
            "project",
            "send",
            &session,
            "--text-file",
            "/tmp/loom-cli-definitely-absent-text-file"
        ])
        .contains("could not read the text file")
    );
    assert!(
        parse_error(&["project", "send", &session, "--text", "go", "extra"])
            .contains("one session id")
    );
    assert!(parse_error(&["project", "child", "pause"]).contains("requires a <task-id>"));
    assert!(
        parse_error(&[
            "project",
            "child",
            "pause",
            &task,
            "--session",
            &session,
            "extra"
        ])
        .contains("one task id")
    );
}

/// The project snapshot of `session_id`, as `status --tree` reads it.
fn project_of(connection: &InProcessConnection, session_id: AgentSessionId) -> ProjectSnapshot {
    match connection
        .request(RequestEnvelope::new(ClientRequest::Project(
            ProjectRequest::GetProjectSnapshotForSession { session_id },
        )))
        .result
    {
        Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshot(snapshot))) => snapshot,
        other => panic!("unexpected project snapshot response: {other:?}"),
    }
}

/// Mounts a fresh local folder into `session_id` at `path`.
fn attach_folder(connection: &InProcessConnection, session_id: AgentSessionId, path: &str) {
    let source = temporary_path(&format!("project-folder-{path}"));
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("README.md"), "project folder\n").unwrap();
    let attached = connection.request(RequestEnvelope::new(ClientRequest::Filesystem(
        FilesystemRequest::AttachSessionDirectory {
            session_id,
            source: source.to_string_lossy().into_owned(),
            path: path.to_owned(),
        },
    )));
    assert!(
        matches!(
            attached.result,
            Ok(ServerResponse::Filesystem(
                FilesystemResponse::SessionDirectoryAttached { .. }
            ))
        ),
        "{:?}",
        attached.result
    );
}

#[test]
fn run_project_creates_a_sub_project_that_the_project_tree_names_and_reuses_it_by_name() {
    let (fixture, directory) = persistent_fixture("run-project");
    let workspace = fixture.workspace.id.to_string();
    let project = fixture.session.id;
    let project_text = project.to_string();
    attach_folder(&fixture.control, project, "src");
    // A project root of the same name elsewhere in the workspace is not a sub
    // project of this one, so `--project` must never reuse it.
    let unrelated = create_session(&fixture.control, fixture.workspace.id, "cli work");
    let mut client = InProcessClient::new(&fixture.backend);

    let created = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--project",
            &project_text,
            "--name",
            "cli work",
            "--task",
            "add the flag",
            "--model",
            "deterministic/demo",
            "--json",
        ],
    );
    assert_eq!(
        created.code,
        exit::OK,
        "stdout: {} stderr: {}",
        created.stdout,
        created.stderr
    );
    assert_eq!(
        created.stderr, "",
        "inheriting a folder warns about nothing"
    );
    let envelope = json_envelope(&created);
    let child: AgentSessionId = envelope["data"]["session"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(child, project);
    assert_ne!(
        child, unrelated.id,
        "the same-named project root is not reused"
    );
    assert_eq!(envelope["data"]["created"], true);
    assert_eq!(envelope["data"]["session"]["name"], "cli work");
    assert_eq!(
        envelope["data"]["project"],
        serde_json::json!({"id": child.to_string(), "parent_id": project_text}),
        "--json reports the project the session belongs to"
    );

    // The worker records the session as a sub project of the project, which is
    // the link loom-ui nests the row by, and `status --tree` prints it. Every
    // run this test starts is awaited before the next read, so the projection
    // and the journal are never read from a worker that is still writing them.
    settled_runs(&fixture);
    let snapshot = project_of(&fixture.control, child);
    assert_eq!(snapshot.root_session_id, child);
    assert_eq!(
        snapshot.parent_project_id.map(|id| *id.as_uuid()),
        Some(*project.as_uuid())
    );
    let tree = run(
        &mut client,
        &["status", "--session", &child.to_string(), "--tree"],
    );
    assert_eq!(tree.code, exit::OK, "{}", tree.stderr);
    assert!(
        tree.stdout
            .contains(&format!("\nparent {project}\nroot {child}\n")),
        "{}",
        tree.stdout
    );
    let tree_json = run(
        &mut client,
        &[
            "status",
            "--session",
            &child.to_string(),
            "--tree",
            "--json",
        ],
    );
    assert_eq!(
        json_envelope(&tree_json)["data"]["project"]["parent_project_id"],
        project_text.as_str()
    );

    // The sub project starts where the project is: its folder is inherited.
    let inherited: Vec<String> = session_directories(&fixture.control, child)
        .into_iter()
        .map(|directory| directory.path)
        .collect();
    assert_eq!(inherited, vec!["src".to_owned()]);

    // A sub project with the resolved name is reused, not created twice. A
    // session that already ran refuses a second run, so the reused one is an
    // idle sub project, created the way loom-ui creates one.
    let idle = match fixture
        .control
        .request(RequestEnvelope::new(ClientRequest::Project(
            ProjectRequest::CreateSubProject {
                parent_session_id: project,
                name: "idle stream".to_owned(),
            },
        )))
        .result
    {
        Ok(ServerResponse::Project(ProjectResponse::SubProjectCreated { session, .. })) => *session,
        other => panic!("unexpected sub project response: {other:?}"),
    };
    let reused = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--project",
            &project_text,
            "--name",
            "idle stream",
            "--task",
            "keep going",
            "--model",
            "deterministic/demo",
        ],
    );
    assert_eq!(reused.code, exit::OK, "{}", reused.stderr);
    let lines = lines(&reused.stdout);
    assert_eq!(lines.len(), 3, "{}", reused.stdout);
    assert_eq!(lines[0], format!("session {} idle stream", idle.id));
    assert!(lines[1].starts_with("run "), "{}", reused.stdout);
    assert_eq!(lines[2], format!("parent {project}"));
    assert!(
        session_directories(&fixture.control, idle.id).is_empty(),
        "a reused sub project is not attached to again"
    );

    // `--new` always creates another sub project of the same project.
    let fresh = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--project",
            &project_text,
            "--name",
            "cli work",
            "--task",
            "a second stream",
            "--model",
            "deterministic/demo",
            "--new",
            "--json",
        ],
    );
    assert_eq!(fresh.code, exit::OK, "{}", fresh.stderr);
    let fresh_envelope = json_envelope(&fresh);
    let second: AgentSessionId = fresh_envelope["data"]["session"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(second, child);
    assert_eq!(fresh_envelope["data"]["project"]["parent_id"], project_text);
    settled_runs(&fixture);
    assert_eq!(
        project_of(&fixture.control, second)
            .parent_project_id
            .map(|id| *id.as_uuid()),
        Some(*project.as_uuid())
    );

    // A plain run without --project still never lands under the project, and it
    // starts only once the sub project runs above have stopped.
    settled_runs(&fixture);
    let plain = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--name",
            "standalone",
            "--task",
            "unrelated",
            "--model",
            "deterministic/demo",
            "--json",
        ],
    );
    assert_eq!(
        plain.code,
        exit::OK,
        "stdout: {} stderr: {}",
        plain.stdout,
        plain.stderr
    );
    let plain_envelope = json_envelope(&plain);
    assert_eq!(plain_envelope["data"]["project"], serde_json::Value::Null);
    let standalone: AgentSessionId = plain_envelope["data"]["session"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        project_of(&fixture.control, standalone).parent_project_id,
        None
    );

    close_persistent_fixture(fixture, directory);
}

#[test]
fn run_project_with_a_named_input_attaches_it_instead_of_the_projects_sources() {
    let (fixture, directory) = persistent_fixture("run-project-input");
    let workspace = fixture.workspace.id.to_string();
    let project_text = fixture.session.id.to_string();
    attach_folder(&fixture.control, fixture.session.id, "src");
    let own = temporary_path("run-project-own-input");
    std::fs::create_dir_all(&own).unwrap();
    let own_text = own.to_string_lossy().into_owned();
    let mut client = InProcessClient::new(&fixture.backend);

    let outcome = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--project",
            &project_text,
            "--task",
            "work on the other folder",
            "--as-directory",
            &own_text,
            "--path",
            "other",
            "--model",
            "deterministic/demo",
            "--json",
        ],
    );
    assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
    let child: AgentSessionId = json_envelope(&outcome)["data"]["session"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let paths: Vec<String> = session_directories(&fixture.control, child)
        .into_iter()
        .map(|directory| directory.path)
        .collect();
    assert_eq!(paths, vec!["other".to_owned()]);

    close_persistent_fixture(fixture, directory);
}

#[test]
fn run_project_refuses_an_unknown_an_archived_a_foreign_and_a_non_root_project() {
    let (fixture, directory) = persistent_fixture("run-project-refusals");
    let workspace = fixture.workspace.id.to_string();
    let other_workspace = create_workspace(&fixture.control, "other workspace");
    let foreign = create_session(&fixture.control, other_workspace.id, "foreign project");
    let archived = create_session(&fixture.control, fixture.workspace.id, "archived project");
    archive_session(&fixture.control, archived.id);
    let mut client = InProcessClient::new(&fixture.backend);

    let unknown = AgentSessionId::new();
    for (project, label) in [
        (unknown, "unknown"),
        (archived.id, "archived"),
        (foreign.id, "foreign"),
    ] {
        let sessions_before = live_sessions(&fixture.control, fixture.workspace.id).len();
        let outcome = run(
            &mut client,
            &[
                "run",
                "--workspace",
                &workspace,
                "--project",
                &project.to_string(),
                "--task",
                "nothing",
                "--model",
                "deterministic/demo",
                "--new",
            ],
        );
        assert_eq!(outcome.code, exit::GONE, "{label}: {}", outcome.stderr);
        assert_eq!(outcome.stdout, "", "{label}");
        assert!(
            outcome.stderr.contains(&format!(
                "--project {project} is not a live session of workspace"
            )),
            "{label}: {}",
            outcome.stderr
        );
        assert_eq!(
            live_sessions(&fixture.control, fixture.workspace.id).len(),
            sessions_before,
            "{label}: a refused project creates nothing"
        );
    }

    // An agent of a project is not a project root. The worker answers the
    // snapshot of a delegated agent with its project's root, which this double
    // produces without running a project agent.
    let agent = create_session(&fixture.control, fixture.workspace.id, "delegated agent");
    let root = fixture.session.id;
    let mut wrapped =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(move |request, response| {
            if let ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession {
                session_id,
            }) = request
                && *session_id == agent.id
                && let Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshot(snapshot))) =
                    &mut response.result
            {
                snapshot.project_id = ProjectId::from_uuid(*root.as_uuid());
                snapshot.root_session_id = root;
            }
        });
    let outcome = run(
        &mut wrapped,
        &[
            "run",
            "--workspace",
            &workspace,
            "--project",
            &agent.id.to_string(),
            "--task",
            "nothing",
            "--model",
            "deterministic/demo",
            "--json",
        ],
    );
    assert_eq!(outcome.code, exit::USAGE, "{}", outcome.stderr);
    let envelope = json_envelope(&outcome);
    assert_eq!(envelope["ok"], false, "{envelope}");
    let message = envelope["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("not a project root") && message.contains(&format!("--project {root}")),
        "{envelope}"
    );

    // A malformed id is a usage error before anything is sent.
    let malformed = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--project",
            "not-a-session",
            "--task",
            "nothing",
        ],
    );
    assert_eq!(malformed.code, exit::USAGE);
    assert!(
        malformed.stderr.contains("not a valid project session id"),
        "{}",
        malformed.stderr
    );

    close_persistent_fixture(fixture, directory);
}

#[test]
fn run_project_new_with_a_request_id_replays_the_same_sub_project_and_run() {
    let (fixture, directory) = persistent_fixture("run-project-replay");
    let workspace = fixture.workspace.id.to_string();
    let project = fixture.session.id;
    let project_text = project.to_string();
    attach_folder(&fixture.control, project, "src");
    let request_id = RequestId::new().to_string();
    let mut client = InProcessClient::new(&fixture.backend);
    let arguments = [
        "run",
        "--workspace",
        &workspace,
        "--project",
        &project_text,
        "--task",
        "replay me",
        "--model",
        "deterministic/demo",
        "--new",
        "--request-id",
        &request_id,
        "--json",
    ];

    let first = run(&mut client, &arguments);
    assert_eq!(first.code, exit::OK, "{}", first.stderr);
    let second = run(&mut client, &arguments);
    assert_eq!(second.code, exit::OK, "{}", second.stderr);
    assert_eq!(
        second.stderr, "",
        "a replayed inheritance warns about nothing"
    );
    let (first, second) = (json_envelope(&first), json_envelope(&second));
    assert_eq!(first["data"]["session"], second["data"]["session"]);
    assert_eq!(first["data"]["run"]["id"], second["data"]["run"]["id"]);
    assert_eq!(second["replayed"], true, "{second}");
    let child: AgentSessionId = first["data"]["session"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(session_directories(&fixture.control, child).len(), 1);
    let sub_projects = live_sessions(&fixture.control, fixture.workspace.id)
        .into_iter()
        .filter(|session| session.id != project)
        .count();
    assert_eq!(sub_projects, 1, "the replay created no second sub project");

    close_persistent_fixture(fixture, directory);
}

// 9. The project's child models.

#[test]
fn child_model_flags_parse_into_named_changes() {
    let parsed = invocation(&[
        "project",
        "models",
        "set",
        "00000000-0000-4000-8000-000000000001",
        "--child-model",
        " deterministic/demo ",
        "--child-model-for",
        "Vision=vision/model",
        "--child-model-for=cheap=cheap/model",
        "--unset-kind",
        "review",
    ]);
    let Verb::ProjectModelsSet {
        changes,
        request_id,
        ..
    } = &parsed.verb
    else {
        panic!("unexpected verb {:?}", parsed.verb);
    };
    assert_eq!(*request_id, None);
    assert_eq!(
        changes.default_model,
        Some(Some("deterministic/demo".to_owned()))
    );
    assert_eq!(
        changes.set_kinds,
        vec![
            ("vision".to_owned(), "vision/model".to_owned()),
            ("cheap".to_owned(), "cheap/model".to_owned()),
        ]
    );
    assert_eq!(changes.unset_kinds, vec!["review".to_owned()]);
    assert!(!changes.clear);
    assert_eq!(args::verb_name(&parsed.verb), "project models set");

    // The changes apply to the stored policy entry by entry.
    let stored = loom_core::ProjectChildModelPolicy {
        default_model_id: None,
        by_kind: [
            ("review".to_owned(), "old/review".to_owned()),
            ("coding".to_owned(), "old/coding".to_owned()),
        ]
        .into_iter()
        .collect(),
    };
    let applied = changes.apply(stored);
    assert_eq!(
        applied.default_model_id.as_deref(),
        Some("deterministic/demo")
    );
    assert_eq!(
        applied
            .by_kind
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["cheap", "coding", "vision"]
    );

    let run = invocation(&[
        "run",
        "--workspace",
        "00000000-0000-4000-8000-000000000002",
        "--task",
        "t",
        "--child-model",
        "a/b",
        "--child-model-for",
        "vision=c/d",
    ]);
    let Verb::Run(run_args) = &run.verb else {
        panic!("unexpected verb {:?}", run.verb);
    };
    assert_eq!(
        run_args.child_models.default_model,
        Some(Some("a/b".to_owned()))
    );
    assert_eq!(
        run_args.child_models.set_kinds,
        vec![("vision".to_owned(), "c/d".to_owned())]
    );
    let capabilities = verbs::used_capabilities(&run.verb);
    assert!(capabilities.contains(Capability::ReadProject));
    assert!(capabilities.contains(Capability::ControlAgentSession));
    let plain = invocation(&[
        "run",
        "--workspace",
        "00000000-0000-4000-8000-000000000002",
        "--task",
        "t",
    ]);
    assert!(!verbs::used_capabilities(&plain.verb).contains(Capability::ControlAgentSession));

    let session = "00000000-0000-4000-8000-000000000001";
    for (arguments, expected) in [
        (
            vec!["project", "models", "set", session],
            "project models set requires",
        ),
        (
            vec![
                "project",
                "models",
                "set",
                session,
                "--child-model-for",
                "vision",
            ],
            "takes <kind>=<model-id>",
        ),
        (
            vec![
                "project",
                "models",
                "set",
                session,
                "--child-model-for",
                "two words=a/b",
            ],
            "child model kind 'two words'",
        ),
        (
            vec![
                "project",
                "models",
                "set",
                session,
                "--child-model-for",
                "a=x/y",
                "--child-model-for",
                "A=x/z",
            ],
            "more than once",
        ),
        (
            vec![
                "project",
                "models",
                "set",
                session,
                "--child-model",
                "current",
            ],
            "'current' is implicit",
        ),
        (
            vec![
                "project",
                "models",
                "set",
                session,
                "--child-model",
                "a/b",
                "--no-child-model",
            ],
            "exclude each other",
        ),
        (
            vec![
                "project",
                "models",
                "set",
                session,
                "--child-model-for",
                "a=x/y",
                "--unset-kind",
                "a",
            ],
            "both set and unset",
        ),
        (
            vec!["project", "models"],
            "project models requires 'get' or 'set'",
        ),
        (vec!["project", "models", "list", session], "use get or set"),
        (
            vec![
                "run",
                "--workspace",
                session,
                "--task",
                "t",
                "--unset-kind",
                "a",
            ],
            "does not apply to 'run'",
        ),
    ] {
        let message = parse_error(&arguments);
        assert!(message.contains(expected), "{arguments:?}: {message}");
    }
}

#[test]
fn project_models_help_pages_print_their_own_usage() {
    let fixture = fixture();
    let mut client = InProcessClient::new(&fixture.backend);
    for (arguments, usage, expected) in [
        (
            vec!["project", "--help"],
            "Usage: loom-cli project ",
            "worktree get|diff|integrate|cleanup",
        ),
        (
            vec!["project", "models", "--help"],
            "Usage: loom-cli project models",
            "get|set",
        ),
        (
            vec!["project", "worktree", "--help"],
            "Usage: loom-cli project worktree",
            "integrate",
        ),
        (
            vec!["project", "child", "pause", "--help"],
            "Usage: loom-cli project child pause",
            "--json",
        ),
        (
            vec!["project", "models", "get", "--help"],
            "Usage: loom-cli project models get",
            "--json",
        ),
        (
            vec!["project", "models", "set", "--help"],
            "Usage: loom-cli project models set",
            "--json",
        ),
    ] {
        let page = run(&mut client, &arguments);
        assert_eq!(page.code, exit::OK, "{arguments:?}");
        assert!(page.stdout.starts_with(usage), "{}", page.stdout);
        assert!(page.stdout.contains(expected), "{}", page.stdout);
    }
    let run_page = run(&mut client, &["run", "--help"]);
    assert!(
        run_page.stdout.contains("--child-model-for"),
        "{}",
        run_page.stdout
    );
    let manual = run(&mut client, &["--help"]);
    assert!(
        manual.stdout.contains("project models set"),
        "{}",
        manual.stdout
    );
}

#[test]
fn project_models_get_and_set_change_the_stored_policy() {
    let (fixture, directory) = persistent_fixture("project-models");
    let session = fixture.session.id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    let empty = run(&mut client, &["project", "models", "get", &session]);
    assert_eq!(empty.code, exit::OK, "{}", empty.stderr);
    assert_eq!(
        empty.stdout,
        format!("project {session}\nchild-model default -\n")
    );

    let set = run(
        &mut client,
        &[
            "project",
            "models",
            "set",
            &session,
            "--child-model",
            "deterministic/demo",
            "--child-model-for",
            "Vision=deterministic/demo",
            "--child-model-for",
            "cheap=deterministic/demo",
        ],
    );
    assert_eq!(set.code, exit::OK, "{}", set.stderr);
    assert_eq!(
        set.stdout,
        format!(
            "project {session}\nchild-model default deterministic/demo\n\
             child-model kind cheap deterministic/demo\n\
             child-model kind vision deterministic/demo\n"
        )
    );

    // A later change keeps the entries it does not name.
    let unset = run(
        &mut client,
        &[
            "project",
            "models",
            "set",
            &session,
            "--unset-kind",
            "cheap",
            "--no-child-model",
            "--json",
        ],
    );
    assert_eq!(unset.code, exit::OK, "{}", unset.stderr);
    let envelope = json_envelope(&unset);
    assert_eq!(envelope["verb"], "project models set");
    assert_eq!(envelope["data"]["project_id"], session);
    assert_eq!(
        envelope["data"]["child_models"],
        serde_json::json!({
            "default_model_id": null,
            "by_kind": {"vision": "deterministic/demo"},
        })
    );
    let read = run(
        &mut client,
        &["project", "models", "get", &session, "--json"],
    );
    assert_eq!(json_envelope(&read)["data"], envelope["data"]);

    // A model the worker does not configure is refused and changes nothing.
    let refused = run(
        &mut client,
        &[
            "project",
            "models",
            "set",
            &session,
            "--child-model-for",
            "review=deterministic/absent-model",
        ],
    );
    assert_eq!(refused.code, exit::INTERNAL, "{}", refused.stdout);
    assert!(
        refused.stderr.contains("deterministic/absent-model"),
        "{}",
        refused.stderr
    );
    let unchanged = run(
        &mut client,
        &["project", "models", "get", &session, "--json"],
    );
    assert_eq!(json_envelope(&unchanged)["data"], envelope["data"]);

    // `project get` and `status --tree` report the policy beside the project.
    let get = run(&mut client, &["project", "get", &session]);
    assert!(
        get.stdout
            .ends_with("child-model default -\nchild-model kind vision deterministic/demo\n"),
        "{}",
        get.stdout
    );
    let get_json = json_envelope(&run(&mut client, &["project", "get", &session, "--json"]));
    assert_eq!(
        get_json["data"]["child_models"]["by_kind"]["vision"],
        "deterministic/demo"
    );
    let status = run(&mut client, &["status", "--session", &session, "--tree"]);
    assert_eq!(status.code, exit::OK, "{}", status.stderr);
    assert!(
        status
            .stdout
            .contains("child-model kind vision deterministic/demo\n"),
        "{}",
        status.stdout
    );
    let status_json = json_envelope(&run(
        &mut client,
        &["status", "--session", &session, "--tree", "--json"],
    ));
    assert_eq!(
        status_json["data"]["project"]["child_models"]["by_kind"]["vision"],
        "deterministic/demo"
    );

    let cleared = run(
        &mut client,
        &["project", "models", "set", &session, "--clear"],
    );
    assert_eq!(
        cleared.stdout,
        format!("project {session}\nchild-model default -\n")
    );
    drop(client);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn project_models_get_resolves_a_member_session_to_its_root() {
    let (fixture, directory) = persistent_fixture("project-models-member");
    let root = fixture.session.id;
    let root_text = root.to_string();
    let mut client = InProcessClient::new(&fixture.backend);
    let set = run(
        &mut client,
        &[
            "project",
            "models",
            "set",
            &root_text,
            "--child-model",
            "deterministic/demo",
        ],
    );
    assert_eq!(set.code, exit::OK, "{}", set.stderr);

    // A delegated child is a member of the root's project, not a root itself.
    let member = create_session(&fixture.control, fixture.workspace.id, "delegated member").id;
    let snapshot = fake_project(root, &[root, member], Vec::new());
    let mut client = Wrapped::new(InProcessClient::new(&fixture.backend))
        .after(move |request, response| {
            if let ClientRequest::Project(ProjectRequest::GetProjectSnapshotForSession {
                session_id,
            }) = request
                && *session_id == member
            {
                response.result = Ok(ServerResponse::Project(ProjectResponse::ProjectSnapshot(
                    snapshot.clone(),
                )));
            }
        })
        // A worker that stores the policy only on the root refuses to read it
        // through a member session; resolving first is what makes this pass.
        .fail_on(move |request| match request {
            ClientRequest::Project(ProjectRequest::GetProjectChildModels { session_id })
                if *session_id == member =>
            {
                Some(loom_core::LoomError::invalid_request(format!(
                    "session {member} is a member of project {root}; read the project root {root}"
                )))
            }
            _ => None,
        });

    let member_text = member.to_string();
    let get = run(
        &mut client,
        &["project", "models", "get", &member_text, "--json"],
    );
    assert_eq!(get.code, exit::OK, "{}", get.stderr);
    let envelope = json_envelope(&get);
    assert_eq!(envelope["verb"], "project models get");
    assert_eq!(envelope["data"]["project_id"], root_text.as_str());
    assert_eq!(
        envelope["data"]["child_models"]["default_model_id"],
        "deterministic/demo"
    );

    // A session the worker does not know names no project root, and the error
    // says so instead of printing an empty policy for a made-up project.
    let unknown = AgentSessionId::new().to_string();
    let missing = run(&mut client, &["project", "models", "get", &unknown]);
    assert_eq!(missing.code, exit::GONE, "{}", missing.stderr);
    assert!(
        missing.stderr.contains(&format!(
            "'{unknown}' does not name a session, so it names no project root"
        )),
        "{}",
        missing.stderr
    );
    drop(client);
    close_persistent_fixture(fixture, directory);
}

#[test]
fn run_stores_the_child_models_before_it_starts() {
    let (fixture, directory) = persistent_fixture("run-child-models");
    let workspace = fixture.workspace.id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);
    let started = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--new",
            "--name",
            "child models",
            "--task",
            "delegate the screenshots",
            "--model",
            "deterministic/demo",
            "--child-model",
            "deterministic/demo",
            "--child-model-for",
            "vision=deterministic/demo",
            "--json",
        ],
    );
    assert_eq!(started.code, exit::OK, "{}", started.stderr);
    let envelope = json_envelope(&started);
    assert_eq!(
        envelope["data"]["child_models"],
        serde_json::json!({
            "default_model_id": "deterministic/demo",
            "by_kind": {"vision": "deterministic/demo"},
        })
    );
    let session = envelope["data"]["session"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let read = run(
        &mut client,
        &["project", "models", "get", &session, "--json"],
    );
    assert_eq!(
        json_envelope(&read)["data"]["child_models"],
        envelope["data"]["child_models"]
    );

    // A model the worker does not configure stops the run before it starts.
    let refused = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--new",
            "--name",
            "refused child models",
            "--task",
            "t",
            "--model",
            "deterministic/demo",
            "--child-model",
            "deterministic/absent-model",
        ],
    );
    assert_eq!(refused.code, exit::INTERNAL, "{}", refused.stdout);
    assert!(
        refused.stderr.contains("deterministic/absent-model"),
        "{}",
        refused.stderr
    );
    drop(client);
    fixture.backend.shutdown().unwrap();
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn run_project_stores_the_child_models_on_the_sub_project_it_creates() {
    let (fixture, directory) = persistent_fixture("run-project-child-models");
    let workspace = fixture.workspace.id.to_string();
    let project = fixture.session.id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);
    let started = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--project",
            &project,
            "--name",
            "sub project",
            "--task",
            "delegate the review",
            "--model",
            "deterministic/demo",
            "--child-model-for",
            "review=deterministic/demo",
            "--json",
        ],
    );
    assert_eq!(started.code, exit::OK, "{}", started.stderr);
    let envelope = json_envelope(&started);
    let sub_project = envelope["data"]["session"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(sub_project, project);
    assert_eq!(envelope["data"]["project"]["parent_id"], project.as_str());

    // The sub project is a project of its own, so the policy is its own and
    // the parent project keeps no child models.
    let sub = run(
        &mut client,
        &["project", "models", "get", &sub_project, "--json"],
    );
    assert_eq!(
        json_envelope(&sub)["data"]["child_models"],
        serde_json::json!({
            "default_model_id": null,
            "by_kind": {"review": "deterministic/demo"},
        })
    );
    let parent = run(&mut client, &["project", "models", "get", &project]);
    assert_eq!(
        parent.stdout,
        format!("project {project}\nchild-model default -\n")
    );
    drop(client);
    fixture.backend.shutdown().unwrap();
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn every_nested_command_and_group_has_its_own_help() {
    // A group and every nested verb prints its own page instead of the global
    // manual, whichever help flag asks for it.
    let commands = [
        "retention",
        "retention get",
        "retention set",
        "providers",
        "providers list",
        "providers set-key",
        "providers login",
        "providers login-status",
        "models",
        "models list",
        "session",
        "session archive",
        "session delete",
        "project",
        "project get",
        "project tree",
        "project tasks",
        "project children",
        "project messages",
        "project send",
        "project archive",
        "project delete",
        "project models",
        "project models get",
        "project models set",
        "project child",
        "project child pause",
        "project child resume",
        "project child interrupt",
        "project child cancel",
        "project worktrees",
        "project worktree",
        "project worktree get",
        "project worktree diff",
        "project worktree integrate",
        "project worktree cleanup",
    ];
    for command in commands {
        for flag in ["--help", "-h"] {
            let mut arguments: Vec<String> =
                command.split_whitespace().map(str::to_owned).collect();
            arguments.push(flag.to_owned());
            let page = args::help_text(&arguments);
            assert!(
                page.starts_with(&format!("Usage: loom-cli {command}")),
                "{command}: {page}"
            );
            assert_ne!(page, args::HELP, "{command}");
        }
    }

    // A positional argument between the verb and the flag still names the verb.
    let nested = ["project", "models", "get", "<session-id>", "--help"]
        .map(str::to_owned)
        .to_vec();
    assert!(args::help_text(&nested).starts_with("Usage: loom-cli project models get"));
}

/// `run --as-directory` on a new root session sends the folder itself as the
/// input, mounted under its final path component.
///
/// This is the request half of the `run --as-directory` fix: the tools only
/// work inside the folder when the worker has the folder attached as the
/// session's single input. A CLI that stopped sending the attach, or that sent a
/// different path, would leave the agent's files in Loom's private session
/// storage again while this test stayed green in every other respect.
#[test]
fn run_as_directory_mounts_the_folder_in_a_new_root_session() {
    let (fixture, directory) = persistent_fixture("run-as-directory-root");
    let workspace = fixture.workspace.id.to_string();
    let folder = temporary_path("child-model-test");
    std::fs::create_dir_all(&folder).unwrap();
    let folder_text = folder.to_string_lossy().into_owned();
    let mut client = InProcessClient::new(&fixture.backend);

    let outcome = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--task",
            "write hello.py",
            "--as-directory",
            &folder_text,
            "--model",
            "deterministic/demo",
            "--json",
        ],
    );
    assert_eq!(outcome.code, exit::OK, "{}", outcome.stderr);
    let session: AgentSessionId = json_envelope(&outcome)["data"]["session"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let mounts = session_directories(&fixture.control, session);
    assert_eq!(mounts.len(), 1, "{mounts:?}");
    let expected = folder.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(mounts[0].path, expected);
    assert_eq!(
        std::fs::canonicalize(&mounts[0].source).unwrap(),
        std::fs::canonicalize(&folder).unwrap()
    );
    assert_eq!(
        started_run_ids(&fixture.control, session).len(),
        1,
        "the same command starts the run in the session it attached the folder to"
    );

    close_persistent_fixture(fixture, directory);
    std::fs::remove_dir_all(&folder).ok();
}

// 15. Short session ids: a unique prefix is the id it prefixes, an ambiguous one
// is refused, and a full id still costs no listing.

/// The first eight hex digits of `id`, which is the short form a caller types.
/// `text` with every RFC 3339 time (`2026-11-08T09:16:28.654Z`) removed.
///
/// `peek` stamps an event that records no time with the moment it was read, so
/// two reads of the same journal can differ in that field alone.
fn without_times(text: &str) -> String {
    let is_time = |word: &str| {
        word.ends_with('Z')
            && word.contains('T')
            && word.contains(':')
            && word.chars().take(4).all(|c| c.is_ascii_digit())
    };
    text.lines()
        .map(|line| {
            line.split(' ')
                .filter(|word| !is_time(word))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn without_times_drops_only_timestamps() {
    assert_eq!(
        without_times("1 2026-11-08T09:16:28.654Z session_created\n2 run_started Z\n"),
        "1 session_created\n2 run_started Z"
    );
}

fn short_session_id(id: AgentSessionId) -> String {
    id.to_string().chars().take(8).collect()
}

#[test]
fn a_unique_short_session_id_names_the_session_it_prefixes() {
    let fixture = fixture();
    let session_id = fixture.session.id;
    let short = short_session_id(session_id);
    let full = session_id.to_string();
    let mut client = InProcessClient::new(&fixture.backend);

    let by_full = run(&mut client, &["get", &full]);
    assert_eq!(by_full.code, exit::OK, "{}", by_full.stderr);
    let by_short = run(&mut client, &["get", &short]);
    assert_eq!(by_short.code, exit::OK, "{}", by_short.stderr);
    assert_eq!(by_short.stderr, "");
    assert_eq!(by_short.stdout, by_full.stdout);

    // The `--session` flags of the reads resolve the same prefix.
    let status = run(&mut client, &["status", "--session", &short]);
    assert_eq!(status.code, exit::OK, "{}", status.stderr);
    assert_eq!(
        status.stdout,
        format!("session {session_id} idle {}\n", fixture.session.name)
    );
    let events = run(&mut client, &["events", "--session", &short]);
    assert_eq!(events.code, exit::OK, "{}", events.stderr);
    let peek = run(&mut client, &["peek", "--session", &short, "--lines", "5"]);
    assert_eq!(peek.code, exit::OK, "{}", peek.stderr);
    let peek_full = run(&mut client, &["peek", "--session", &full, "--lines", "5"]);
    assert_eq!(peek_full.code, exit::OK, "{}", peek_full.stderr);
    // Only the read time of an untimed event may differ between the two.
    assert_eq!(
        without_times(&peek.stdout),
        without_times(&peek_full.stdout)
    );
    let liveness = run(&mut client, &["liveness", "--session", &short]);
    assert_eq!(liveness.code, exit::OK, "{}", liveness.stderr);
    assert_eq!(liveness.stdout, format!("liveness alive {session_id}\n"));

    // A prefix is matched in either case, and with the hyphens left out.
    let upper = run(&mut client, &["get", &short.to_uppercase()]);
    assert_eq!(upper.code, exit::OK, "{}", upper.stderr);
    assert_eq!(upper.stdout, by_full.stdout);
    let hyphenated: String = full.chars().take(9).collect();
    let hyphenated = run(&mut client, &["get", &hyphenated]);
    assert_eq!(hyphenated.code, exit::OK, "{}", hyphenated.stderr);
    assert_eq!(hyphenated.stdout, by_full.stdout);
}

#[test]
fn a_full_session_id_lists_no_sessions_and_a_short_one_does() {
    let fixture = fixture();
    let listings = Rc::new(Cell::new(0usize));
    let counted = Rc::clone(&listings);
    let mut client = Wrapped::new(InProcessClient::new(&fixture.backend)).before(move |envelope| {
        if matches!(
            &envelope.request,
            ClientRequest::Workspace(WorkspaceRequest::ListWorkspaces)
        ) {
            counted.set(counted.get() + 1);
        }
    });

    let full = run(&mut client, &["get", &fixture.session.id.to_string()]);
    assert_eq!(full.code, exit::OK, "{}", full.stderr);
    assert_eq!(listings.get(), 0, "a full id is used as it is");

    let short = run(&mut client, &["get", &short_session_id(fixture.session.id)]);
    assert_eq!(short.code, exit::OK, "{}", short.stderr);
    assert_eq!(short.stdout, full.stdout);
    assert_eq!(
        listings.get(),
        1,
        "a short id lists the worker's sessions once"
    );
}

#[test]
fn an_ambiguous_short_session_id_is_a_usage_error_that_lists_the_matches() {
    let fixture = fixture();
    let first: AgentSessionId = "abcdef01-0000-4000-8000-000000000001".parse().unwrap();
    let second: AgentSessionId = "abcdef01-0000-4000-8000-000000000002".parse().unwrap();
    let candidates = vec![
        AgentSessionSnapshot {
            id: first,
            name: "first candidate".to_owned(),
            ..fixture.session.clone()
        },
        AgentSessionSnapshot {
            id: second,
            name: "second candidate".to_owned(),
            ..fixture.session.clone()
        },
    ];
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).after(move |request, response| {
            if matches!(
                request,
                ClientRequest::Workspace(WorkspaceRequest::ListWorkspaceSessions { .. })
            ) {
                response.result = Ok(ServerResponse::Session(SessionResponse::AgentSessions {
                    sessions: candidates.clone(),
                }));
            }
        });

    let outcome = run(&mut client, &["get", "abcdef01"]);
    assert_eq!(outcome.code, exit::USAGE, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert!(
        outcome.stderr.contains("invalid_request"),
        "{}",
        outcome.stderr
    );
    assert!(
        outcome
            .stderr
            .contains("session id prefix 'abcdef01' is ambiguous: 2 sessions match"),
        "{}",
        outcome.stderr
    );
    assert!(
        outcome.stderr.contains(&first.to_string()),
        "a match is named by its full id: {}",
        outcome.stderr
    );
    assert!(
        outcome.stderr.contains("second candidate"),
        "a match is named by its session name: {}",
        outcome.stderr
    );

    // The `--json` envelope carries the same failure and the usage exit code.
    let as_json = run(&mut client, &["get", "abcdef01", "--json"]);
    assert_eq!(as_json.code, exit::USAGE, "{}", as_json.stderr);
    let envelope = json_envelope(&as_json);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["verb"], "get");
    assert_eq!(envelope["error"]["code"], "invalid_request");
    assert_eq!(envelope["error"]["exit_code"], exit::USAGE);
}

#[test]
fn a_short_session_id_no_session_starts_with_is_not_found() {
    let fixture = fixture();
    let mut client = InProcessClient::new(&fixture.backend);

    let outcome = run(&mut client, &["status", "--session", "ffffffff"]);
    assert_eq!(outcome.code, exit::GONE, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert!(outcome.stderr.contains("not_found"), "{}", outcome.stderr);
    assert!(
        outcome.stderr.contains("no session starts with 'ffffffff'"),
        "{}",
        outcome.stderr
    );

    let as_json = run(&mut client, &["status", "--session", "ffffffff", "--json"]);
    assert_eq!(as_json.code, exit::GONE, "{}", as_json.stderr);
    let envelope = json_envelope(&as_json);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["code"], "not_found");
    assert_eq!(envelope["error"]["exit_code"], exit::GONE);
}

#[test]
fn a_short_session_id_archives_and_deletes_the_one_session_it_names() {
    let (fixture, directory) = persistent_fixture("short-lifecycle");
    let session_id = fixture.session.id;
    let short = short_session_id(session_id);
    let mut client = InProcessClient::new(&fixture.backend);

    let archived = run(&mut client, &["session", "archive", &short]);
    assert_eq!(archived.code, exit::OK, "{}", archived.stderr);
    assert_eq!(
        archived.stdout,
        format!("archived {session_id}\nretained 0 worktrees\n")
    );
    assert_eq!(
        session_snapshot(&fixture.control, session_id).state,
        AgentSessionState::Archived
    );

    // An archived session is still listed, so its prefix still names it: the
    // deletion resolves rather than reporting the session as gone.
    let deleted = run(&mut client, &["delete", &short]);
    assert_eq!(deleted.code, exit::OK, "{}", deleted.stderr);
    assert!(
        deleted.stdout.contains(&format!("deleted {session_id}")),
        "{}",
        deleted.stdout
    );

    close_persistent_fixture(fixture, directory);
}

#[test]
fn a_short_session_id_addresses_the_project_of_that_session() {
    let (fixture, directory) = persistent_fixture("short-project");
    let session = fixture.session.id;
    let project_id = ProjectId::from_uuid(*session.as_uuid());
    let mut client = InProcessClient::new(&fixture.backend);

    let get = run(&mut client, &["project", "get", &short_session_id(session)]);
    assert_eq!(get.code, exit::OK, "{}", get.stderr);
    assert_eq!(
        get.stdout,
        format!(
            "project {project_id} root {session} parent -\n\
             agent {session} idle depth 1 parent -\n\
             child-model default -\n"
        )
    );

    close_persistent_fixture(fixture, directory);
}

#[test]
fn run_resolves_a_short_project_id_before_it_creates_the_sub_project() {
    let (fixture, directory) = persistent_fixture("short-run-project");
    let workspace = fixture.workspace.id.to_string();
    let project = fixture.session.id;
    let mut client = InProcessClient::new(&fixture.backend);

    let created = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--project",
            &short_session_id(project),
            "--name",
            "short project stream",
            "--task",
            "add the flag",
            "--model",
            "deterministic/demo",
        ],
    );
    assert_eq!(created.code, exit::OK, "{}", created.stderr);
    let printed = lines(&created.stdout);
    assert_eq!(printed.len(), 3, "{}", created.stdout);
    assert!(printed[1].starts_with("run "), "{}", created.stdout);
    assert_eq!(printed[2], format!("parent {project}"));
    let child = printed_session(&created.stdout);
    assert_eq!(
        project_of(&fixture.control, child)
            .parent_project_id
            .map(|id| *id.as_uuid()),
        Some(*project.as_uuid()),
        "the sub project hangs under the project the prefix named"
    );

    close_persistent_fixture(fixture, directory);
}

#[test]
fn every_session_input_accepts_a_short_prefix_and_a_typo_is_still_refused() {
    let prefix = "08bb3935";
    let run_id = "11111111-2222-4333-8444-555555555555";
    let workspace = "66666666-7777-4888-8999-aaaaaaaaaaaa";
    let task = "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff";
    for arguments in [
        vec!["get", prefix],
        vec!["events", "--session", prefix],
        vec!["peek", "--session", prefix],
        vec!["wait", "--session", prefix],
        vec!["status", "--session", prefix],
        vec!["liveness", "--session", prefix],
        vec!["result", "--session", prefix],
        vec!["stop", "--run", run_id, "--session", prefix, "--archive"],
        vec!["session", "archive", prefix],
        vec!["session", "delete", prefix],
        vec!["delete", prefix],
        vec!["project", "get", prefix],
        vec!["project", "tree", prefix],
        vec!["project", "tasks", prefix],
        vec!["project", "children", prefix],
        vec!["project", "messages", prefix],
        vec!["project", "send", prefix, "--text", "go"],
        vec!["project", "archive", prefix],
        vec!["project", "delete", prefix],
        vec!["project", "models", "get", prefix],
        vec![
            "project",
            "models",
            "set",
            prefix,
            "--child-model",
            "deterministic/demo",
        ],
        vec!["project", "worktrees", prefix],
        vec!["project", "worktree", "get", prefix, "--task", task],
        vec!["project", "worktree", "diff", prefix, "--task", task],
        vec!["project", "worktree", "integrate", prefix, "--task", task],
        vec![
            "project", "worktree", "cleanup", prefix, "--task", task, "--keep",
        ],
        vec!["project", "child", "pause", task, "--session", prefix],
        vec![
            "run",
            "--workspace",
            workspace,
            "--task",
            "a task",
            "--project",
            prefix,
        ],
    ] {
        let parsed = invocation(&arguments);
        assert!(
            parsed.verb.needs_session_resolution(),
            "{arguments:?} keeps the prefix for resolution"
        );
    }

    // A full id has nothing to resolve, which is the path it took before.
    assert!(
        !invocation(&["get", "08bb3935-b46d-4dc1-bde9-9bb0638f1a9f"])
            .verb
            .needs_session_resolution()
    );
    assert!(
        !invocation(&["status", "--session", &AgentSessionId::new().to_string()])
            .verb
            .needs_session_resolution()
    );

    // A token that is neither a full id nor a prefix is still the usage error
    // it was, so a typo never reaches the worker as a listing.
    assert!(parse_error(&["get", "not-a-session"]).contains("is not a valid session id"));
    assert!(parse_error(&["get", ""]).contains("is not a valid session id"));
    assert!(parse_error(&["status", "--session", "loom"]).contains("is not a valid session id"));
}

/// A fake worker client for the GitHub Copilot device-login tests. Never talks
/// to GitHub; returns clearly fake placeholders (`USER-CODE`,
/// `https://example.test/device`) and scripted status transitions.
struct StubCopilotClient {
    login_id: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    interval: u64,
    statuses: std::collections::VecDeque<loom_protocol::GitHubCopilotLoginStatus>,
    deny_capability: bool,
    secure_for_secrets: bool,
    recorded_requests: Vec<ClientRequest>,
    on_poll: Option<Box<dyn FnMut()>>,
}

impl StubCopilotClient {
    fn new(statuses: impl IntoIterator<Item = loom_protocol::GitHubCopilotLoginStatus>) -> Self {
        Self {
            login_id: "login-fake-1".to_owned(),
            user_code: "USER-CODE".to_owned(),
            verification_uri: "https://example.test/device".to_owned(),
            expires_in: 900,
            interval: 5,
            statuses: statuses.into_iter().collect(),
            deny_capability: false,
            secure_for_secrets: true,
            recorded_requests: Vec::new(),
            on_poll: None,
        }
    }
}

impl Client for StubCopilotClient {
    fn is_secure_for_secrets(&self) -> bool {
        self.secure_for_secrets
    }

    fn request<'a>(
        &'a mut self,
        envelope: RequestEnvelope,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ResponseEnvelope, loom_core::LoomError>> + 'a>,
    > {
        self.recorded_requests.push(envelope.request.clone());
        let response = match envelope.request {
            ClientRequest::Control(ControlRequest::Negotiate { capabilities, .. }) => {
                let granted = if self.deny_capability {
                    CapabilitySet::new([Capability::JsonProtocol])
                } else {
                    capabilities
                };
                ResponseEnvelope::success(
                    envelope.request_id,
                    ServerResponse::Control(ControlResponse::Negotiated(
                        loom_protocol::NegotiationResult {
                            protocol_version: CURRENT_PROTOCOL_VERSION,
                            capabilities: granted,
                        },
                    )),
                )
            }
            ClientRequest::Provider(loom_protocol::ProviderRequest::StartGitHubCopilotLogin) => {
                if self.deny_capability {
                    ResponseEnvelope::failure(
                        envelope.request_id,
                        loom_core::LoomError::new(
                            loom_core::ErrorCode::CapabilityDenied,
                            "missing capability configure_providers",
                            false,
                        ),
                    )
                } else {
                    ResponseEnvelope::success(
                        envelope.request_id,
                        ServerResponse::Provider(
                            loom_protocol::ProviderResponse::GitHubCopilotLoginStarted {
                                login_id: self.login_id.clone(),
                                user_code: self.user_code.clone(),
                                verification_uri: self.verification_uri.clone(),
                                expires_in: self.expires_in,
                                interval: self.interval,
                            },
                        ),
                    )
                }
            }
            ClientRequest::Provider(
                loom_protocol::ProviderRequest::GetGitHubCopilotLoginStatus { .. },
            ) => {
                if let Some(callback) = self.on_poll.as_mut() {
                    callback();
                }
                if self.deny_capability {
                    ResponseEnvelope::failure(
                        envelope.request_id,
                        loom_core::LoomError::new(
                            loom_core::ErrorCode::CapabilityDenied,
                            "missing capability configure_providers",
                            false,
                        ),
                    )
                } else {
                    let status = self
                        .statuses
                        .pop_front()
                        .unwrap_or(loom_protocol::GitHubCopilotLoginStatus::Pending);
                    ResponseEnvelope::success(
                        envelope.request_id,
                        ServerResponse::Provider(
                            loom_protocol::ProviderResponse::GitHubCopilotLoginStatus { status },
                        ),
                    )
                }
            }
            other => panic!("unexpected request sent by providers login verb: {other:?}"),
        };
        Box::pin(async move { Ok(response) })
    }
}

fn assert_no_token_fields(output: &str) {
    for forbidden in [
        "access_token",
        "ConfigureGitHubCopilot",
        "credential_id",
        "api_key",
        "gho_",
        "ghp_",
    ] {
        assert!(
            !output.contains(forbidden),
            "output must never contain '{forbidden}': {output}"
        );
    }
}

#[test]
fn providers_login_help_and_parse_surface() {
    assert!(args::HELP.contains("providers login --provider github-copilot"));
    assert!(args::HELP.contains("providers login-status --login-id"));
    assert!(args::HELP.contains("not api-key-configurable"));

    let login_help = args::help_text(&owned(&["providers", "login", "--help"]));
    assert!(login_help.starts_with("Usage: loom-cli providers login"));
    assert!(login_help.contains("--no-wait"));
    assert!(login_help.contains("--timeout"));
    assert!(login_help.contains("wss:// or loopback ws://"));

    let status_help = args::help_text(&owned(&["providers", "login-status", "--help"]));
    assert!(status_help.starts_with("Usage: loom-cli providers login-status"));
    assert!(status_help.contains("--login-id"));

    let parsed = invocation(&[
        "providers",
        "login",
        "--provider",
        "github-copilot",
        "--timeout",
        "30",
    ]);
    assert!(matches!(
        parsed.verb,
        Verb::ProvidersLogin(args::ProviderLoginArgs {
            ref provider,
            no_wait: false,
            timeout_secs: Some(30),
        }) if provider == "github-copilot"
    ));

    let no_wait = invocation(&[
        "providers",
        "login",
        "--provider",
        "github-copilot",
        "--no-wait",
    ]);
    assert!(matches!(
        no_wait.verb,
        Verb::ProvidersLogin(args::ProviderLoginArgs {
            ref provider,
            no_wait: true,
            timeout_secs: None,
        }) if provider == "github-copilot"
    ));

    let status = invocation(&["providers", "login-status", "--login-id", "login-fake-1"]);
    assert!(matches!(
        status.verb,
        Verb::ProvidersLoginStatus { ref login_id } if login_id == "login-fake-1"
    ));

    // Rejected inputs: wrong provider, key/env flags, invalid timeout, conflicting flags.
    assert!(parse_error(&["providers", "login"]).contains("--provider"));
    assert!(
        parse_error(&["providers", "login", "--provider", "openai"]).contains("github-copilot")
    );
    assert!(
        parse_error(&["providers", "login", "--provider", "github-repository"])
            .contains("github-copilot")
    );
    assert!(
        parse_error(&[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--from-env",
            "GITHUB_TOKEN",
        ])
        .contains("does not apply")
    );
    assert!(
        parse_error(&[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--key-file",
            "/tmp/fake.key",
        ])
        .contains("does not apply")
    );
    assert!(
        parse_error(&[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--key",
            "fake",
        ])
        .contains("must not be passed on the command line")
    );
    assert!(
        parse_error(&[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--timeout",
            "0",
        ])
        .contains("greater than zero")
    );
    assert!(
        parse_error(&[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--no-wait",
            "--timeout",
            "10",
        ])
        .contains("--no-wait")
    );
    assert!(parse_error(&["providers", "login-status"]).contains("--login-id"));
    assert!(
        parse_error(&["providers", "login-status", "--login-id", "   "])
            .contains("must not be empty")
    );
}

#[tokio::test]
async fn providers_login_polls_until_configured_and_never_emits_tokens() {
    use loom_protocol::GitHubCopilotLoginStatus as Status;

    let mut client = StubCopilotClient::new([Status::Pending, Status::Configured]);
    client.interval = 1;
    let text = run_async(
        &mut client,
        &["providers", "login", "--provider", "github-copilot"],
    )
    .await;
    assert_eq!(text.code, exit::OK, "{}", text.stderr);
    assert_eq!(text.stderr, "");
    assert_eq!(
        text.stdout,
        "url https://example.test/device\nuser_code USER-CODE\nstatus configured\n"
    );
    assert_no_token_fields(&text.stdout);
    assert_no_token_fields(&text.stderr);

    // `--json` without `--no-wait` must write and flush the public verification
    // URL and user code to stderr *before* polling begins so a human sees the
    // code while stdout stays a single final JSON envelope.
    struct SharedWriter(Rc<RefCell<Vec<u8>>>);
    impl std::io::Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let stderr_buf = Rc::new(RefCell::new(Vec::new()));
    let seen_before_poll = Rc::new(Cell::new(false));
    let mut json_client = StubCopilotClient::new([Status::Pending, Status::Configured]);
    json_client.interval = 1;
    let stderr_check = Rc::clone(&stderr_buf);
    let seen_flag = Rc::clone(&seen_before_poll);
    json_client.on_poll = Some(Box::new(move || {
        let text = String::from_utf8_lossy(&stderr_check.borrow()).into_owned();
        if text.contains("url https://example.test/device\n")
            && text.contains("user_code USER-CODE\n")
        {
            seen_flag.set(true);
        }
    }));

    let mut out = Vec::new();
    let mut err_writer = SharedWriter(Rc::clone(&stderr_buf));
    let code = run_command(
        &mut json_client,
        &owned(&[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--json",
        ]),
        &mut out,
        &mut err_writer,
    )
    .await;
    let json_outcome = Outcome {
        code,
        stdout: String::from_utf8(out).expect("UTF-8 stdout"),
        stderr: String::from_utf8(stderr_buf.borrow().clone()).expect("UTF-8 stderr"),
    };
    assert_eq!(json_outcome.code, exit::OK, "{}", json_outcome.stderr);
    assert!(
        seen_before_poll.get(),
        "url and user_code must be written to stderr before the first status poll: {:?}",
        json_outcome.stderr
    );
    assert_eq!(
        json_outcome.stderr,
        "url https://example.test/device\nuser_code USER-CODE\nlogin_id login-fake-1\n"
    );
    let envelope = json_envelope(&json_outcome);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["verb"], "providers login");
    assert_eq!(envelope["data"]["provider"], "github-copilot");
    assert_eq!(envelope["data"]["login_id"], "login-fake-1");
    assert_eq!(envelope["data"]["url"], "https://example.test/device");
    assert_eq!(envelope["data"]["user_code"], "USER-CODE");
    assert_eq!(envelope["data"]["expires_in"], 900);
    assert_eq!(envelope["data"]["interval"], 1);
    assert_eq!(envelope["data"]["status"], "configured");
    assert_no_token_fields(&json_outcome.stdout);
    assert_no_token_fields(&json_outcome.stderr);

    // Wire strings containing control characters / newlines are escaped in text output.
    let mut hostile_client = StubCopilotClient::new([]);
    hostile_client.verification_uri = "https://example.test/device\ninjected".to_owned();
    hostile_client.user_code = "USER\rCODE".to_owned();
    let escaped = run_async(
        &mut hostile_client,
        &[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--no-wait",
        ],
    )
    .await;
    assert_eq!(escaped.code, exit::OK, "{}", escaped.stderr);
    assert_eq!(
        escaped.stdout,
        "url https://example.test/device\\ninjected\nuser_code USER\\rCODE\nlogin_id login-fake-1\n"
    );
}

#[tokio::test]
async fn providers_login_reports_worker_failure_with_distinct_nonzero_exit() {
    use loom_protocol::GitHubCopilotLoginStatus as Status;

    let mut client = StubCopilotClient::new([Status::Failed {
        message: "authorization expired".to_owned(),
    }]);
    let text = run_async(
        &mut client,
        &["providers", "login", "--provider", "github-copilot"],
    )
    .await;
    assert_ne!(text.code, exit::OK);
    assert_ne!(text.code, exit::TIMEOUT);
    assert_eq!(text.code, exit::INTERNAL);
    assert!(text.stdout.contains("https://example.test/device"));
    assert!(text.stdout.contains("USER-CODE"));
    assert!(
        text.stderr.contains("authorization expired"),
        "{}",
        text.stderr
    );
    assert_no_token_fields(&text.stdout);
    assert_no_token_fields(&text.stderr);

    let mut json_client = StubCopilotClient::new([Status::Failed {
        message: "authorization expired".to_owned(),
    }]);
    let json_outcome = run_async(
        &mut json_client,
        &[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--json",
        ],
    )
    .await;
    assert_eq!(json_outcome.code, exit::INTERNAL);
    let envelope = json_envelope(&json_outcome);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["verb"], "providers login");
    assert_eq!(envelope["error"]["exit_code"], exit::INTERNAL);
    assert!(
        envelope["error"]["message"]
            .as_str()
            .unwrap()
            .contains("authorization expired")
    );
    assert_no_token_fields(&json_outcome.stdout);
}

#[tokio::test]
async fn providers_login_times_out_with_deadline_exceeded_exit_4() {
    // Explicit --timeout bounds the poll.
    let mut client = StubCopilotClient::new([]);
    client.interval = 1;
    let outcome = run_async(
        &mut client,
        &[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--timeout",
            "1",
            "--json",
        ],
    )
    .await;
    assert_eq!(outcome.code, exit::TIMEOUT);
    let envelope = json_envelope(&outcome);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["code"], "deadline_exceeded");
    assert_eq!(envelope["error"]["exit_code"], exit::TIMEOUT);
    assert_eq!(envelope["error"]["retryable"], true);
    assert_no_token_fields(&outcome.stdout);

    // Omitting --timeout defaults to the start response's expires_in.
    let mut default_client = StubCopilotClient::new([]);
    default_client.expires_in = 1;
    default_client.interval = 1;
    let default_outcome = run_async(
        &mut default_client,
        &["providers", "login", "--provider", "github-copilot"],
    )
    .await;
    assert_eq!(default_outcome.code, exit::TIMEOUT);
    assert!(
        default_outcome.stderr.contains("deadline_exceeded"),
        "{}",
        default_outcome.stderr
    );
    assert_no_token_fields(&default_outcome.stdout);
    assert_no_token_fields(&default_outcome.stderr);
}

#[tokio::test]
async fn providers_login_no_wait_and_login_status_transitions() {
    use loom_protocol::GitHubCopilotLoginStatus as Status;

    // --no-wait starts and exits 0 without polling status.
    let mut start_client = StubCopilotClient::new([]);
    let started_json = run_async(
        &mut start_client,
        &[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--no-wait",
            "--json",
        ],
    )
    .await;
    assert_eq!(started_json.code, exit::OK, "{}", started_json.stderr);
    assert_eq!(
        start_client.recorded_requests.len(),
        2,
        "only Negotiate and StartGitHubCopilotLogin should be sent under --no-wait"
    );
    let envelope = json_envelope(&started_json);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["verb"], "providers login");
    assert_eq!(envelope["data"]["provider"], "github-copilot");
    assert_eq!(envelope["data"]["login_id"], "login-fake-1");
    assert_eq!(envelope["data"]["url"], "https://example.test/device");
    assert_eq!(envelope["data"]["user_code"], "USER-CODE");
    assert_eq!(envelope["data"]["expires_in"], 900);
    assert_eq!(envelope["data"]["interval"], 5);
    assert_eq!(envelope["data"]["status"], "pending");
    assert_no_token_fields(&started_json.stdout);

    let mut text_start_client = StubCopilotClient::new([]);
    let started_text = run_async(
        &mut text_start_client,
        &[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--no-wait",
        ],
    )
    .await;
    assert_eq!(started_text.code, exit::OK, "{}", started_text.stderr);
    assert_eq!(
        started_text.stdout,
        "url https://example.test/device\nuser_code USER-CODE\nlogin_id login-fake-1\n"
    );
    assert_no_token_fields(&started_text.stdout);

    // Poll separately with `providers login-status`: pending -> configured -> failed.
    let mut poll_client = StubCopilotClient::new([
        Status::Pending,
        Status::Pending,
        Status::Configured,
        Status::Configured,
        Status::Failed {
            message: "denied by user".to_owned(),
        },
        Status::Failed {
            message: "denied by user".to_owned(),
        },
    ]);

    let pending_text = run_async(
        &mut poll_client,
        &["providers", "login-status", "--login-id", "login-fake-1"],
    )
    .await;
    assert_eq!(pending_text.code, exit::TIMEOUT);
    assert_eq!(pending_text.stdout, "pending\n");
    assert_eq!(pending_text.stderr, "");

    let pending_json = run_async(
        &mut poll_client,
        &[
            "providers",
            "login-status",
            "--login-id",
            "login-fake-1",
            "--json",
        ],
    )
    .await;
    assert_eq!(pending_json.code, exit::TIMEOUT);
    let envelope = json_envelope(&pending_json);
    assert_eq!(envelope["verb"], "providers login-status");
    assert_eq!(envelope["data"]["login_id"], "login-fake-1");
    assert_eq!(envelope["data"]["status"], "pending");
    assert!(envelope["data"].get("message").is_none());
    assert_no_token_fields(&pending_json.stdout);

    let configured_text = run_async(
        &mut poll_client,
        &["providers", "login-status", "--login-id", "login-fake-1"],
    )
    .await;
    assert_eq!(configured_text.code, exit::OK);
    assert_eq!(configured_text.stdout, "configured\n");

    let configured_json = run_async(
        &mut poll_client,
        &[
            "providers",
            "login-status",
            "--login-id",
            "login-fake-1",
            "--json",
        ],
    )
    .await;
    assert_eq!(configured_json.code, exit::OK);
    let envelope = json_envelope(&configured_json);
    assert_eq!(envelope["data"]["login_id"], "login-fake-1");
    assert_eq!(envelope["data"]["status"], "configured");
    assert!(envelope["data"].get("message").is_none());
    assert_no_token_fields(&configured_json.stdout);

    let failed_text = run_async(
        &mut poll_client,
        &["providers", "login-status", "--login-id", "login-fake-1"],
    )
    .await;
    assert_eq!(failed_text.code, exit::INTERNAL);
    assert_eq!(failed_text.stdout, "failed\n");

    let failed_json = run_async(
        &mut poll_client,
        &[
            "providers",
            "login-status",
            "--login-id",
            "login-fake-1",
            "--json",
        ],
    )
    .await;
    assert_eq!(failed_json.code, exit::INTERNAL);
    let envelope = json_envelope(&failed_json);
    assert_eq!(envelope["data"]["login_id"], "login-fake-1");
    assert_eq!(envelope["data"]["status"], "failed");
    assert_eq!(envelope["data"]["message"], "denied by user");
    assert_no_token_fields(&failed_json.stdout);
}

#[tokio::test]
async fn providers_login_refuses_insecure_remote_urls_even_with_override_flag() {
    for insecure_url in [
        "ws://worker.example/ws",
        "ws://100.64.0.1:8765/ws",
        "ws://user:pass@localhost/ws",
        "wss:///ws",
    ] {
        let mut client = StubCopilotClient::new([]);
        let login = run_async(
            &mut client,
            &[
                "--connect",
                insecure_url,
                "--allow-insecure-remote",
                "providers",
                "login",
                "--provider",
                "github-copilot",
                "--no-wait",
            ],
        )
        .await;
        assert_eq!(login.code, exit::USAGE, "{insecure_url}: {}", login.stderr);
        assert!(
            login.stderr.contains("wss:// or loopback ws://"),
            "{insecure_url}: {}",
            login.stderr
        );
        assert!(
            client.recorded_requests.is_empty(),
            "no request may be sent over insecure URL {insecure_url}"
        );

        let status = run_async(
            &mut client,
            &[
                "--connect",
                insecure_url,
                "--allow-insecure-remote",
                "providers",
                "login-status",
                "--login-id",
                "login-fake-1",
            ],
        )
        .await;
        assert_eq!(
            status.code,
            exit::USAGE,
            "{insecure_url}: {}",
            status.stderr
        );
        assert!(
            client.recorded_requests.is_empty(),
            "no status request may be sent over insecure URL {insecure_url}"
        );
    }

    // `run_remote` (used by loom-mcp) must also refuse before attempting to connect,
    // even when `allow_insecure_remote` is true — AND even if `arguments` carries a
    // spoofed loopback `--connect` flag.
    for remote_args in [
        owned(&[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--no-wait",
        ]),
        owned(&[
            "--connect",
            "ws://127.0.0.1:8765/ws",
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--no-wait",
        ]),
        owned(&[
            "--connect",
            "ws://127.0.0.1:8765/ws",
            "providers",
            "login-status",
            "--login-id",
            "login-fake-1",
        ]),
    ] {
        let remote = crate::cli::run_remote(
            &remote_args,
            "ws://worker.example/ws",
            "fake-bearer-for-test",
            true,
            None,
            None,
        )
        .await;
        assert_eq!(remote.exit_code, exit::USAGE, "{remote_args:?}");
        let failure = remote.result.err().expect("insecure URL must fail");
        assert_eq!(failure.code(), "invalid_request");
        assert!(
            failure.message().contains("wss:// or loopback ws://"),
            "{}",
            failure.message()
        );
    }

    // `cli::execute` against an insecure remote client (where `is_secure_for_secrets()`
    // is false) must be refused even when `--connect` is omitted or set to loopback,
    // including through `Wrapped<C>`.
    for exec_args in [
        owned(&[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--no-wait",
        ]),
        owned(&[
            "--connect",
            "ws://127.0.0.1:8765/ws",
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--no-wait",
        ]),
        owned(&["providers", "login-status", "--login-id", "login-fake-1"]),
    ] {
        let mut insecure_client = StubCopilotClient::new([]);
        insecure_client.secure_for_secrets = false;
        let execution = crate::cli::execute(&mut insecure_client, &exec_args).await;
        assert_eq!(execution.exit_code, exit::USAGE, "{exec_args:?}");
        let failure = execution.result.err().expect("insecure client must fail");
        assert_eq!(failure.code(), "invalid_request");
        assert!(
            failure.message().contains("wss:// or loopback ws://"),
            "{}",
            failure.message()
        );
        assert!(
            insecure_client.recorded_requests.is_empty(),
            "no request may be sent over an insecure client"
        );

        let mut inner = StubCopilotClient::new([]);
        inner.secure_for_secrets = false;
        let mut wrapped = Wrapped::new(inner);
        let wrapped_exec = crate::cli::execute(&mut wrapped, &exec_args).await;
        assert_eq!(wrapped_exec.exit_code, exit::USAGE, "{exec_args:?}");
    }

    // Secure URLs (wss:// and loopback ws://) are accepted.
    for secure_url in [
        "wss://worker.example/ws",
        "ws://127.0.0.1:8765/ws",
        "ws://localhost:8765/ws",
        "ws://[::1]:8765/ws",
    ] {
        let mut client = StubCopilotClient::new([]);
        let outcome = run_async(
            &mut client,
            &[
                "--connect",
                secure_url,
                "providers",
                "login",
                "--provider",
                "github-copilot",
                "--no-wait",
            ],
        )
        .await;
        assert_eq!(outcome.code, exit::OK, "{secure_url}: {}", outcome.stderr);
    }
}

#[tokio::test]
async fn providers_login_negotiates_configure_providers_and_fails_clearly_when_denied() {
    let mut client = StubCopilotClient::new([]);
    client.deny_capability = true;
    let outcome = run_async(
        &mut client,
        &[
            "providers",
            "login",
            "--provider",
            "github-copilot",
            "--no-wait",
            "--json",
        ],
    )
    .await;
    assert_eq!(outcome.code, exit::BLOCKED);
    let envelope = json_envelope(&outcome);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["code"], "capability_denied");
    assert!(
        matches!(
            client.recorded_requests.first(),
            Some(ClientRequest::Control(ControlRequest::Negotiate { capabilities, .. }))
                if capabilities.contains(Capability::ConfigureProviders)
        ),
        "must negotiate configure_providers"
    );

    let mut status_client = StubCopilotClient::new([]);
    status_client.deny_capability = true;
    let status_outcome = run_async(
        &mut status_client,
        &[
            "providers",
            "login-status",
            "--login-id",
            "login-fake-1",
            "--json",
        ],
    )
    .await;
    assert_eq!(status_outcome.code, exit::BLOCKED);
    let envelope = json_envelope(&status_outcome);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["code"], "capability_denied");
}

#[test]
fn supervisor_policy_get_set_and_decisions_json_match_pinned_snapshots() {
    let backend = InProcessBackend::new();
    let mut client = InProcessClient::new(&backend);

    // Create a workspace and session so we have a real workspace scope.
    let admin = backend.connect();
    let _ = admin.request(RequestEnvelope::new(ClientRequest::Control(
        ControlRequest::Negotiate {
            client_version: CURRENT_PROTOCOL_VERSION,
            capabilities: CapabilitySet::new([
                Capability::ManageWorkspaces,
                Capability::CreateAgentSession,
                Capability::ReadSupervisorDecisions,
                Capability::ConfigureSupervisor,
            ]),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(ws)) = admin
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "cli-sup".to_owned(),
            },
        )))
        .result
        .unwrap()
    else {
        panic!("expected WorkspaceCreated");
    };
    let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) = admin
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateAgentSessionInWorkspace {
                workspace_id: ws.id,
                name: "cli-session".to_owned(),
            },
        )))
        .result
        .unwrap()
    else {
        panic!("expected AgentSessionCreated");
    };

    let ws_str = ws.id.to_string();

    // 0. Global `--help` documents the supervisor policy allowlist merge sub-verbs.
    let help = run(&mut client, &["--help"]);
    assert_eq!(help.code, exit::OK, "stderr: {}", help.stderr);
    for needle in [
        "supervisor policy get",
        "supervisor policy set",
        "supervisor policy allow-tool",
        "supervisor policy deny-tool",
        "supervisor policy allow-command",
        "supervisor policy remove-command",
        "supervisor policy set-model",
        "supervisor policy unset-model",
    ] {
        assert!(
            help.stdout.contains(needle),
            "expected `--help` to mention '{needle}'"
        );
    }

    // 1. `supervisor policy get` before any policy is stored -> dormant default snapshot + catalog.
    let catalog = loom_protocol::SupervisorAllowlistCatalog::current();
    let get_before = run(
        &mut client,
        &["supervisor", "policy", "get", "--workspace", &ws_str],
    );
    assert_eq!(get_before.code, exit::OK, "stderr: {}", get_before.stderr);
    assert_eq!(
        get_before.stdout,
        format!(
            "scope workspace:{ws_str}\n\
             version 0\n\
             stored false\n\
             afk.enabled false\n\
             afk.read_only_auto_approve true\n\
             afk.question_strategy escalate\n\
             afk.deny_after_secs 300\n\
             afk.carry_on_message User is away; skip this change for now and carry on with read-only work or other tasks.\n\
             afk.extra_read_only_tools none\n\
             afk.extra_read_only_commands none\n\
             hung_watch.enabled true\n\
             hung_watch.threshold_secs 300\n\
             usage_guard.enabled true\n\
             usage_guard.warn_at_pct 80\n\
             model_preferences none\n\
             catalog.builtin_read_only_tools {}\n\
             catalog.builtin_read_only_commands {}\n\
             catalog.forbidden_tools {}\n\
             catalog.forbidden_commands {}\n",
            catalog.builtin_read_only_tools.join(","),
            catalog.builtin_read_only_commands.join(","),
            catalog.forbidden_tools.join(","),
            catalog.forbidden_commands.join(","),
        )
    );

    let get_json = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "get",
            "--workspace",
            &ws_str,
            "--json",
        ],
    );
    assert_eq!(get_json.code, exit::OK, "stderr: {}", get_json.stderr);
    let get_json_env = json_envelope(&get_json);
    assert_eq!(
        get_json_env["data"]["catalog"],
        serde_json::to_value(&catalog).unwrap()
    );

    // 2. `supervisor policy set` updates fields and increments version to 1.
    let set_out = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "set",
            "--workspace",
            &ws_str,
            "--afk",
            "true",
            "--question-strategy",
            "simplest",
            "--deny-after",
            "45",
            "--carry-on-message",
            "AFK carry on",
            "--hung-threshold",
            "180",
            "--usage-warn-pct",
            "85",
        ],
    );
    assert_eq!(set_out.code, exit::OK, "stderr: {}", set_out.stderr);
    assert_eq!(
        set_out.stdout,
        format!(
            "scope workspace:{ws_str}\n\
             version 1\n\
             stored true\n\
             afk.enabled true\n\
             afk.read_only_auto_approve true\n\
             afk.question_strategy simplest\n\
             afk.deny_after_secs 45\n\
             afk.carry_on_message AFK carry on\n\
             afk.extra_read_only_tools none\n\
             afk.extra_read_only_commands none\n\
             hung_watch.enabled true\n\
             hung_watch.threshold_secs 180\n\
             usage_guard.enabled true\n\
             usage_guard.warn_at_pct 85\n\
             model_preferences none\n"
        )
    );

    // 2b. Server-side merge sub-verbs: allow-tool, allow-command, deny-tool, remove-command.
    let allow_tool_out = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "allow-tool",
            "--workspace",
            &ws_str,
            "--tool",
            "custom_inspector",
        ],
    );
    assert_eq!(
        allow_tool_out.code,
        exit::OK,
        "stderr: {}",
        allow_tool_out.stderr
    );
    assert_eq!(
        allow_tool_out.stdout,
        format!(
            "scope workspace:{ws_str}\n\
             version 2\n\
             stored true\n\
             afk.enabled true\n\
             afk.read_only_auto_approve true\n\
             afk.question_strategy simplest\n\
             afk.deny_after_secs 45\n\
             afk.carry_on_message AFK carry on\n\
             afk.extra_read_only_tools custom_inspector\n\
             afk.extra_read_only_commands none\n\
             hung_watch.enabled true\n\
             hung_watch.threshold_secs 180\n\
             usage_guard.enabled true\n\
             usage_guard.warn_at_pct 85\n\
             model_preferences none\n"
        )
    );

    let allow_cmd_out = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "allow-command",
            "--workspace",
            &ws_str,
            "--command",
            "jq",
            "--expected-version",
            "2",
        ],
    );
    assert_eq!(
        allow_cmd_out.code,
        exit::OK,
        "stderr: {}",
        allow_cmd_out.stderr
    );
    assert_eq!(
        allow_cmd_out.stdout,
        format!(
            "scope workspace:{ws_str}\n\
             version 3\n\
             stored true\n\
             afk.enabled true\n\
             afk.read_only_auto_approve true\n\
             afk.question_strategy simplest\n\
             afk.deny_after_secs 45\n\
             afk.carry_on_message AFK carry on\n\
             afk.extra_read_only_tools custom_inspector\n\
             afk.extra_read_only_commands jq\n\
             hung_watch.enabled true\n\
             hung_watch.threshold_secs 180\n\
             usage_guard.enabled true\n\
             usage_guard.warn_at_pct 85\n\
             model_preferences none\n"
        )
    );

    // Forbidden tool and command are rejected cleanly without bumping version.
    let forbidden_tool = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "allow-tool",
            "--workspace",
            &ws_str,
            "--tool",
            "run_command",
            "--json",
        ],
    );
    assert_eq!(
        forbidden_tool.code,
        exit::for_code(loom_core::ErrorCode::InvalidRequest)
    );
    let forbidden_tool_json = json_envelope(&forbidden_tool);
    assert_eq!(forbidden_tool_json["ok"], false);
    assert_eq!(forbidden_tool_json["verb"], "supervisor policy allow-tool");
    assert_eq!(forbidden_tool_json["error"]["code"], "invalid_request");

    let forbidden_cmd = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "allow-command",
            "--workspace",
            &ws_str,
            "--command",
            "bash",
            "--json",
        ],
    );
    assert_eq!(
        forbidden_cmd.code,
        exit::for_code(loom_core::ErrorCode::InvalidRequest)
    );
    let forbidden_cmd_json = json_envelope(&forbidden_cmd);
    assert_eq!(forbidden_cmd_json["ok"], false);
    assert_eq!(
        forbidden_cmd_json["verb"],
        "supervisor policy allow-command"
    );
    assert_eq!(forbidden_cmd_json["error"]["code"], "invalid_request");

    // Stale --expected-version on merge sub-verb fails with Conflict.
    let stale_merge = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "allow-command",
            "--workspace",
            &ws_str,
            "--command",
            "yq",
            "--expected-version",
            "1",
            "--json",
        ],
    );
    assert_eq!(
        stale_merge.code,
        exit::for_code(loom_core::ErrorCode::Conflict)
    );
    let stale_merge_json = json_envelope(&stale_merge);
    assert_eq!(stale_merge_json["ok"], false);
    assert_eq!(stale_merge_json["error"]["code"], "conflict");

    // Removing the extra tool and command preserves all other settings.
    let deny_tool_out = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "deny-tool",
            "--workspace",
            &ws_str,
            "--tool",
            "custom_inspector",
        ],
    );
    assert_eq!(
        deny_tool_out.code,
        exit::OK,
        "stderr: {}",
        deny_tool_out.stderr
    );
    assert!(deny_tool_out.stdout.contains("version 4\n"));
    assert!(
        deny_tool_out
            .stdout
            .contains("afk.extra_read_only_tools none\n")
    );
    assert!(
        deny_tool_out
            .stdout
            .contains("afk.extra_read_only_commands jq\n")
    );
    assert!(
        deny_tool_out
            .stdout
            .contains("afk.carry_on_message AFK carry on\n")
    );

    let remove_cmd_out = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "remove-command",
            "--workspace",
            &ws_str,
            "--command",
            "jq",
            "--json",
        ],
    );
    assert_eq!(
        remove_cmd_out.code,
        exit::OK,
        "stderr: {}",
        remove_cmd_out.stderr
    );
    let remove_cmd_json = json_envelope(&remove_cmd_out);
    assert_eq!(remove_cmd_json["ok"], true);
    assert_eq!(remove_cmd_json["verb"], "supervisor policy remove-command");
    assert_eq!(remove_cmd_json["data"]["version"], 5);
    assert_eq!(
        remove_cmd_json["data"]["policy"]["afk"]["extra_read_only_commands"],
        serde_json::json!([])
    );
    assert_eq!(
        remove_cmd_json["data"]["policy"]["afk"]["carry_on_message"],
        "AFK carry on"
    );

    // 2c. Model preferences sub-verbs: set-model, policy get plain-text + JSON,
    //     invalid kind/model/thinking, version conflict, and unset-model.
    let set_model_out = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "set-model",
            "--workspace",
            &ws_str,
            "--kind",
            "review",
            "--model",
            "anthropic/claude-sonnet-4",
            "--thinking",
            "high",
            "--fallback",
            "openai/gpt-5",
            "--fallback",
            "google/gemini-2.5-pro",
        ],
    );
    assert_eq!(
        set_model_out.code,
        exit::OK,
        "stderr: {}",
        set_model_out.stderr
    );
    assert_eq!(
        set_model_out.stdout,
        format!(
            "scope workspace:{ws_str}\n\
             version 6\n\
             stored true\n\
             afk.enabled true\n\
             afk.read_only_auto_approve true\n\
             afk.question_strategy simplest\n\
             afk.deny_after_secs 45\n\
             afk.carry_on_message AFK carry on\n\
             afk.extra_read_only_tools none\n\
             afk.extra_read_only_commands none\n\
             hung_watch.enabled true\n\
             hung_watch.threshold_secs 180\n\
             usage_guard.enabled true\n\
             usage_guard.warn_at_pct 85\n\
             model_preferences.review model=anthropic/claude-sonnet-4 thinking=high fallbacks=openai/gpt-5,google/gemini-2.5-pro\n"
        )
    );

    let get_with_model_out = run(
        &mut client,
        &["supervisor", "policy", "get", "--workspace", &ws_str],
    );
    assert_eq!(
        get_with_model_out.code,
        exit::OK,
        "stderr: {}",
        get_with_model_out.stderr
    );
    assert!(
        get_with_model_out.stdout.contains(
            "model_preferences.review model=anthropic/claude-sonnet-4 thinking=high \
             fallbacks=openai/gpt-5,google/gemini-2.5-pro\n"
        ),
        "unexpected policy get stdout:\n{}",
        get_with_model_out.stdout
    );

    let bad_kind_model = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "set-model",
            "--workspace",
            &ws_str,
            "--kind",
            "-bad",
            "--model",
            "openai/gpt-5",
            "--json",
        ],
    );
    assert_eq!(
        bad_kind_model.code,
        exit::for_code(loom_core::ErrorCode::InvalidRequest)
    );
    let bad_kind_json = json_envelope(&bad_kind_model);
    assert_eq!(bad_kind_json["ok"], false);
    assert_eq!(bad_kind_json["verb"], "supervisor policy set-model");
    assert_eq!(bad_kind_json["error"]["code"], "invalid_request");

    let bad_model_alias = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "set-model",
            "--workspace",
            &ws_str,
            "--kind",
            "plan",
            "--model",
            "current",
            "--json",
        ],
    );
    assert_eq!(
        bad_model_alias.code,
        exit::for_code(loom_core::ErrorCode::InvalidRequest)
    );
    assert_eq!(
        json_envelope(&bad_model_alias)["error"]["code"],
        "invalid_request"
    );

    let bad_thinking = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "set-model",
            "--workspace",
            &ws_str,
            "--kind",
            "plan",
            "--model",
            "openai/gpt-5",
            "--thinking",
            "ultra",
            "--json",
        ],
    );
    assert_eq!(bad_thinking.code, exit::USAGE);

    let model_conflict = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "set-model",
            "--workspace",
            &ws_str,
            "--kind",
            "cheap",
            "--model",
            "deepseek/deepseek-chat",
            "--expected-version",
            "1",
            "--json",
        ],
    );
    assert_eq!(
        model_conflict.code,
        exit::for_code(loom_core::ErrorCode::Conflict)
    );
    let model_conflict_json = json_envelope(&model_conflict);
    assert_eq!(model_conflict_json["ok"], false);
    assert_eq!(model_conflict_json["error"]["code"], "conflict");

    let unset_model_out = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "unset-model",
            "--workspace",
            &ws_str,
            "--kind",
            "review",
            "--json",
        ],
    );
    assert_eq!(
        unset_model_out.code,
        exit::OK,
        "stderr: {}",
        unset_model_out.stderr
    );
    let unset_model_json = json_envelope(&unset_model_out);
    assert_eq!(unset_model_json["ok"], true);
    assert_eq!(unset_model_json["verb"], "supervisor policy unset-model");
    assert_eq!(unset_model_json["data"]["version"], 7);
    assert!(
        unset_model_json["data"]["policy"]
            .get("model_preferences")
            .is_none_or(|value| value.as_object().is_some_and(|map| map.is_empty()))
    );
    assert_eq!(
        unset_model_json["data"]["policy"]["afk"]["carry_on_message"],
        "AFK carry on"
    );

    // 3. Stale --expected-version returns Conflict.
    let stale = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "set",
            "--workspace",
            &ws_str,
            "--expected-version",
            "0",
            "--afk",
            "false",
            "--json",
        ],
    );
    assert_eq!(stale.code, exit::for_code(loom_core::ErrorCode::Conflict));
    let stale_json = json_envelope(&stale);
    assert_eq!(stale_json["ok"], false);
    assert_eq!(stale_json["error"]["code"], "conflict");

    // 4. Seed one approval decision and one archive proposal, then snapshot `supervisor decisions --json`.
    let scope = loom_protocol::SupervisorScope::Workspace(ws.id);
    let run_id = RunId::new();
    let tool_call_id = ToolCallId::new();
    let approve_id = loom_core::SupervisorDecisionId::new();
    let proposal_decision_id = loom_core::SupervisorDecisionId::new();
    for decision in [
        loom_protocol::SupervisorDecisionRecord {
            id: approve_id,
            scope,
            workspace_id: ws.id,
            project_id: None,
            session_id: Some(session.id),
            run_id: Some(run_id),
            tool_call_id: Some(tool_call_id),
            policy_version: 1,
            action: loom_protocol::SupervisorAction::Approve {
                run_id,
                tool_call_id,
                reason: "AFK auto-approved read-only tool call 'read_file'".to_owned(),
            },
            outcome: loom_protocol::SupervisorDecisionOutcome::Applied,
            dedupe_key: None,
            created_at: Timestamp::from_unix_millis(1_700_000_000_000),
        },
        loom_protocol::SupervisorDecisionRecord {
            id: proposal_decision_id,
            scope,
            workspace_id: ws.id,
            project_id: None,
            session_id: Some(session.id),
            run_id: None,
            tool_call_id: None,
            policy_version: 1,
            action: loom_protocol::SupervisorAction::ProposeArchive {
                session_id: session.id,
                reason: "finished session".to_owned(),
            },
            outcome: loom_protocol::SupervisorDecisionOutcome::Recorded,
            dedupe_key: None,
            created_at: Timestamp::from_unix_millis(1_700_000_001_000),
        },
    ] {
        admin
            .request(RequestEnvelope::new(ClientRequest::Supervisor(
                loom_protocol::SupervisorRequest::RecordDecision {
                    decision: Box::new(decision),
                },
            )))
            .result
            .unwrap();
    }

    let decisions_json_out = run(
        &mut client,
        &["supervisor", "decisions", "--workspace", &ws_str, "--json"],
    );
    assert_eq!(
        decisions_json_out.code,
        exit::OK,
        "stderr: {}",
        decisions_json_out.stderr
    );
    let envelope = json_envelope(&decisions_json_out);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["verb"], "supervisor decisions");
    assert_eq!(
        envelope["data"]["overview"],
        serde_json::json!({
            "approved_count": 1,
            "rejected_count": 0,
            "answered_count": 0,
            "hung_notices_count": 0,
            "usage_warnings_count": 0,
            "conflicts_count": 0,
            "open_proposals_count": 1
        })
    );
    assert_eq!(envelope["data"]["decisions"].as_array().unwrap().len(), 2);
    assert_eq!(envelope["data"]["proposals"].as_array().unwrap().len(), 1);
    assert_eq!(envelope["data"]["proposals"][0]["status"], "pending");

    // 5. Resolve proposal via `supervisor resolve --accept` and confirm status flips to accepted.
    let proposal_id = envelope["data"]["proposals"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let resolved = run(
        &mut client,
        &["supervisor", "resolve", &proposal_id, "--accept", "--json"],
    );
    assert_eq!(resolved.code, exit::OK, "stderr: {}", resolved.stderr);
    let resolved_json = json_envelope(&resolved);
    assert_eq!(resolved_json["data"]["proposal"]["status"], "accepted");
}

#[test]
fn supervisor_presets_and_overrides_cli_round_trip() {
    let backend = InProcessBackend::new();
    let mut client = InProcessClient::new(&backend);

    let admin = backend.connect();
    let _ = admin.request(RequestEnvelope::new(ClientRequest::Control(
        ControlRequest::Negotiate {
            client_version: CURRENT_PROTOCOL_VERSION,
            capabilities: CapabilitySet::new([
                Capability::ManageWorkspaces,
                Capability::ReadSupervisorDecisions,
                Capability::ConfigureSupervisor,
            ]),
        },
    )));
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(ws)) = admin
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "cli-presets".to_owned(),
            },
        )))
        .result
        .unwrap()
    else {
        panic!("expected WorkspaceCreated");
    };
    let ws_str = ws.id.to_string();

    // 0. `--help` lists the preset & override verbs.
    let help = run(&mut client, &["--help"]);
    assert_eq!(help.code, exit::OK);
    for needle in [
        "supervisor preset list",
        "supervisor preset get",
        "supervisor preset save",
        "supervisor preset update",
        "supervisor preset delete",
        "supervisor policy apply-preset",
        "supervisor policy detach-preset",
        "supervisor policy set-override",
        "supervisor policy clear-override",
    ] {
        assert!(help.stdout.contains(needle), "missing `{needle}` in --help");
    }

    // 1. `preset list` includes seeded built-in "Engineering lead".
    let list_out = run(&mut client, &["supervisor", "preset", "list", "--json"]);
    assert_eq!(list_out.code, exit::OK, "stderr: {}", list_out.stderr);
    let list_env = json_envelope(&list_out);
    let presets = list_env["data"]["presets"].as_array().unwrap();
    assert_eq!(presets.len(), 1);
    assert_eq!(
        presets[0]["id"],
        loom_protocol::ENGINEERING_LEAD_PRESET_ID_STR
    );
    assert_eq!(presets[0]["name"], "Engineering lead");
    assert_eq!(presets[0]["builtin"], true);

    // 2. `preset save` creates a custom preset, `preset get` fetches by name, `preset update` edits it.
    let saved = run(
        &mut client,
        &[
            "supervisor",
            "preset",
            "save",
            "--name",
            "TightGuard",
            "--instructions",
            "Keep patches narrow.",
            "--afk",
            "true",
            "--deny-after",
            "90",
            "--json",
        ],
    );
    assert_eq!(saved.code, exit::OK, "stderr: {}", saved.stderr);
    let saved_env = json_envelope(&saved);
    let custom_id = saved_env["data"]["preset"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(saved_env["data"]["preset"]["version"], 1);
    assert_eq!(
        saved_env["data"]["preset"]["bundle"]["instructions"],
        "Keep patches narrow."
    );

    let got_by_name = run(&mut client, &["supervisor", "preset", "get", "tightguard"]);
    assert_eq!(got_by_name.code, exit::OK, "stderr: {}", got_by_name.stderr);
    assert!(got_by_name.stdout.contains("name=TightGuard"));
    assert!(got_by_name.stdout.contains("afk.deny_after_secs 90"));

    let updated = run(
        &mut client,
        &[
            "supervisor",
            "preset",
            "update",
            "TightGuard",
            "--deny-after",
            "75",
            "--json",
        ],
    );
    assert_eq!(updated.code, exit::OK, "stderr: {}", updated.stderr);
    let updated_env = json_envelope(&updated);
    assert_eq!(updated_env["data"]["preset"]["version"], 2);
    assert_eq!(
        updated_env["data"]["preset"]["bundle"]["afk"]["deny_after_secs"],
        75
    );
    assert_eq!(
        updated_env["data"]["preset"]["bundle"]["instructions"],
        "Keep patches narrow."
    );

    // 3. Apply preset by name onto workspace, set-override, verify effective & provenance in text + json.
    let applied = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "apply-preset",
            "--workspace",
            &ws_str,
            "--preset",
            "TightGuard",
            "--json",
        ],
    );
    assert_eq!(applied.code, exit::OK, "stderr: {}", applied.stderr);
    let applied_env = json_envelope(&applied);
    assert_eq!(applied_env["data"]["applied_preset_id"], custom_id);
    assert_eq!(applied_env["data"]["applied_preset_version"], 2);
    assert_eq!(applied_env["data"]["provenance"]["instructions"], "preset");
    assert_eq!(applied_env["data"]["policy"]["afk"]["deny_after_secs"], 75);

    let overridden = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "set-override",
            "--workspace",
            &ws_str,
            "--instructions",
            "Local override note.",
            "--deny-after",
            "40",
            "--json",
        ],
    );
    assert_eq!(overridden.code, exit::OK, "stderr: {}", overridden.stderr);
    let overridden_env = json_envelope(&overridden);
    assert_eq!(overridden_env["data"]["applied_preset_id"], custom_id);
    assert_eq!(
        overridden_env["data"]["policy"]["instructions"],
        "Local override note."
    );
    assert_eq!(
        overridden_env["data"]["policy"]["afk"]["deny_after_secs"],
        40
    );
    assert_eq!(
        overridden_env["data"]["provenance"]["instructions"],
        "override"
    );
    assert_eq!(
        overridden_env["data"]["provenance"]["afk"]["deny_after_secs"],
        "override"
    );

    let get_linked_text = run(
        &mut client,
        &["supervisor", "policy", "get", "--workspace", &ws_str],
    );
    assert_eq!(
        get_linked_text.code,
        exit::OK,
        "stderr: {}",
        get_linked_text.stderr
    );
    assert!(
        get_linked_text
            .stdout
            .contains(&format!("preset {custom_id}"))
    );
    assert!(
        get_linked_text
            .stdout
            .contains("afk.deny_after_secs 40 [override]")
    );
    assert!(get_linked_text.stdout.contains("afk.enabled true [preset]"));

    // 4. `clear-override` restores preset field, `detach-preset` materializes local, `preset delete` works.
    let cleared = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "clear-override",
            "--workspace",
            &ws_str,
            "--field",
            "afk.deny_after_secs",
            "--json",
        ],
    );
    assert_eq!(cleared.code, exit::OK, "stderr: {}", cleared.stderr);
    let cleared_env = json_envelope(&cleared);
    assert_eq!(cleared_env["data"]["policy"]["afk"]["deny_after_secs"], 75);
    assert_eq!(
        cleared_env["data"]["provenance"]["afk"]["deny_after_secs"],
        "preset"
    );

    // `policy set --instructions` preserves preset link on linked scopes.
    let policy_set_instr = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "set",
            "--workspace",
            &ws_str,
            "--instructions",
            "Updated via policy set.",
            "--json",
        ],
    );
    assert_eq!(
        policy_set_instr.code,
        exit::OK,
        "stderr: {}",
        policy_set_instr.stderr
    );
    let psi_env = json_envelope(&policy_set_instr);
    assert_eq!(psi_env["data"]["applied_preset_id"], custom_id);
    assert_eq!(
        psi_env["data"]["policy"]["instructions"],
        "Updated via policy set."
    );
    assert_eq!(psi_env["data"]["provenance"]["instructions"], "override");

    let detached = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "detach-preset",
            "--workspace",
            &ws_str,
            "--json",
        ],
    );
    assert_eq!(detached.code, exit::OK, "stderr: {}", detached.stderr);
    let detached_env = json_envelope(&detached);
    assert!(detached_env["data"]["applied_preset_id"].is_null());
    assert_eq!(
        detached_env["data"]["policy"]["instructions"],
        "Updated via policy set."
    );
    assert_eq!(detached_env["data"]["provenance"]["instructions"], "local");

    let deleted = run(
        &mut client,
        &["supervisor", "preset", "delete", &custom_id, "--json"],
    );
    assert_eq!(deleted.code, exit::OK, "stderr: {}", deleted.stderr);
    let deleted_env = json_envelope(&deleted);
    assert_eq!(deleted_env["data"]["preset_id"], custom_id);
}

#[test]
fn supervisor_policy_get_shows_removed_preset_model_preferences_as_override() {
    use loom_protocol::{ModelPreference, SupervisorPolicy, SupervisorRequest};

    let backend = InProcessBackend::new();
    let mut client = InProcessClient::new(&backend);

    let control = backend.connect();
    control
        .request(RequestEnvelope::new(ClientRequest::Control(
            ControlRequest::Negotiate {
                client_version: CURRENT_PROTOCOL_VERSION,
                capabilities: CapabilitySet::new([
                    Capability::JsonProtocol,
                    Capability::ManageWorkspaces,
                    Capability::ReadSupervisorDecisions,
                    Capability::ConfigureSupervisor,
                ]),
            },
        )))
        .result
        .unwrap();
    let ServerResponse::Workspace(WorkspaceResponse::WorkspaceCreated(ws)) = control
        .request(RequestEnvelope::new(ClientRequest::Workspace(
            WorkspaceRequest::CreateWorkspace {
                name: "cli-removed-model-pref".to_owned(),
            },
        )))
        .result
        .unwrap()
    else {
        panic!("expected WorkspaceCreated");
    };
    let ws_str = ws.id.to_string();

    // Save a preset with two model preferences (`build` and `review`).
    let mut bundle = SupervisorPolicy::default();
    bundle
        .set_model_preference(
            "build",
            ModelPreference {
                model: "openai/gpt-5".to_owned(),
                thinking: None,
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    bundle
        .set_model_preference(
            "review",
            ModelPreference {
                model: "anthropic/claude-sonnet-4".to_owned(),
                thinking: None,
                fallbacks: Vec::new(),
            },
        )
        .unwrap();
    let ServerResponse::Supervisor(loom_protocol::SupervisorResponse::Preset { preset }) = control
        .request(RequestEnvelope::new(ClientRequest::Supervisor(
            SupervisorRequest::SavePreset {
                preset_id: None,
                expected_version: 0,
                name: "ModelPrefsPreset".to_owned(),
                bundle: Box::new(bundle),
            },
        )))
        .result
        .unwrap()
    else {
        panic!("expected Preset");
    };

    // Apply preset, then remove `review` via `unset-model` so it becomes ModelPreferenceOverride::Remove.
    let applied = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "apply-preset",
            "--workspace",
            &ws_str,
            "--preset",
            &preset.id.to_string(),
        ],
    );
    assert_eq!(applied.code, exit::OK, "stderr: {}", applied.stderr);

    let removed_one = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "unset-model",
            "--workspace",
            &ws_str,
            "--kind",
            "review",
        ],
    );
    assert_eq!(removed_one.code, exit::OK, "stderr: {}", removed_one.stderr);

    let got_one = run(
        &mut client,
        &["supervisor", "policy", "get", "--workspace", &ws_str],
    );
    assert_eq!(got_one.code, exit::OK, "stderr: {}", got_one.stderr);
    assert!(
        got_one
            .stdout
            .contains("model_preferences.build model=openai/gpt-5 [preset]"),
        "expected build [preset] in:\n{}",
        got_one.stdout
    );
    assert!(
        got_one
            .stdout
            .contains("model_preferences.review removed [override]"),
        "expected removed review [override] in:\n{}",
        got_one.stdout
    );

    // Also remove the remaining `build` kind so effective model_preferences is completely empty:
    // output must still list both removed overrides instead of `model_preferences none`.
    let removed_two = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "unset-model",
            "--workspace",
            &ws_str,
            "--kind",
            "build",
        ],
    );
    assert_eq!(removed_two.code, exit::OK, "stderr: {}", removed_two.stderr);

    let got_all_removed = run(
        &mut client,
        &["supervisor", "policy", "get", "--workspace", &ws_str],
    );
    assert_eq!(
        got_all_removed.code,
        exit::OK,
        "stderr: {}",
        got_all_removed.stderr
    );
    assert!(
        !got_all_removed.stdout.contains("model_preferences none"),
        "should not print `model_preferences none` when preset kinds are removed:\n{}",
        got_all_removed.stdout
    );
    assert!(
        got_all_removed
            .stdout
            .contains("model_preferences.build removed [override]"),
        "expected removed build [override] in:\n{}",
        got_all_removed.stdout
    );
    assert!(
        got_all_removed
            .stdout
            .contains("model_preferences.review removed [override]"),
        "expected removed review [override] in:\n{}",
        got_all_removed.stdout
    );

    // Clearing the override restores the preset value in text output.
    let cleared = run(
        &mut client,
        &[
            "supervisor",
            "policy",
            "clear-override",
            "--workspace",
            &ws_str,
            "--field",
            "model_preferences.review",
        ],
    );
    assert_eq!(cleared.code, exit::OK, "stderr: {}", cleared.stderr);
    assert!(
        cleared
            .stdout
            .contains("model_preferences.review model=anthropic/claude-sonnet-4 [preset]"),
        "expected restored review [preset] in:\n{}",
        cleared.stdout
    );
    assert!(
        cleared
            .stdout
            .contains("model_preferences.build removed [override]"),
        "expected build still removed [override] in:\n{}",
        cleared.stdout
    );
}

#[test]
fn run_omits_model_when_reusing_session_with_intended_model_and_explicit_flag_wins() {
    use loom_model::ProviderId;
    use loom_protocol::{
        SupervisorAction, SupervisorDecisionOutcome, SupervisorDecisionRecord, SupervisorRequest,
        SupervisorScope, ThinkingLevel,
    };

    // Register a credentialed provider whose default is `deepseek/deepseek-test`,
    // alongside built-in `deterministic/demo` so we can distinguish the client's
    // provider default from the session's stored `intended_model`.
    let (fixture, directory) = persistent_fixture("run-intended-model");
    let workspace = fixture.workspace.id.to_string();
    fixture
        .backend
        .provider_registry()
        .register(loom_providers::ProviderConfig::deepseek("deepseek-test"))
        .unwrap();

    // Give deepseek a credential so `ListProviders` would pick `deepseek/deepseek-test`
    // if `run` tried to invent a default.
    let key_file = directory.join("deepseek.key");
    std::fs::write(&key_file, "test-secret-not-printed\n").unwrap();
    {
        let mut client = InProcessClient::new(&fixture.backend);
        let stored = run(
            &mut client,
            &[
                "providers",
                "set-key",
                "--provider",
                "deepseek",
                "--key-file",
                key_file.to_str().unwrap(),
            ],
        );
        assert_eq!(stored.code, exit::OK, "{}", stored.stderr);
    }

    let admin = fixture.backend.connect();
    admin
        .request(RequestEnvelope::new(ClientRequest::Control(
            ControlRequest::Negotiate {
                client_version: CURRENT_PROTOCOL_VERSION,
                capabilities: CapabilitySet::new([
                    Capability::JsonProtocol,
                    Capability::ConfigureSupervisor,
                    Capability::ReadSupervisorDecisions,
                ]),
            },
        )))
        .result
        .unwrap();

    let create_idle_with_intended = |name: &str, intended: &str| -> AgentSessionId {
        let ServerResponse::Session(SessionResponse::AgentSessionCreated(session)) = fixture
            .control
            .request(RequestEnvelope::new(ClientRequest::Workspace(
                WorkspaceRequest::CreateAgentSessionInWorkspace {
                    workspace_id: fixture.workspace.id,
                    name: name.to_owned(),
                },
            )))
            .result
            .unwrap()
        else {
            panic!("expected AgentSessionCreated");
        };
        let scope = SupervisorScope::Workspace(fixture.workspace.id);
        let decision_id = loom_core::SupervisorDecisionId::new();
        admin
            .request(RequestEnvelope::new(ClientRequest::Supervisor(
                SupervisorRequest::RecordDecision {
                    decision: Box::new(SupervisorDecisionRecord {
                        id: decision_id,
                        scope,
                        workspace_id: fixture.workspace.id,
                        project_id: None,
                        session_id: Some(session.id),
                        run_id: None,
                        tool_call_id: None,
                        policy_version: 1,
                        action: SupervisorAction::ProposeModel {
                            session_id: session.id,
                            kind: "default".to_owned(),
                            model_id: intended.to_owned(),
                            thinking: Some(ThinkingLevel::High),
                            reason: "use stored intended model".to_owned(),
                        },
                        outcome: SupervisorDecisionOutcome::Recorded,
                        dedupe_key: None,
                        created_at: Timestamp::now(),
                    }),
                },
            )))
            .result
            .unwrap();
        let mut cli = InProcessClient::new(&fixture.backend);
        let listed = run(
            &mut cli,
            &[
                "supervisor",
                "decisions",
                "--workspace",
                &workspace,
                "--json",
            ],
        );
        assert_eq!(listed.code, exit::OK, "{}", listed.stderr);
        let proposal_id = json_envelope(&listed)["data"]["proposals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| {
                p["session_id"].as_str() == Some(session.id.to_string().as_str())
                    && p["status"].as_str() == Some("pending")
            })
            .expect("pending proposal for session")["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let resolved = run(
            &mut cli,
            &["supervisor", "resolve", &proposal_id, "--accept", "--json"],
        );
        assert_eq!(resolved.code, exit::OK, "{}", resolved.stderr);
        session.id
    };

    // 1. Reusing an existing idle session with `intended_model` WITHOUT `--model`:
    //    `run` must omit `model` and `thinking` (and skip `ListProviders`) so the server
    //    consumes the stored `intended_model` + `intended_thinking` and clears them.
    let session_consume = create_idle_with_intended("intended-reuse", "deterministic/demo");
    type StartSelection = (Option<ModelId>, Option<ThinkingLevel>);
    let seen_starts: Rc<RefCell<Vec<StartSelection>>> = Rc::new(RefCell::new(Vec::new()));
    let saw_providers = Rc::new(Cell::new(false));
    let hook_starts = Rc::clone(&seen_starts);
    let hook_providers = Rc::clone(&saw_providers);
    let mut client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).before(
            move |envelope| match &envelope.request {
                ClientRequest::Run(RunRequest::StartSessionAgentRunWithOptions {
                    model,
                    thinking,
                    ..
                }) => {
                    hook_starts.borrow_mut().push((model.clone(), *thinking));
                }
                ClientRequest::Provider(_) => hook_providers.set(true),
                _ => {}
            },
        );
    let started = run(
        &mut client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--name",
            "intended-reuse",
            "--task",
            "consume intended",
            "--json",
        ],
    );
    assert_eq!(started.code, exit::OK, "{}", started.stderr);
    assert!(
        !saw_providers.get(),
        "run reusing a session with intended_model must not invent a default from ListProviders"
    );
    assert_eq!(
        seen_starts.borrow().as_slice(),
        &[(None, None)],
        "run without --model on a session with intended_model must omit model and thinking"
    );
    let started_json = json_envelope(&started);
    let started_run_id: RunId = started_json["data"]["run"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let consumed_run = run_snapshot(&fixture.control, started_run_id);
    assert_eq!(consumed_run.model, ModelId::new("deterministic/demo"));
    assert_eq!(consumed_run.thinking, Some(ThinkingLevel::High));
    let ServerResponse::Session(SessionResponse::AgentSession(after_consume)) = fixture
        .control
        .request(RequestEnvelope::new(ClientRequest::Session(
            SessionRequest::GetAgentSession {
                session_id: session_consume,
            },
        )))
        .result
        .unwrap()
    else {
        panic!("expected AgentSession");
    };
    assert_eq!(after_consume.intended_model, None);
    assert_eq!(after_consume.intended_thinking, None);
    drop(client);

    // 2. Explicit `--model` ALWAYS wins even when the session has an `intended_model`.
    let deepseek_model =
        ModelId::for_provider(&ProviderId::new("deepseek"), &ModelId::new("deepseek-test"));
    let session_override = create_idle_with_intended("intended-override", deepseek_model.as_str());
    let seen_explicit: Rc<RefCell<Vec<Option<ModelId>>>> = Rc::new(RefCell::new(Vec::new()));
    let hook_explicit = Rc::clone(&seen_explicit);
    let mut explicit_client =
        Wrapped::new(InProcessClient::new(&fixture.backend)).before(move |envelope| {
            if let ClientRequest::Run(RunRequest::StartSessionAgentRunWithOptions {
                model, ..
            }) = &envelope.request
            {
                hook_explicit.borrow_mut().push(model.clone());
            }
        });
    let explicit_out = run(
        &mut explicit_client,
        &[
            "run",
            "--workspace",
            &workspace,
            "--name",
            "intended-override",
            "--model",
            "deterministic/demo",
            "--task",
            "explicit override",
            "--json",
        ],
    );
    assert_eq!(explicit_out.code, exit::OK, "{}", explicit_out.stderr);
    assert_eq!(
        seen_explicit.borrow().as_slice(),
        &[Some(ModelId::new("deterministic/demo"))]
    );
    let explicit_run_id: RunId = json_envelope(&explicit_out)["data"]["run"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let override_run = run_snapshot(&fixture.control, explicit_run_id);
    assert_eq!(override_run.model, ModelId::new("deterministic/demo"));
    assert_eq!(override_run.thinking, None);
    let ServerResponse::Session(SessionResponse::AgentSession(after_override)) = fixture
        .control
        .request(RequestEnvelope::new(ClientRequest::Session(
            SessionRequest::GetAgentSession {
                session_id: session_override,
            },
        )))
        .result
        .unwrap()
    else {
        panic!("expected AgentSession");
    };
    assert_eq!(after_override.intended_model, None);
    assert_eq!(after_override.intended_thinking, None);
    drop(explicit_client);

    close_persistent_fixture(fixture, directory);
}
