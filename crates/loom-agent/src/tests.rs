use std::{fs, path::Path, path::PathBuf, sync::atomic::AtomicUsize};

use loom_core::{AgentSessionId, LimitKind, SessionLimits};
use loom_providers::DeterministicProvider;
use loom_tools::ToolExtension;

use super::*;

fn workspace() -> PathBuf {
    let root = std::env::temp_dir().join(format!("loom-agent-{}", AgentSessionId::new()));
    fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn repairs_unpaired_tool_messages_for_provider_requests() {
    let call = ToolCall {
        id: loom_core::ToolCallId::new(),
        name: "read_file".to_owned(),
        arguments: serde_json::json!({"path": "archive.rs"}),
    };
    let assistant = ModelMessage {
        role: MessageRole::Assistant,
        content: String::new(),
        name: None,
        tool_call_id: None,
        tool_calls: vec![call.clone()],
        reasoning_content: None,
        provider_session: None,
    };
    let source_output = ModelMessage {
        role: MessageRole::Tool,
        content: "archive implementation".to_owned(),
        name: Some(call.name.clone()),
        tool_call_id: Some(call.id),
        tool_calls: Vec::new(),
        reasoning_content: None,
        provider_session: None,
    };
    let repaired = repair_tool_transcript(
        vec![
            assistant,
            ModelMessage {
                role: MessageRole::Tool,
                content: "orphan".to_owned(),
                name: None,
                tool_call_id: Some(loom_core::ToolCallId::new()),
                tool_calls: Vec::new(),
                reasoning_content: None,
                provider_session: None,
            },
        ],
        &[source_output],
    );

    assert_eq!(repaired.len(), 2);
    assert_eq!(repaired[1].role, MessageRole::Tool);
    assert_eq!(repaired[1].tool_call_id, Some(call.id));
    assert_eq!(repaired[1].content, "archive implementation");
}

/// A result that an older transcript stored behind an intervening turn is moved
/// back to its call. This is the shape a run could persist when a child-finish
/// notice was appended while a tool approval was pending, and a channel refuses
/// it when a session is resumed on it.
#[test]
fn repairs_a_tool_result_that_sits_behind_an_intervening_turn() {
    let call = ToolCall {
        id: loom_core::ToolCallId::new(),
        name: "run_command".to_owned(),
        arguments: serde_json::json!({"command": "git status"}),
    };
    let tool_result = ModelMessage {
        role: MessageRole::Tool,
        content: "clean".to_owned(),
        name: Some(call.name.clone()),
        tool_call_id: Some(call.id),
        tool_calls: Vec::new(),
        reasoning_content: None,
        provider_session: None,
    };
    let mut notice = ModelMessage::new(
        MessageRole::User,
        "[Project notification] Direct child task 'worker' finished",
    );
    notice.name = Some("loom_project_message".to_owned());
    let source = vec![
        ModelMessage {
            role: MessageRole::Assistant,
            content: String::new(),
            name: None,
            tool_call_id: None,
            tool_calls: vec![call.clone()],
            reasoning_content: None,
            provider_session: None,
        },
        notice.clone(),
        tool_result.clone(),
    ];

    let repaired = repair_tool_transcript(source.clone(), &source);

    assert_eq!(repaired.len(), 3);
    assert_eq!(repaired[1].tool_call_id, Some(call.id));
    assert_eq!(repaired[1].content, "clean");
    assert_eq!(repaired[2].content, notice.content);
    // Repairing twice keeps the same order instead of duplicating the result.
    assert_eq!(repair_tool_transcript(repaired.clone(), &source), repaired);
}

/// Provider that blocks in the middle of a completion until it is released
/// or cancelled, so control requests can be exercised against a busy run.
struct BlockingProvider {
    descriptor: loom_model::ModelDescriptor,
    released: Arc<AtomicBool>,
    entered: Arc<AtomicBool>,
}

impl ModelProvider for BlockingProvider {
    fn descriptor(&self) -> &loom_model::ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        _request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn loom_model::ModelStreamSink,
    ) -> Result<()> {
        sink.emit(ModelStreamEvent::TextDelta {
            text: "working".to_owned(),
        })?;
        self.entered.store(true, Ordering::SeqCst);
        loop {
            cancel.check()?;
            if self.released.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        sink.emit(ModelStreamEvent::Completed {
            reason: loom_model::FinishReason::Stop,
        })?;
        Ok(())
    }
}

struct PlanThenCompleteProvider {
    descriptor: loom_model::ModelDescriptor,
    cursor: usize,
}

struct IncompleteProvider {
    descriptor: loom_model::ModelDescriptor,
    calls: Arc<Mutex<u8>>,
}

impl ModelProvider for IncompleteProvider {
    fn descriptor(&self) -> &loom_model::ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        _request: &ModelRequest,
        _cancel: &CancellationToken,
        sink: &mut dyn loom_model::ModelStreamSink,
    ) -> Result<()> {
        *self.calls.lock().unwrap() += 1;
        sink.emit(ModelStreamEvent::Limits {
            limits: loom_model::UsageLimits {
                status: "allowed".to_owned(),
                ..Default::default()
            },
        })?;
        sink.emit(ModelStreamEvent::TextDelta {
            text: "partial answer".to_owned(),
        })?;
        sink.emit(ModelStreamEvent::Usage {
            usage: loom_model::TokenUsage {
                output_tokens: 3,
                ..Default::default()
            },
        })?;
        sink.emit(ModelStreamEvent::Completed {
            reason: loom_model::FinishReason::ErrorWithMessage {
                message: "github-copilot responses response was incomplete: max_output_tokens"
                    .to_owned(),
            },
        })?;
        Ok(())
    }
}

impl ModelProvider for PlanThenCompleteProvider {
    fn descriptor(&self) -> &loom_model::ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        _request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn loom_model::ModelStreamSink,
    ) -> Result<()> {
        let events = if self.cursor == 0 {
            vec![ModelStreamEvent::ToolCallDelta {
                call: ToolCall {
                    id: loom_core::ToolCallId::new(),
                    name: "propose_plan".to_owned(),
                    arguments: serde_json::json!({
                        "steps": ["Inspect the workspace", "Complete the requested task"]
                    }),
                },
            }]
        } else {
            vec![
                ModelStreamEvent::TextDelta {
                    text: "The requested task is complete.".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ]
        };
        self.cursor = self.cursor.saturating_add(1);
        for event in events {
            cancel.check()?;
            if sink.emit(event)? == StreamFlow::Stop {
                break;
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.cursor = 0;
    }
}

struct TruncatingProvider {
    descriptor: loom_model::ModelDescriptor,
    cursor: usize,
}

impl ModelProvider for TruncatingProvider {
    fn descriptor(&self) -> &loom_model::ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        _request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn loom_model::ModelStreamSink,
    ) -> Result<()> {
        let events = if self.cursor == 0 {
            vec![
                ModelStreamEvent::ReasoningDelta {
                    text: "weighing the options".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Length,
                },
            ]
        } else {
            vec![
                ModelStreamEvent::TextDelta {
                    text: "Concise final answer.".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ]
        };
        self.cursor = self.cursor.saturating_add(1);
        for event in events {
            cancel.check()?;
            if sink.emit(event)? == StreamFlow::Stop {
                break;
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.cursor = 0;
    }
}

struct AlwaysTruncatingProvider {
    descriptor: loom_model::ModelDescriptor,
    calls: Arc<Mutex<u8>>,
}

impl ModelProvider for AlwaysTruncatingProvider {
    fn descriptor(&self) -> &loom_model::ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        _request: &ModelRequest,
        _cancel: &CancellationToken,
        sink: &mut dyn loom_model::ModelStreamSink,
    ) -> Result<()> {
        *self.calls.lock().unwrap() += 1;
        sink.emit(ModelStreamEvent::ReasoningDelta {
            text: "still thinking".to_owned(),
        })?;
        sink.emit(ModelStreamEvent::Completed {
            reason: loom_model::FinishReason::Length,
        })?;
        Ok(())
    }
}

/// The reason a provider reports when one tool call's argument payload could
/// not be decoded.
const UNDECODABLE_REASON: &str = "tool 'write_file' arguments are 27920 bytes and were not valid \
     JSON: unexpected end of input (the payload looks truncated and was cut off)";

/// Emits one undecodable tool call, then completes normally.
struct UndecodableThenCompleteProvider {
    descriptor: loom_model::ModelDescriptor,
    cursor: usize,
}

impl ModelProvider for UndecodableThenCompleteProvider {
    fn descriptor(&self) -> &loom_model::ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        _request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn loom_model::ModelStreamSink,
    ) -> Result<()> {
        let events = if self.cursor == 0 {
            vec![
                ModelStreamEvent::InvalidToolCall {
                    name: "write_file".to_owned(),
                    reason: UNDECODABLE_REASON.to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::ToolCall,
                },
            ]
        } else {
            vec![
                ModelStreamEvent::TextDelta {
                    text: "The call was resent with valid arguments.".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ]
        };
        self.cursor = self.cursor.saturating_add(1);
        for event in events {
            cancel.check()?;
            if sink.emit(event)? == StreamFlow::Stop {
                break;
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.cursor = 0;
    }
}

/// Emits an undecodable tool call on every turn.
struct AlwaysUndecodableProvider {
    descriptor: loom_model::ModelDescriptor,
    calls: Arc<Mutex<u8>>,
}

impl ModelProvider for AlwaysUndecodableProvider {
    fn descriptor(&self) -> &loom_model::ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        _request: &ModelRequest,
        _cancel: &CancellationToken,
        sink: &mut dyn loom_model::ModelStreamSink,
    ) -> Result<()> {
        *self.calls.lock().unwrap() += 1;
        let events = [
            ModelStreamEvent::InvalidToolCall {
                name: "write_file".to_owned(),
                reason: UNDECODABLE_REASON.to_owned(),
            },
            ModelStreamEvent::Completed {
                reason: loom_model::FinishReason::ToolCall,
            },
        ];
        for event in events {
            if sink.emit(event)? == StreamFlow::Stop {
                break;
            }
        }
        Ok(())
    }
}

struct ExtensionToolProvider {
    descriptor: loom_model::ModelDescriptor,
    cursor: usize,
    saw_extension_tool: Arc<AtomicBool>,
}

impl ModelProvider for ExtensionToolProvider {
    fn descriptor(&self) -> &loom_model::ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn loom_model::ModelStreamSink,
    ) -> Result<()> {
        let events = if self.cursor == 0 {
            self.saw_extension_tool.store(
                request
                    .tools
                    .iter()
                    .any(|tool| tool.name == "agent_extension_tool"),
                Ordering::SeqCst,
            );
            vec![ModelStreamEvent::ToolCallDelta {
                call: ToolCall {
                    id: loom_core::ToolCallId::new(),
                    name: "agent_extension_tool".to_owned(),
                    arguments: serde_json::json!({}),
                },
            }]
        } else {
            vec![
                ModelStreamEvent::TextDelta {
                    text: "The extension ran.".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ]
        };
        self.cursor = self.cursor.saturating_add(1);
        for event in events {
            cancel.check()?;
            if sink.emit(event)? == StreamFlow::Stop {
                break;
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.cursor = 0;
    }
}

struct TestToolExtension {
    called: Arc<AtomicBool>,
}

impl ToolExtension for TestToolExtension {
    fn definitions(&self) -> Vec<loom_model::ToolDefinition> {
        vec![loom_model::ToolDefinition {
            name: "agent_extension_tool".to_owned(),
            description: "Test-only server extension.".to_owned(),
            input_schema: serde_json::json!({"type": "object", "additionalProperties": false}),
        }]
    }

    fn action_kind(&self, call: &ToolCall) -> Option<loom_core::ActionKind> {
        (call.name == "agent_extension_tool").then_some(loom_core::ActionKind::Read)
    }

    fn execute(&self, call: &ToolCall) -> ToolResult {
        self.called.store(true, Ordering::SeqCst);
        ToolResult {
            tool_call_id: call.id,
            name: call.name.clone(),
            success: true,
            output: "extension completed".to_owned(),
        }
    }
}

/// A server extension whose deferral check can fail: with
/// `park_first_call` set the first check reports a parked wait and every
/// later one fails like a transient persistence error would.
struct FailingDeferralExtension {
    executed: Arc<AtomicBool>,
    deferrals: AtomicUsize,
    park_first_call: bool,
}

impl ToolExtension for FailingDeferralExtension {
    fn definitions(&self) -> Vec<loom_model::ToolDefinition> {
        vec![loom_model::ToolDefinition {
            name: "agent_extension_tool".to_owned(),
            description: "Test-only server extension with a failing deferral check.".to_owned(),
            input_schema: serde_json::json!({"type": "object", "additionalProperties": false}),
        }]
    }

    fn action_kind(&self, call: &ToolCall) -> Option<loom_core::ActionKind> {
        (call.name == "agent_extension_tool").then_some(loom_core::ActionKind::Read)
    }

    fn execute(&self, call: &ToolCall) -> ToolResult {
        self.executed.store(true, Ordering::SeqCst);
        ToolResult {
            tool_call_id: call.id,
            name: call.name.clone(),
            success: true,
            output: "extension completed".to_owned(),
        }
    }

    fn prepare_deferred(&self, _call: &ToolCall) -> Result<Option<String>> {
        if self.park_first_call && self.deferrals.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(Some("project-wait-1".to_owned()));
        }
        Err(LoomError::new(
            ErrorCode::Internal,
            "project child state could not be loaded",
            true,
        ))
    }
}

struct AskThenCompleteProvider {
    descriptor: loom_model::ModelDescriptor,
    cursor: usize,
}

impl ModelProvider for AskThenCompleteProvider {
    fn descriptor(&self) -> &loom_model::ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        _request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn loom_model::ModelStreamSink,
    ) -> Result<()> {
        let events = if self.cursor == 0 {
            vec![ModelStreamEvent::ToolCallDelta {
                call: ToolCall {
                    id: loom_core::ToolCallId::new(),
                    name: "ask_user".to_owned(),
                    arguments: serde_json::json!({
                        "prompt": "Which archive behavior should I preserve?"
                    }),
                },
            }]
        } else {
            vec![
                ModelStreamEvent::TextDelta {
                    text: "The archive behavior is fixed.".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ]
        };
        self.cursor = self.cursor.saturating_add(1);
        for event in events {
            cancel.check()?;
            if sink.emit(event)? == StreamFlow::Stop {
                break;
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.cursor = 0;
    }
}

/// Emits two executable (read) tool calls in one completion, then finishes.
struct TwoToolsThenCompleteProvider {
    descriptor: loom_model::ModelDescriptor,
    cursor: usize,
}

impl ModelProvider for TwoToolsThenCompleteProvider {
    fn descriptor(&self) -> &loom_model::ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        _request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn loom_model::ModelStreamSink,
    ) -> Result<()> {
        let events = if self.cursor == 0 {
            vec![
                ModelStreamEvent::TextDelta {
                    text: "Checking two paths.".to_owned(),
                },
                ModelStreamEvent::ToolCallDelta {
                    call: ToolCall {
                        id: loom_core::ToolCallId::new(),
                        name: "list_files".to_owned(),
                        arguments: serde_json::json!({"path": "."}),
                    },
                },
                ModelStreamEvent::ToolCallDelta {
                    call: ToolCall {
                        id: loom_core::ToolCallId::new(),
                        name: "list_files".to_owned(),
                        arguments: serde_json::json!({"path": "."}),
                    },
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::ToolCall,
                },
            ]
        } else {
            vec![
                ModelStreamEvent::TextDelta {
                    text: "Both paths checked.".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ]
        };
        self.cursor = self.cursor.saturating_add(1);
        for event in events {
            cancel.check()?;
            if sink.emit(event)? == StreamFlow::Stop {
                break;
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.cursor = 0;
    }
}

/// Requests one approval-gated change, then acknowledges the rejection.
struct RejectThenCompleteProvider {
    descriptor: loom_model::ModelDescriptor,
    cursor: usize,
}

impl ModelProvider for RejectThenCompleteProvider {
    fn descriptor(&self) -> &loom_model::ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        _request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn loom_model::ModelStreamSink,
    ) -> Result<()> {
        let events = if self.cursor == 0 {
            vec![
                ModelStreamEvent::ToolCallDelta {
                    call: ToolCall {
                        id: loom_core::ToolCallId::new(),
                        name: "apply_patch".to_owned(),
                        arguments: serde_json::json!({
                            "path": "rejected.txt",
                            "old_text": "",
                            "new_text": "nope\n"
                        }),
                    },
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::ToolCall,
                },
            ]
        } else {
            vec![
                ModelStreamEvent::TextDelta {
                    text: "Understood, I will not change that file.".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ]
        };
        self.cursor = self.cursor.saturating_add(1);
        for event in events {
            cancel.check()?;
            if sink.emit(event)? == StreamFlow::Stop {
                break;
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.cursor = 0;
    }
}

fn blocking_runtime(entered: Arc<AtomicBool>, released: Arc<AtomicBool>) -> AgentRuntime {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("stream slowly", ModelId::new("blocking/demo")).unwrap();
    AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(BlockingProvider {
            descriptor: loom_model::ModelDescriptor {
                id: ModelId::new("blocking/demo"),
                provider: loom_model::ProviderId::new("blocking"),
                display_name: "Blocking test provider".to_owned(),
                context_window: Some(8_192),
                max_input_tokens: None,
                max_output_tokens: None,
                capabilities: loom_model::ModelCapabilities {
                    streaming: true,
                    tool_calling: false,
                    vision: false,
                    json_mode: false,
                },
            },
            released,
            entered,
        }),
        tools,
    )
}

#[test]
fn assistant_deltas_reach_the_observer_before_the_completion_finishes() {
    let entered = Arc::new(AtomicBool::new(false));
    let released = Arc::new(AtomicBool::new(false));
    let mut runtime = blocking_runtime(Arc::clone(&entered), Arc::clone(&released));
    let observed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&observed);
    runtime.set_event_observer(Arc::new(move |event: &AgentEvent| {
        if let AgentEvent::AssistantMessageDelta { text, .. } = event {
            sink.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(text.clone());
        }
    }));
    let control = runtime.control();
    let worker = std::thread::spawn(move || {
        let events = runtime.start().unwrap();
        (runtime, events)
    });
    while !entered.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // The completion has not finished, but the delta is already published.
    assert_eq!(
        observed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["working".to_owned()]
    );
    control.request_interrupt();
    let (runtime, events) = worker.join().unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::Cancelled);
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::AssistantMessageDelta { text, .. } if text == "working"
    )));
}

#[test]
fn a_pause_request_stops_a_run_that_is_waiting_on_the_model() {
    let entered = Arc::new(AtomicBool::new(false));
    let released = Arc::new(AtomicBool::new(false));
    let mut runtime = blocking_runtime(Arc::clone(&entered), Arc::clone(&released));
    let control = runtime.control();
    let worker = std::thread::spawn(move || {
        runtime.start().unwrap();
        runtime
    });
    while !entered.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    control.request_pause();
    let runtime = worker.join().unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::Paused);
    assert!(!control.is_stopping());
}

/// Provider that records the workspace and build cache it is bound to.
struct WorkspaceRecordingProvider {
    descriptor: loom_model::ModelDescriptor,
    bound: Arc<Mutex<Option<PathBuf>>>,
    build_cache: Arc<Mutex<Option<PathBuf>>>,
}

impl ModelProvider for WorkspaceRecordingProvider {
    fn descriptor(&self) -> &loom_model::ModelDescriptor {
        &self.descriptor
    }

    fn bind_workspace(&mut self, root: &std::path::Path) {
        *self.bound.lock().unwrap() = Some(root.to_path_buf());
    }

    fn bind_build_cache(&mut self, dir: Option<&std::path::Path>) {
        *self.build_cache.lock().unwrap() = dir.map(Path::to_path_buf);
    }

    fn stream(
        &mut self,
        _request: &ModelRequest,
        _cancel: &CancellationToken,
        sink: &mut dyn loom_model::ModelStreamSink,
    ) -> Result<()> {
        sink.emit(ModelStreamEvent::Completed {
            reason: loom_model::FinishReason::Stop,
        })?;
        Ok(())
    }
}

fn recording_descriptor(model: &str, provider: &str) -> loom_model::ModelDescriptor {
    loom_model::ModelDescriptor {
        id: ModelId::new(model),
        provider: loom_model::ProviderId::new(provider),
        display_name: "Workspace recording provider".to_owned(),
        context_window: Some(8_192),
        max_input_tokens: None,
        max_output_tokens: None,
        capabilities: loom_model::ModelCapabilities::default(),
    }
}

#[test]
fn switching_model_binds_the_new_provider_to_the_workspace() {
    let root = workspace();
    let tools = ToolExecutor::new(&root)
        .unwrap()
        .with_build_cache_root(Some(root.join("build-cache")));
    let expected_cache = tools.build_cache_root().map(Path::to_path_buf);
    assert!(
        expected_cache.is_some(),
        "the run must have a build cache to bind"
    );
    let task = AgentTask::new("switch", ModelId::new("first/demo")).unwrap();
    let bound = Arc::new(Mutex::new(None));
    let cache = Arc::new(Mutex::new(None));
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(WorkspaceRecordingProvider {
            descriptor: recording_descriptor("first/demo", "first"),
            bound: Arc::new(Mutex::new(None)),
            build_cache: Arc::new(Mutex::new(None)),
        }),
        tools,
    );

    let changed = runtime
        .set_model(
            ModelId::new("second/demo"),
            Box::new(WorkspaceRecordingProvider {
                descriptor: recording_descriptor("second/demo", "second"),
                bound: Arc::clone(&bound),
                build_cache: Arc::clone(&cache),
            }),
            0,
            0,
        )
        .unwrap();

    assert!(changed);
    // A harness that runs in the session's checkout needs the directory, and a
    // provider created for the switch has never been told it.
    assert_eq!(*bound.lock().unwrap(), Some(root.clone()));
    assert_eq!(*cache.lock().unwrap(), expected_cache);

    // A provider replaced for a fresh credential is bound as well.
    let rebound = Arc::new(Mutex::new(None));
    let rebuilt = Arc::new(Mutex::new(None));
    runtime
        .replace_provider(Box::new(WorkspaceRecordingProvider {
            descriptor: recording_descriptor("second/demo", "second"),
            bound: Arc::clone(&rebound),
            build_cache: Arc::clone(&rebuilt),
        }))
        .unwrap();
    assert_eq!(*rebound.lock().unwrap(), Some(root.clone()));
    assert_eq!(*rebuilt.lock().unwrap(), expected_cache);
}

#[test]
fn a_single_completion_runs_all_of_its_executable_tool_calls() {
    let root = workspace();
    std::fs::write(root.join("a.txt"), "a").unwrap();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("list twice", ModelId::new("two-tools/demo")).unwrap();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(TwoToolsThenCompleteProvider {
            descriptor: loom_model::ModelDescriptor {
                id: ModelId::new("two-tools/demo"),
                provider: loom_model::ProviderId::new("two-tools"),
                display_name: "Two tool test provider".to_owned(),
                context_window: Some(8_192),
                max_input_tokens: None,
                max_output_tokens: None,
                capabilities: loom_model::ModelCapabilities {
                    streaming: true,
                    tool_calling: true,
                    vision: false,
                    json_mode: false,
                },
            },
            cursor: 0,
        }),
        tools,
    );

    let events = runtime.start().unwrap();
    let completed = events
        .iter()
        .filter(|event| matches!(event, AgentEvent::ToolCallCompleted { .. }))
        .count();
    assert_eq!(completed, 2);
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    assert_eq!(
        runtime
            .messages()
            .iter()
            .filter(|message| message.role == MessageRole::Tool)
            .count(),
        2
    );
}

#[test]
fn a_decide_call_is_counted_in_its_own_bucket_and_published() {
    struct FixtureDecisionProvider;

    impl loom_model::DecisionProvider for FixtureDecisionProvider {
        fn descriptor(&self) -> loom_model::DecisionDescriptor {
            loom_model::DecisionDescriptor {
                provider: loom_model::ProviderId::new("fixture"),
                model: ModelId::new("fixture/decision"),
            }
        }

        fn decide(
            &self,
            request: &loom_model::DecisionRequest,
            _cancel: &CancellationToken,
        ) -> Result<loom_model::DecisionResponse> {
            let answers = request
                .questions
                .iter()
                .map(|question| {
                    let choice = question.options[0].label.clone();
                    (
                        question.id.clone(),
                        loom_model::DecisionAnswer {
                            choice,
                            confidence: 0.91,
                            probabilities: Default::default(),
                        },
                    )
                })
                .collect();
            Ok(loom_model::DecisionResponse {
                answers,
                model: "jev-1.13".to_owned(),
                usage: loom_model::TokenUsage {
                    input_tokens: 12,
                    output_tokens: 3,
                    cached_input_tokens: 0,
                },
            })
        }
    }

    let root = workspace();
    let tools = ToolExecutor::new(&root)
        .unwrap()
        .with_decision_provider(Arc::new(FixtureDecisionProvider));
    let provider = DeterministicProvider {
        descriptor: loom_providers::deterministic_descriptor(),
        steps: vec![
            vec![
                ModelStreamEvent::Usage {
                    usage: loom_model::TokenUsage {
                        input_tokens: 100,
                        output_tokens: 20,
                        cached_input_tokens: 0,
                    },
                },
                ModelStreamEvent::ToolCallDelta {
                    call: ToolCall {
                        id: loom_core::ToolCallId::new(),
                        name: "decide".to_owned(),
                        arguments: serde_json::json!({
                            "state": "the suite passes",
                            "questions": [{
                                "id": "risk",
                                "options": [{"label": "low"}, {"label": "high"}]
                            }]
                        }),
                    },
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::ToolCall,
                },
            ],
            vec![
                ModelStreamEvent::TextDelta {
                    text: "Jev says the risk is low.".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ],
        ],
        cursor: 0,
    };
    let task = AgentTask::new("ask Jev", ModelId::new("deterministic/demo")).unwrap();
    let mut runtime = AgentRuntime::new(AgentSessionId::new(), task, Box::new(provider), tools);

    let events = runtime.start().unwrap();

    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    let usage = runtime.usage();
    // The chat model's own tokens are unchanged by the decision call...
    assert_eq!(usage.input_tokens, 100);
    assert_eq!(usage.output_tokens, 20);
    // ...and Jev's are counted apart, with the model that answered them.
    assert_eq!(usage.decider.calls, 1);
    assert_eq!(usage.decider.model, "jev-1.13");
    assert_eq!(usage.decider.input_tokens, 12);
    assert_eq!(usage.decider.output_tokens, 3);

    let published = events
        .iter()
        .rev()
        .find_map(|event| match event {
            AgentEvent::RunUsageUpdated { usage, .. } => Some(usage.clone()),
            _ => None,
        })
        .expect("the run publishes its usage");
    assert_eq!(published.decider.calls, 1);
    assert_eq!(published.decider.input_tokens, 12);
    assert_eq!(published.input_tokens, 100);

    // The transcript keeps the answer, so the Jev call stays readable.
    let messages = runtime.messages();
    let answer = messages
        .iter()
        .find(|message| {
            message.role == MessageRole::Tool && message.name.as_deref() == Some("decide")
        })
        .expect("the decide call has a tool result");
    assert!(
        answer.content.contains("\"choice\":\"low\""),
        "{}",
        answer.content
    );
    assert!(answer.content.contains("jev-1.13"), "{}", answer.content);
    // The chat model reads the answers only, never Jev's model or usage.
    let (request, _) = runtime.model_request().unwrap();
    let sent = request
        .messages
        .iter()
        .find(|message| message.name.as_deref() == Some("decide"))
        .expect("the decide result is in the request");
    assert!(
        sent.content.contains("\"choice\":\"low\""),
        "{}",
        sent.content
    );
    assert!(!sent.content.contains("jev-1.13"), "{}", sent.content);
    assert!(!sent.content.contains("usage"), "{}", sent.content);
    fs::remove_dir_all(root).unwrap();
}

/// A decision provider that answers every question with its first option and
/// reports fixed usage.
struct BatchDecisionProvider;

impl loom_model::DecisionProvider for BatchDecisionProvider {
    fn descriptor(&self) -> loom_model::DecisionDescriptor {
        loom_model::DecisionDescriptor {
            provider: loom_model::ProviderId::new("fixture"),
            model: ModelId::new("fixture/decision"),
        }
    }

    fn decide(
        &self,
        request: &loom_model::DecisionRequest,
        _cancel: &CancellationToken,
    ) -> Result<loom_model::DecisionResponse> {
        let answers = request
            .questions
            .iter()
            .map(|question| {
                (
                    question.id.clone(),
                    loom_model::DecisionAnswer {
                        choice: question.options[0].label.clone(),
                        confidence: 0.9,
                        probabilities: Default::default(),
                    },
                )
            })
            .collect();
        Ok(loom_model::DecisionResponse {
            answers,
            model: "jev-1.13".to_owned(),
            usage: loom_model::TokenUsage {
                input_tokens: 10,
                output_tokens: 2,
                cached_input_tokens: 1,
            },
        })
    }
}

fn decide_call() -> ToolCall {
    ToolCall {
        id: loom_core::ToolCallId::new(),
        name: "decide".to_owned(),
        arguments: serde_json::json!({
            "state": "the suite passes",
            "questions": [{"id": "risk", "options": [{"label": "low"}, {"label": "high"}]}]
        }),
    }
}

/// A Jev that never answers.
struct FailingDecisionProvider;

impl loom_model::DecisionProvider for FailingDecisionProvider {
    fn descriptor(&self) -> loom_model::DecisionDescriptor {
        BatchDecisionProvider.descriptor()
    }

    fn decide(
        &self,
        _request: &loom_model::DecisionRequest,
        _cancel: &CancellationToken,
    ) -> Result<loom_model::DecisionResponse> {
        Err(LoomError::new(
            ErrorCode::ProviderUnavailable,
            "Jev is down",
            false,
        ))
    }
}

fn decide_runtime(root: &Path, calls: usize) -> AgentRuntime {
    decide_runtime_with(root, calls, Arc::new(BatchDecisionProvider))
}

fn decide_runtime_with(
    root: &Path,
    calls: usize,
    decider: Arc<dyn loom_model::DecisionProvider>,
) -> AgentRuntime {
    let tools = ToolExecutor::new(root)
        .unwrap()
        .with_decision_provider(decider);
    let mut first = (0..calls)
        .map(|_| ModelStreamEvent::ToolCallDelta {
            call: decide_call(),
        })
        .collect::<Vec<_>>();
    first.push(ModelStreamEvent::Completed {
        reason: loom_model::FinishReason::ToolCall,
    });
    let provider = DeterministicProvider {
        descriptor: loom_providers::deterministic_descriptor(),
        steps: vec![
            first,
            vec![
                ModelStreamEvent::TextDelta {
                    text: "done".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ],
        ],
        cursor: 0,
    };
    let task = AgentTask::new("ask Jev", ModelId::new("deterministic/demo")).unwrap();
    AgentRuntime::new(AgentSessionId::new(), task, Box::new(provider), tools)
}

#[test]
fn several_decide_calls_in_one_batch_are_each_counted_once() {
    let root = workspace();
    let mut runtime = decide_runtime(&root, 3);

    let events = runtime.start().unwrap();

    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    let usage = runtime.usage();
    assert_eq!(usage.decider.calls, 3);
    assert_eq!(usage.decider.input_tokens, 30);
    assert_eq!(usage.decider.output_tokens, 6);
    assert_eq!(usage.decider.cached_input_tokens, 3);
    // Each completion publishes the usage it added, so the counts rise in
    // step with the durable results instead of after the whole batch.
    let published = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::RunUsageUpdated { usage, .. } => Some(usage.decider.calls),
            _ => None,
        })
        .filter(|calls| *calls > 0)
        .collect::<Vec<_>>();
    assert_eq!(published, vec![1, 2, 3]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn decide_calls_past_the_run_budget_are_refused_without_asking_jev() {
    let root = workspace();
    let over = usize::try_from(MAX_DECIDE_CALLS_PER_RUN).unwrap() + 2;
    let mut runtime = decide_runtime(&root, over);

    runtime.start().unwrap();

    assert_eq!(runtime.usage().decider.calls, MAX_DECIDE_CALLS_PER_RUN);
    let refused = runtime
        .messages()
        .iter()
        .filter(|message| {
            message.name.as_deref() == Some("decide") && message.content.contains("decide budget")
        })
        .count();
    assert_eq!(refused, 2);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn unanswered_decide_calls_count_against_the_cap() {
    let root = workspace();
    let mut runtime = decide_runtime_with(&root, 3, Arc::new(FailingDecisionProvider));
    runtime.set_jev_policy(Some(loom_core::JevPolicy {
        enabled: true,
        auto_model: false,
        decide_tool: true,
        max_decide_calls_per_run: 2,
    }));

    runtime.start().unwrap();

    // No call was answered, so none adds Jev usage, but the two that were sent
    // still use up the cap and the third is refused without asking Jev.
    assert_eq!(runtime.usage().decider.calls, 0);
    assert_eq!(runtime.failed_decide_calls, 2);
    let refused = runtime
        .messages()
        .iter()
        .filter(|message| {
            message.name.as_deref() == Some("decide")
                && message.content.contains("decide budget of 2 calls")
        })
        .count();
    assert_eq!(refused, 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_single_unanswered_decide_call_is_counted() {
    let root = workspace();
    let mut runtime = decide_runtime_with(&root, 1, Arc::new(FailingDecisionProvider));
    runtime.start().unwrap();
    assert_eq!(runtime.failed_decide_calls, 1);
    assert_eq!(runtime.usage().decider.calls, 0);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_pinned_jev_policy_overrides_the_decide_cap() {
    let root = workspace();
    let mut runtime = decide_runtime(&root, 5);
    runtime.set_jev_policy(Some(loom_core::JevPolicy {
        enabled: true,
        auto_model: false,
        decide_tool: true,
        max_decide_calls_per_run: 3,
    }));

    runtime.start().unwrap();

    assert_eq!(runtime.usage().decider.calls, 3);
    let refused = runtime
        .messages()
        .iter()
        .filter(|message| {
            message.name.as_deref() == Some("decide")
                && message.content.contains("decide budget of 3 calls")
        })
        .count();
    assert_eq!(refused, 2);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rejecting_a_tool_call_lets_the_run_continue() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("edit a file", ModelId::new("reject/demo")).unwrap();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(RejectThenCompleteProvider {
            descriptor: loom_model::ModelDescriptor {
                id: ModelId::new("reject/demo"),
                provider: loom_model::ProviderId::new("reject"),
                display_name: "Reject test provider".to_owned(),
                context_window: Some(8_192),
                max_input_tokens: None,
                max_output_tokens: None,
                capabilities: loom_model::ModelCapabilities {
                    streaming: true,
                    tool_calling: true,
                    vision: false,
                    json_mode: false,
                },
            },
            cursor: 0,
        }),
        tools,
    );

    let first = runtime.start().unwrap();
    let (call_id, attempt_id, revision) = first
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolApprovalRequired {
                call,
                attempt_id,
                control_revision,
                ..
            } => Some((call.id, *attempt_id, *control_revision)),
            _ => None,
        })
        .unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::AwaitingApproval);

    let progress = runtime
        .reject_entry(
            call_id,
            Some("not this time".to_owned()),
            attempt_id,
            revision,
        )
        .unwrap();
    assert!(progress.continues);
    assert_eq!(runtime.snapshot().state, AgentRunState::Executing);
    assert!(!root.join("rejected.txt").exists());
    assert!(progress.events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallCompleted { result, .. } if !result.success
    )));

    let second = runtime.advance().unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    assert!(second.iter().any(|event| matches!(
        event,
        AgentEvent::AssistantMessageDelta { text, .. }
            if text.contains("will not change that file")
    )));
    assert!(
        runtime
            .messages()
            .iter()
            .any(|message| message.role == MessageRole::Tool && message.content == "not this time")
    );
}

/// Emits one destructive tool call and then acknowledges the outcome, so a
/// test can drive the call through the approval and refusal paths.
fn destructive_tool_runtime(destructive: loom_core::PolicyDecision) -> (AgentRuntime, PathBuf) {
    let root = workspace();
    let task = AgentTask::new("remove a label", ModelId::new("deterministic/demo")).unwrap();
    let provider = loom_providers::DeterministicProvider {
        descriptor: loom_providers::deterministic_descriptor(),
        steps: vec![
            vec![
                ModelStreamEvent::ToolCallDelta {
                    call: ToolCall {
                        id: loom_core::ToolCallId::new(),
                        name: "github_remove_labels".to_owned(),
                        arguments: serde_json::json!({
                            "repository": "owner/name",
                            "number": 1,
                            "labels": ["bug"]
                        }),
                    },
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::ToolCall,
                },
            ],
            vec![
                ModelStreamEvent::TextDelta {
                    text: "The label change is settled.".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ],
        ],
        cursor: 0,
    };
    let runtime = AgentRuntime::new_with_policy(
        AgentSessionId::new(),
        task,
        Box::new(provider),
        ToolExecutor::new(&root).unwrap(),
        loom_core::ApprovalPolicy {
            destructive,
            ..Default::default()
        },
    );
    (runtime, root)
}

/// A destructive call the user gates behaves like any other non-read call:
/// it waits for approval, and the approved call executes.
#[test]
fn a_destructive_tool_waits_for_approval_and_executes_on_approval() {
    let (mut runtime, root) = destructive_tool_runtime(loom_core::PolicyDecision::RequireApproval);
    let events = runtime.start().unwrap();

    let evaluation = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolPolicyEvaluated {
                call, evaluation, ..
            } if call.name == "github_remove_labels" => Some(evaluation.clone()),
            _ => None,
        })
        .expect("the destructive call is evaluated against the policy");
    assert_eq!(evaluation.action, loom_core::ActionKind::Destructive);
    assert_eq!(
        evaluation.decision,
        loom_core::PolicyDecision::RequireApproval
    );

    let call_id = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolApprovalRequired { call, .. }
                if call.name == "github_remove_labels" =>
            {
                Some(call.id)
            }
            _ => None,
        })
        .expect("a gated destructive call waits for approval");
    assert_eq!(runtime.snapshot().state, AgentRunState::AwaitingApproval);

    let approved = runtime.approve(call_id).unwrap();
    assert!(
        approved.iter().any(|event| matches!(
            event,
            AgentEvent::ToolCallStarted { call, .. } if call.name == "github_remove_labels"
        )),
        "the approved destructive call runs instead of being refused"
    );
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    fs::remove_dir_all(root).unwrap();
}

/// Rejecting a gated destructive call completes it as a failed result with
/// the rejection reason and lets the run continue.
#[test]
fn rejecting_a_destructive_tool_reports_the_rejection_reason() {
    let (mut runtime, root) = destructive_tool_runtime(loom_core::PolicyDecision::RequireApproval);
    let events = runtime.start().unwrap();
    let call_id = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolApprovalRequired { call, .. }
                if call.name == "github_remove_labels" =>
            {
                Some(call.id)
            }
            _ => None,
        })
        .expect("a gated destructive call waits for approval");

    let rejected = runtime
        .reject(call_id, Some("not this time".to_owned()))
        .unwrap();

    assert!(rejected.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallCompleted { result, .. }
            if !result.success && result.output == "not this time"
    )));
    let advanced = runtime.advance().unwrap();
    assert!(advanced.iter().any(|event| matches!(
        event,
        AgentEvent::RunCompleted { snapshot }
            if snapshot.state == AgentRunState::Completed
    )));
    fs::remove_dir_all(root).unwrap();
}

/// A model turn that offers an allowed read and then a call the policy gates
/// must run the read first and stop in the state the approval owns. Stopping
/// with the run still executing and an approval pending is the contradictory
/// pair the durable state rejects, which fail-stops the worker.
#[test]
fn an_allowed_call_before_a_gated_call_leaves_the_run_awaiting_approval() {
    let root = workspace();
    fs::write(root.join("notes.txt"), "read me\n").unwrap();
    let task = AgentTask::new("read and run", ModelId::new("deterministic/demo")).unwrap();
    let provider = DeterministicProvider {
        descriptor: loom_providers::deterministic_descriptor(),
        steps: vec![
            vec![
                ModelStreamEvent::ToolCallDelta {
                    call: ToolCall {
                        id: loom_core::ToolCallId::new(),
                        name: "read_file".to_owned(),
                        arguments: serde_json::json!({"path": "notes.txt"}),
                    },
                },
                ModelStreamEvent::ToolCallDelta {
                    call: ToolCall {
                        id: loom_core::ToolCallId::new(),
                        name: "run_command".to_owned(),
                        arguments: serde_json::json!({"command": "git status"}),
                    },
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::ToolCall,
                },
            ],
            vec![
                ModelStreamEvent::TextDelta {
                    text: "Done.".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ],
        ],
        cursor: 0,
    };
    let mut runtime = AgentRuntime::new_with_policy(
        AgentSessionId::new(),
        task,
        Box::new(provider),
        ToolExecutor::new(&root).unwrap(),
        loom_core::ApprovalPolicy::default(),
    );

    let events = runtime.start().unwrap();

    // The export is what the server persists, and it must satisfy the durable
    // state: an approval is pending only while awaiting approval or paused.
    let state = runtime.export_state();
    assert_eq!(state.run.state, AgentRunState::AwaitingApproval);
    let pending = state
        .pending_approval
        .clone()
        .expect("the gated call waits for approval");
    assert_eq!(pending.name, "run_command");
    assert!(state.pending_tool_execution.is_none());
    // The allowed read before it already ran and kept its result.
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallCompleted { result, .. }
            if result.success && result.name == "read_file"
    )));

    let approved = runtime.approve(pending.id).unwrap();
    assert!(approved.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallStarted { call, .. } if call.name == "run_command"
    )));
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    fs::remove_dir_all(root).unwrap();
}

/// The same turn shape with `ask_user`: the allowed read runs, and the run
/// stops waiting for input instead of executing with the prompt pending.
#[test]
fn an_allowed_call_before_ask_user_leaves_the_run_needs_input() {
    let root = workspace();
    fs::write(root.join("notes.txt"), "read me\n").unwrap();
    let task = AgentTask::new("read and ask", ModelId::new("deterministic/demo")).unwrap();
    let provider = DeterministicProvider {
        descriptor: loom_providers::deterministic_descriptor(),
        steps: vec![vec![
            ModelStreamEvent::ToolCallDelta {
                call: ToolCall {
                    id: loom_core::ToolCallId::new(),
                    name: "read_file".to_owned(),
                    arguments: serde_json::json!({"path": "notes.txt"}),
                },
            },
            ModelStreamEvent::ToolCallDelta {
                call: ToolCall {
                    id: loom_core::ToolCallId::new(),
                    name: "ask_user".to_owned(),
                    arguments: serde_json::json!({"prompt": "Which option?"}),
                },
            },
            ModelStreamEvent::Completed {
                reason: loom_model::FinishReason::ToolCall,
            },
        ]],
        cursor: 0,
    };
    let mut runtime = AgentRuntime::new_with_policy(
        AgentSessionId::new(),
        task,
        Box::new(provider),
        ToolExecutor::new(&root).unwrap(),
        loom_core::ApprovalPolicy::default(),
    );

    let events = runtime.start().unwrap();

    let state = runtime.export_state();
    assert_eq!(state.run.state, AgentRunState::NeedsInput);
    assert_eq!(state.pending_input.as_deref(), Some("Which option?"));
    assert!(state.pending_approval.is_none());
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallCompleted { result, .. }
            if result.success && result.name == "read_file"
    )));
    fs::remove_dir_all(root).unwrap();
}

/// A policy that denies the destructive dimension still refuses the call,
/// and the completed result carries the policy reason with the pin and the
/// remedy that changes it.
#[test]
fn a_denied_destructive_tool_completes_with_the_policy_reason() {
    let (mut runtime, root) = destructive_tool_runtime(loom_core::PolicyDecision::Deny);
    let run_id = runtime.run_id();
    let pinned = runtime
        .snapshot()
        .approval_policy
        .expect("a run reports the policy it pinned when it started");
    assert_eq!(pinned.destructive, loom_core::PolicyDecision::Deny);
    let events = runtime.start().unwrap();

    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolPolicyEvaluated { evaluation, .. }
            if evaluation.action == loom_core::ActionKind::Destructive
                && evaluation.decision == loom_core::PolicyDecision::Deny
    )));
    let result = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolCallCompleted { result, .. } => Some(result.clone()),
            _ => None,
        })
        .expect("a denied call completes as a failed result");
    assert!(!result.success);
    assert!(result.output.contains("denied by the workspace policy"));
    // The decision is pinned to this run, and the denial says what would
    // change it, so an operator is not left with an unavailable action.
    assert!(result.output.contains(&run_id.to_string()));
    assert!(
        result
            .output
            .contains("fixed its approval policy when the run started")
    );
    assert!(result.output.contains("start a new run"));
    assert!(result.output.contains("next run"));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AgentEvent::ToolApprovalRequired { .. }))
    );
    assert!(runtime.pending_approval().is_none());
    fs::remove_dir_all(root).unwrap();
}

/// A restored runtime whose stored snapshot predates the pinned policy still
/// reports the policy the run pinned at creation.
#[test]
fn restoring_a_state_without_a_snapshot_policy_reports_the_pinned_policy() {
    let (runtime, root) = destructive_tool_runtime(loom_core::PolicyDecision::Deny);
    let pinned = runtime
        .snapshot()
        .approval_policy
        .expect("a run reports the policy it pinned when it started");
    let mut state = runtime.export_state();
    state.run.approval_policy = None;

    let restored = AgentRuntime::from_state(
        state,
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    )
    .unwrap();

    assert_eq!(restored.snapshot().approval_policy, Some(pinned));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn deterministic_run_waits_for_approval_and_completes() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("create a demo file", ModelId::new("deterministic/demo")).unwrap();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        tools,
    );

    let first_events = runtime.start().unwrap();
    let approval = first_events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolApprovalRequired {
                call,
                attempt_id,
                control_revision,
                ..
            } => Some((call.id, *attempt_id, *control_revision)),
            _ => None,
        })
        .unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::AwaitingApproval);

    let approved = runtime
        .approve_entry(approval.0, approval.1, approval.2)
        .unwrap();
    assert!(approved.continues);
    assert!(runtime.export_state().pending_tool_execution.is_some());
    assert!(!root.join("loom-m1-demo.txt").exists());

    let second_events = runtime.advance().unwrap();
    assert!(root.join("loom-m1-demo.txt").exists());
    let second_approval = second_events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolApprovalRequired {
                call,
                attempt_id,
                control_revision,
                ..
            } => Some((call.id, *attempt_id, *control_revision)),
            _ => None,
        })
        .unwrap();
    let final_events = runtime.approve(second_approval.0).unwrap();

    assert!(final_events.iter().any(|event| {
        matches!(
            event,
            AgentEvent::RunCompleted { snapshot }
                if snapshot.state == AgentRunState::Completed
        )
    }));
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    assert_eq!(
        fs::read_to_string(root.join("loom-m1-demo.txt")).unwrap(),
        "Loom M1 deterministic demo\n"
    );
    let state = runtime.export_state();
    assert_eq!(state.message_timeline_ordinals.len(), state.messages.len());
    let mut timeline_ordinals = state.message_timeline_ordinals.clone();
    timeline_ordinals.extend(
        state
            .activities
            .iter()
            .map(|activity| activity.timeline_ordinal),
    );
    timeline_ordinals.sort_unstable();
    assert!(timeline_ordinals.windows(2).all(|pair| pair[0] < pair[1]));
    let activities = state.activities;
    assert!(activities.iter().any(|activity| {
        activity.kind == AgentActivityKind::ModelTurn
            && activity.status == AgentActivityStatus::Completed
            && activity.completed_at.is_some()
    }));
    assert!(activities.iter().any(|activity| {
        activity.kind == AgentActivityKind::File
            && activity.parent_id.is_some()
            && matches!(
                &activity.data,
                AgentActivityData::File {
                    operation: FileActivityOperation::Write,
                    result: Some(result),
                    ..
                } if result.success
            )
    }));
    assert!(
        activities
            .iter()
            .filter(|activity| activity.kind == AgentActivityKind::ToolCall)
            .all(|activity| activity.parent_id.is_some())
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn project_messages_append_once_and_advance_the_inbox_cursor() {
    let root = workspace();
    let session_id = AgentSessionId::new();
    let task =
        AgentTask::new("coordinate the project", ModelId::new("deterministic/demo")).unwrap();
    let mut runtime = AgentRuntime::new(
        session_id,
        task,
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    let message = AgentMessageRecord {
        message_id: loom_core::AgentMessageId::new(),
        project_id: loom_core::ProjectId::from_uuid(*session_id.as_uuid()),
        task_id: None,
        sender_session_id: AgentSessionId::new(),
        target_session_id: session_id,
        kind: loom_core::AgentMessageKind::Direction,
        project_sequence: 3,
        accepted_at: Timestamp::now(),
        body: "Please prioritize the compatibility review".to_owned(),
    };

    runtime.pending_tool_execution = Some(ToolCall {
        id: loom_core::ToolCallId::new(),
        name: "write_file".to_owned(),
        arguments: serde_json::json!({"path": "result.txt"}),
    });
    assert!(!runtime.append_project_message(&message).unwrap());
    assert_eq!(runtime.last_project_message_sequence(), 0);
    runtime.pending_tool_execution = None;
    assert!(runtime.append_project_message(&message).unwrap());
    assert!(!runtime.append_project_message(&message).unwrap());
    assert_eq!(runtime.last_project_message_sequence(), 3);
    let delivered = runtime.messages().pop().unwrap();
    assert_eq!(delivered.role, MessageRole::User);
    assert_eq!(delivered.name.as_deref(), Some("loom_project_message"));
    assert!(delivered.content.contains("compatibility review"));
    fs::remove_dir_all(root).unwrap();
}

/// Describes every place a wire transcript would be rejected: an assistant tool
/// call whose result is not the next message, or a tool message that answers no
/// open call. OpenAI-compatible routes answer such a request with
/// "insufficient tool messages following tool_calls message".
fn tool_pairing_violations(messages: &[ModelMessage]) -> Vec<String> {
    let mut violations = Vec::new();
    let mut index = 0;
    while index < messages.len() {
        let message = &messages[index];
        index += 1;
        if message.role == MessageRole::Tool {
            violations.push(format!(
                "tool message for {:?} answers no open tool call",
                message.tool_call_id
            ));
            continue;
        }
        for call in &message.tool_calls {
            match messages.get(index) {
                Some(next)
                    if next.role == MessageRole::Tool && next.tool_call_id == Some(call.id) =>
                {
                    index += 1;
                }
                _ => violations.push(format!(
                    "tool call {} ({}) has no tool message directly after it",
                    call.id, call.name
                )),
            }
        }
    }
    violations
}

/// A child finishing while the manager waits for a tool approval must not add a
/// turn between the assistant's tool call and its result: the provider rejects
/// the whole request when that pair is split. The notice is owed instead, and is
/// appended once the call it waited behind is answered.
#[test]
fn a_project_child_notice_waits_for_a_pending_tool_result() {
    let (mut runtime, root) = destructive_tool_runtime(loom_core::PolicyDecision::RequireApproval);
    let events = runtime.start().unwrap();
    let call_id = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolApprovalRequired { call, .. } => Some(call.id),
            _ => None,
        })
        .expect("the gated call waits for approval");
    assert_eq!(runtime.snapshot().state, AgentRunState::AwaitingApproval);

    let notice = "[Project notification] Direct child task 'worker' (task 6f1f) finished \
                  with status Completed without reporting a result."
        .to_owned();
    assert!(
        !runtime.notify_project_child_finished(notice.clone()),
        "a notice waits while an approved call has no result yet"
    );
    assert!(!runtime.messages().iter().any(|message| {
        message.role == MessageRole::User && message.content.contains("Project notification")
    }));

    let approved = runtime.approve(call_id).unwrap();
    assert!(approved.iter().any(|event| matches!(
        event,
        AgentEvent::RunCompleted { snapshot } if snapshot.state == AgentRunState::Completed
    )));
    // The call it waited behind now has its result, so the notice is delivered.
    assert!(runtime.notify_project_child_finished(notice));

    let request = runtime.model_request().unwrap().0;
    assert_eq!(
        tool_pairing_violations(&request.messages),
        Vec::<String>::new(),
        "the notice must not separate a tool call from its result: {:?}",
        request.messages,
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn queued_user_directions_deliver_at_a_safe_boundary() {
    let root = workspace();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("run", ModelId::new("deterministic/demo")).unwrap(),
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    runtime.begin().unwrap();
    runtime.request_input("Which archive behavior?").unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::NeedsInput);

    assert!(
        runtime
            .deliver_queued_direction(1, "Use the first option")
            .unwrap()
    );
    assert_eq!(runtime.snapshot().state, AgentRunState::Executing);
    assert!(runtime.pending_input().is_none());
    assert!(runtime.messages().iter().any(|message| {
        message.role == MessageRole::User && message.content == "Use the first option"
    }));
    assert_eq!(runtime.last_queued_direction_sequence(), 1);
    // Re-delivering the same sequence is a no-op.
    assert!(
        runtime
            .deliver_queued_direction(1, "Use the first option")
            .unwrap()
    );

    // A direction cannot be applied while an interaction is pending.
    runtime.pending_approval = Some(PendingApproval {
        call: ToolCall {
            id: loom_core::ToolCallId::new(),
            name: "apply_patch".to_owned(),
            arguments: serde_json::json!({}),
        },
    });
    assert!(!runtime.deliver_queued_direction(2, "later").unwrap());
    assert_eq!(runtime.last_queued_direction_sequence(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn discarded_directions_are_never_delivered() {
    let root = workspace();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("run", ModelId::new("deterministic/demo")).unwrap(),
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    runtime.begin().unwrap();
    runtime.discard_queued_directions_through(3);
    assert_eq!(runtime.last_queued_direction_sequence(), 3);
    // The queued copies count as handled: nothing reaches the model.
    assert!(runtime.deliver_queued_direction(2, "stale").unwrap());
    assert!(
        !runtime
            .messages()
            .iter()
            .any(|message| message.content == "stale")
    );
    // The cursor never moves backwards, and later directions still deliver.
    runtime.discard_queued_directions_through(1);
    assert_eq!(runtime.last_queued_direction_sequence(), 3);
    assert!(runtime.deliver_queued_direction(4, "fresh").unwrap());
    assert!(
        runtime
            .messages()
            .iter()
            .any(|message| message.content == "fresh")
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn queued_direction_continues_a_completed_run_but_not_failed_or_cancelled() {
    let root = workspace();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("run", ModelId::new("deterministic/demo")).unwrap(),
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    runtime.begin().unwrap();
    loop {
        if !runtime.run_step().unwrap().continues {
            if let Some(pending) = runtime.pending_approval() {
                runtime.approve(pending.id).unwrap();
                continue;
            }
            break;
        }
    }
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    assert!(runtime.snapshot().completed_at.is_some());

    // A direction queued during the final turn (or ACP/Claude Code single-step
    // completion) must continue the completed run rather than stranding.
    assert!(
        runtime
            .deliver_queued_direction(1, "Follow up on the docs")
            .unwrap()
    );
    assert_eq!(runtime.snapshot().state, AgentRunState::Executing);
    assert!(runtime.snapshot().completed_at.is_none());
    assert!(runtime.snapshot().summary.is_none());
    assert_eq!(runtime.last_queued_direction_sequence(), 1);
    assert!(runtime.messages().iter().any(|message| {
        message.role == MessageRole::User && message.content == "Follow up on the docs"
    }));

    // Failed and cancelled runs still refuse queued directions.
    runtime.fail("provider error").unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::Failed);
    assert!(
        !runtime
            .deliver_queued_direction(2, "after failure")
            .unwrap()
    );
    assert_eq!(runtime.last_queued_direction_sequence(), 1);

    let mut cancelled = AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("cancel me", ModelId::new("deterministic/demo")).unwrap(),
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    cancelled.begin().unwrap();
    cancelled.interrupt().unwrap();
    assert_eq!(cancelled.snapshot().state, AgentRunState::Cancelled);
    assert!(
        !cancelled
            .deliver_queued_direction(1, "after cancel")
            .unwrap()
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
struct SleepCommandProvider {
    descriptor: loom_model::ModelDescriptor,
    cursor: usize,
}

#[cfg(unix)]
impl ModelProvider for SleepCommandProvider {
    fn descriptor(&self) -> &loom_model::ModelDescriptor {
        &self.descriptor
    }

    fn stream(
        &mut self,
        _request: &ModelRequest,
        cancel: &CancellationToken,
        sink: &mut dyn loom_model::ModelStreamSink,
    ) -> Result<()> {
        let events = if self.cursor == 0 {
            vec![
                ModelStreamEvent::ToolCallDelta {
                    call: ToolCall {
                        id: loom_core::ToolCallId::new(),
                        name: "run_command".to_owned(),
                        arguments: serde_json::json!({
                            "command": "sleep",
                            "args": ["30"],
                            "timeout_ms": 30_000
                        }),
                    },
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::ToolCall,
                },
            ]
        } else {
            vec![
                ModelStreamEvent::TextDelta {
                    text: "done".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ]
        };
        self.cursor = self.cursor.saturating_add(1);
        for event in events {
            cancel.check()?;
            if sink.emit(event)? == StreamFlow::Stop {
                break;
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.cursor = 0;
    }
}

#[cfg(unix)]
#[test]
fn interrupting_a_run_terminates_a_running_command() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("sleep", ModelId::new("sleep/demo")).unwrap();
    let mut runtime = AgentRuntime::new_with_policy(
        AgentSessionId::new(),
        task,
        Box::new(SleepCommandProvider {
            descriptor: loom_model::ModelDescriptor {
                id: ModelId::new("sleep/demo"),
                provider: loom_model::ProviderId::new("sleep"),
                display_name: "Sleeping test provider".to_owned(),
                context_window: Some(8_192),
                max_input_tokens: None,
                max_output_tokens: None,
                capabilities: loom_model::ModelCapabilities {
                    streaming: true,
                    tool_calling: true,
                    vision: false,
                    json_mode: false,
                },
            },
            cursor: 0,
        }),
        tools,
        loom_core::ApprovalPolicy::auto_approve(),
    );
    let started_tool = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&started_tool);
    runtime.set_event_observer(Arc::new(move |event: &AgentEvent| {
        if let AgentEvent::ToolCallStarted { call, .. } = event
            && call.name == "run_command"
        {
            observed.store(true, Ordering::SeqCst);
        }
    }));
    let control = runtime.control();
    let started = std::time::Instant::now();
    let worker = std::thread::spawn(move || {
        let _ = runtime.start();
        runtime
    });
    while !started_tool.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    control.request_interrupt();
    let runtime = worker.join().unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::Cancelled);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "an interrupt must terminate the running command promptly"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn abandoning_a_parked_project_join_completes_the_original_tool_call() {
    let root = workspace();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("wait for a child", ModelId::new("deterministic/demo")).unwrap(),
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    runtime.begin().unwrap();
    let call = ToolCall {
        id: loom_core::ToolCallId::new(),
        name: "wait_for_project_children".to_owned(),
        arguments: serde_json::json!({"task_ids": []}),
    };
    runtime.pending_tool_execution = Some(call.clone());
    runtime
        .park_pending_project_join("call-0001", call.clone())
        .unwrap();
    assert!(runtime.pending_project_join().is_some());
    assert_eq!(runtime.snapshot().state, AgentRunState::Paused);

    let events = runtime
        .abandon_project_join("the user sent a new direction")
        .unwrap();

    assert!(runtime.pending_project_join().is_none());
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallCompleted { result, .. }
            if result.tool_call_id == call.id && result.success
    )));
    assert!(runtime.messages().iter().any(|message| {
        message.role == MessageRole::Tool
            && message.tool_call_id == Some(call.id)
            && message.content.contains("superseded")
    }));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn interrupted_approved_tool_is_not_replayed_during_recovery() {
    let root = workspace();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("create a demo file", ModelId::new("deterministic/demo")).unwrap(),
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    let events = runtime.start().unwrap();
    let (call_id, attempt_id, control_revision) = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolApprovalRequired {
                call,
                attempt_id,
                control_revision,
                ..
            } => Some((call.id, *attempt_id, *control_revision)),
            _ => None,
        })
        .unwrap();
    runtime
        .approve_entry(call_id, attempt_id, control_revision)
        .unwrap();
    let interrupted_call = runtime.export_state().pending_tool_execution.unwrap();
    assert_eq!(interrupted_call.id, call_id);
    assert!(!root.join("loom-m1-demo.txt").exists());

    let mut recovered = AgentRuntime::from_state(
        runtime.export_state(),
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    )
    .unwrap();
    let recovery_events = recovered.recover_after_restart().unwrap();

    assert!(recovery_events.iter().any(|event| {
        matches!(event, AgentEvent::RecoveryRequired { reason, .. } if reason.contains("not replayed"))
    }));
    let recovered_state = recovered.export_state();
    assert_eq!(recovered_state.run.state, AgentRunState::Failed);
    assert_eq!(recovered_state.pending_tool_execution, None);
    assert_eq!(recovered_state.last_failed_call.unwrap().id, call_id);
    assert!(recovered_state.interactions.iter().any(|interaction| {
        interaction.attempt_id == attempt_id
            && interaction.status == loom_model::AgentInteractionStatus::Approved
            && interaction.decision == Some(ApprovalDecision::Approved)
    }));
    assert!(!root.join("loom-m1-demo.txt").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn plan_proposal_continues_to_the_next_model_step() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("finish the task", ModelId::new("deterministic/plan")).unwrap();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(PlanThenCompleteProvider {
            descriptor: loom_providers::deterministic_descriptor(),
            cursor: 0,
        }),
        tools,
    );

    let events = runtime.start().unwrap();

    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::PlanProposed { plan, .. } if plan.steps.len() == 2
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::RunCompleted { snapshot }
            if snapshot.state == AgentRunState::Completed
    )));
    assert!(
        runtime
            .export_state()
            .messages
            .iter()
            .any(|message| message.role == MessageRole::Tool && message.content == "plan proposed")
    );
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn agent_runtime_exposes_and_executes_server_tool_extensions() {
    let root = workspace();
    let tool_called = Arc::new(AtomicBool::new(false));
    let schema_exposed = Arc::new(AtomicBool::new(false));
    let mut descriptor = loom_providers::deterministic_descriptor();
    descriptor.id = ModelId::new("deterministic/extension");
    let provider = ExtensionToolProvider {
        descriptor,
        cursor: 0,
        saw_extension_tool: Arc::clone(&schema_exposed),
    };
    let tools = ToolExecutor::new(&root)
        .unwrap()
        .with_extension(Arc::new(TestToolExtension {
            called: Arc::clone(&tool_called),
        }));
    let task = AgentTask::new(
        "run the server extension",
        ModelId::new("deterministic/extension"),
    )
    .unwrap();
    let mut runtime = AgentRuntime::new(AgentSessionId::new(), task, Box::new(provider), tools);

    let events = runtime.start().unwrap();

    assert!(schema_exposed.load(Ordering::SeqCst));
    assert!(tool_called.load(Ordering::SeqCst));
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallCompleted { result, .. }
            if result.name == "agent_extension_tool" && result.success
    )));
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_failed_deferral_check_answers_the_tool_call_with_an_error() {
    let root = workspace();
    let tool_called = Arc::new(AtomicBool::new(false));
    let mut descriptor = loom_providers::deterministic_descriptor();
    descriptor.id = ModelId::new("deterministic/extension");
    let provider = ExtensionToolProvider {
        descriptor,
        cursor: 0,
        saw_extension_tool: Arc::new(AtomicBool::new(false)),
    };
    let tools =
        ToolExecutor::new(&root)
            .unwrap()
            .with_extension(Arc::new(FailingDeferralExtension {
                executed: Arc::clone(&tool_called),
                deferrals: AtomicUsize::new(0),
                park_first_call: false,
            }));
    let task = AgentTask::new(
        "run the server extension",
        ModelId::new("deterministic/extension"),
    )
    .unwrap();
    let mut runtime = AgentRuntime::new(AgentSessionId::new(), task, Box::new(provider), tools);

    let events = runtime.start().unwrap();

    assert!(
        !tool_called.load(Ordering::SeqCst),
        "a call whose deferral check failed must not run"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallCompleted { result, .. }
            if result.name == "agent_extension_tool"
                && !result.success
                && result.output.contains("project child state could not be loaded")
    )));
    assert!(runtime.export_state().messages.iter().any(|message| {
        message.role == MessageRole::Tool
            && message.name.as_deref() == Some("agent_extension_tool")
            && message
                .content
                .contains("project child state could not be loaded")
    }));
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_failed_deferral_check_after_a_queued_park_answers_the_tool_call() {
    let root = workspace();
    let tool_called = Arc::new(AtomicBool::new(false));
    let mut descriptor = loom_providers::deterministic_descriptor();
    descriptor.id = ModelId::new("deterministic/extension");
    let provider = ExtensionToolProvider {
        descriptor,
        cursor: 0,
        saw_extension_tool: Arc::new(AtomicBool::new(false)),
    };
    let tools =
        ToolExecutor::new(&root)
            .unwrap()
            .with_extension(Arc::new(FailingDeferralExtension {
                executed: Arc::clone(&tool_called),
                deferrals: AtomicUsize::new(0),
                park_first_call: true,
            }));
    let task = AgentTask::new(
        "run the server extension",
        ModelId::new("deterministic/extension"),
    )
    .unwrap();
    let mut runtime = AgentRuntime::new(AgentSessionId::new(), task, Box::new(provider), tools);

    let events = runtime.start().unwrap();

    // The first check queued a park; the queued call is answered with the
    // failure of the second check instead of being executed.
    assert!(
        !tool_called.load(Ordering::SeqCst),
        "a queued call whose deferral check failed must not run"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallCompleted { result, .. }
            if result.name == "agent_extension_tool" && !result.success
    )));
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    assert!(runtime.export_state().messages.iter().any(|message| {
        message.role == MessageRole::Tool
            && message.tool_call_id.is_some()
            && message
                .content
                .contains("project child state could not be loaded")
    }));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn ask_user_records_tool_output_before_follow_up_message() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("fix archive behavior", ModelId::new("deterministic/ask")).unwrap();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(AskThenCompleteProvider {
            descriptor: loom_providers::deterministic_descriptor(),
            cursor: 0,
        }),
        tools,
    );

    runtime.start().unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::NeedsInput);
    let state = runtime.export_state();
    let call_id = state
        .messages
        .iter()
        .find_map(|message| {
            message
                .tool_calls
                .iter()
                .find(|call| call.name == "ask_user")
                .map(|call| call.id)
        })
        .unwrap();
    assert!(state.messages.iter().any(|message| {
        message.role == MessageRole::Tool
            && message.tool_call_id == Some(call_id)
            && message.content.starts_with("Waiting for user input:")
    }));

    let events = runtime
        .send_message("Preserve the current archive semantics.")
        .unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::RunCompleted { snapshot }
            if snapshot.state == AgentRunState::Completed
    )));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn interrupt_preserves_a_cancelled_run() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("inspect", ModelId::new("deterministic/demo")).unwrap();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        tools,
    );
    runtime.start().unwrap();

    let events = runtime.interrupt().unwrap();

    assert!(events.iter().any(|event| {
        matches!(
            event,
            AgentEvent::RunCompleted { snapshot }
                if snapshot.state == AgentRunState::Cancelled
        )
    }));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn fail_reports_the_admission_reason_as_a_failure() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("inspect", ModelId::new("deterministic/demo")).unwrap();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        tools,
    );
    runtime.start().unwrap();

    let events = runtime
        .fail("waited 30 minutes for a free run slot")
        .unwrap();

    assert_eq!(runtime.run.state, AgentRunState::Failed);
    let summary = runtime.run.summary.expect("a failed run carries a summary");
    assert!(summary.starts_with(loom_model::AGENT_RUN_FAILURE_SUMMARY_PREFIX));
    assert!(summary.contains("waited 30 minutes for a free run slot"));
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::RunCompleted { snapshot }
            if snapshot.state == AgentRunState::Failed
    )));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn refreshing_github_access_updates_the_advertised_tools() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("open a pull request", ModelId::new("deterministic/demo")).unwrap();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        tools,
    );
    let advertises_push = |runtime: &AgentRuntime| {
        runtime
            .model_request()
            .unwrap()
            .0
            .tools
            .iter()
            .any(|tool| tool.name == "github_push_branch")
    };
    assert!(!advertises_push(&runtime));

    runtime.set_github_access(Some("test-token".to_owned()), true, true);
    assert!(advertises_push(&runtime));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn retries_a_failed_patch_after_the_workspace_is_fixed() {
    let root = workspace();
    fs::write(root.join("loom-m1-demo.txt"), "existing\n").unwrap();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("create a demo file", ModelId::new("deterministic/demo")).unwrap();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        tools,
    );

    let first_events = runtime.start().unwrap();
    let patch_approval = first_events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolApprovalRequired { call, .. } if call.name == "apply_patch" => {
                Some(call.id)
            }
            _ => None,
        })
        .unwrap();
    let recovery_events = runtime.approve(patch_approval).unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::AwaitingApproval);

    fs::remove_file(root.join("loom-m1-demo.txt")).unwrap();
    let command_approval = recovery_events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolApprovalRequired { call, .. } if call.name == "run_command" => {
                Some(call.id)
            }
            _ => None,
        })
        .unwrap();
    let final_events = runtime.approve(command_approval).unwrap();

    assert!(final_events.iter().any(|event| {
        matches!(
            event,
            AgentEvent::RunCompleted { snapshot }
                if snapshot.state == AgentRunState::Completed
        )
    }));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn pauses_and_resumes_with_pending_approval() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("pause", ModelId::new("deterministic/demo")).unwrap();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        tools,
    );
    runtime.start().unwrap();
    let paused = runtime.pause().unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::Paused);
    assert!(paused.iter().any(|event| {
        matches!(
            event,
            AgentEvent::RunStateChanged {
                state: AgentRunState::Paused,
                ..
            }
        )
    }));
    runtime.resume().unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::AwaitingApproval);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn follow_up_message_resumes_a_run_waiting_for_input() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("follow up", ModelId::new("deterministic/demo")).unwrap();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        tools,
    );

    let requested = runtime
        .request_input("Which validation should I run?")
        .unwrap();
    let interaction_id = requested
        .iter()
        .find_map(|event| match event {
            AgentEvent::NeedsInput { interaction_id, .. } => Some(*interaction_id),
            _ => None,
        })
        .unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::NeedsInput);
    assert!(requested.iter().any(|event| {
        matches!(event, AgentEvent::NeedsInput { prompt, .. } if prompt.contains("validation"))
    }));
    assert!(
        runtime
            .export_state()
            .interactions
            .iter()
            .any(|interaction| {
                interaction.id == interaction_id
                    && interaction.status == loom_model::AgentInteractionStatus::Pending
            })
    );

    let continued = runtime
        .send_message("Run the standard validation.")
        .unwrap();
    assert!(continued.iter().any(|event| {
        matches!(
            event,
            AgentEvent::UserMessage {
                interaction_id: Some(event_interaction_id),
                text,
                ..
            } if *event_interaction_id == interaction_id && text.contains("standard")
        )
    }));
    assert_eq!(runtime.snapshot().state, AgentRunState::AwaitingApproval);
    assert!(
        runtime
            .export_state()
            .interactions
            .iter()
            .any(|interaction| {
                interaction.id == interaction_id
                    && interaction.status == loom_model::AgentInteractionStatus::Answered
                    && interaction.resolved_at.is_some()
            })
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn input_commands_require_the_current_attempt_and_control_revision() {
    let root = workspace();
    let mut runtime = context_runtime(&root);
    let attempt_id = runtime.snapshot().attempt_id;
    let requested = runtime
        .request_input("Which validation should I run?")
        .unwrap();
    let control_revision = requested
        .iter()
        .find_map(|event| match event {
            AgentEvent::NeedsInput {
                attempt_id,
                control_revision,
                ..
            } => Some((*attempt_id, *control_revision)),
            _ => None,
        })
        .unwrap();
    assert_eq!(control_revision.0, attempt_id);

    let wrong_attempt = runtime.message_entry_at_revision(
        "stale attempt",
        loom_core::RunAttemptId::new(),
        control_revision.1,
    );
    assert_eq!(wrong_attempt.unwrap_err().code, ErrorCode::Conflict);

    let stale_revision = runtime.message_entry_at_revision(
        "stale revision",
        attempt_id,
        control_revision.1.saturating_sub(1),
    );
    assert_eq!(stale_revision.unwrap_err().code, ErrorCode::Conflict);
    assert_eq!(
        runtime.pending_input().as_deref(),
        Some("Which validation should I run?")
    );

    let accepted = runtime
        .message_entry_at_revision(
            "Run the standard validation.",
            attempt_id,
            control_revision.1,
        )
        .unwrap();
    assert!(accepted.events.iter().any(|event| {
        matches!(
            event,
            AgentEvent::UserMessage {
                attempt_id: event_attempt,
                control_revision: event_revision,
                text,
                ..
            } if *event_attempt == attempt_id
                && *event_revision == control_revision.1 + 1
                && text.contains("standard")
        )
    }));
    assert_eq!(runtime.snapshot().control_revision, control_revision.1 + 1);
    assert_eq!(runtime.pending_input(), None);

    let restored = AgentRuntime::from_state(
        runtime.export_state(),
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    )
    .unwrap();
    assert_eq!(restored.snapshot().attempt_id, attempt_id);
    assert_eq!(restored.snapshot().control_revision, control_revision.1 + 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn state_round_trips_and_enforces_tool_limits_explicitly() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("limited", ModelId::new("deterministic/demo")).unwrap();
    let mut runtime = AgentRuntime::new_with_options(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        tools,
        ApprovalPolicy::default(),
        AgentRuntimeOptions {
            limits: SessionLimits {
                max_tool_calls: Some(0),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let events = runtime.start().unwrap();
    assert!(events.iter().any(|event| {
        matches!(
            event,
            AgentEvent::RunLimitReached { status, .. }
                if status.exceeded.contains(&LimitKind::ToolCalls)
        )
    }));
    assert_eq!(runtime.snapshot().state, AgentRunState::Failed);
    let restored = AgentRuntime::from_state(
        runtime.export_state(),
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    )
    .unwrap();
    assert_eq!(restored.messages(), runtime.messages());
    fs::remove_dir_all(root).unwrap();
}

fn completed_model_activity(run_id: RunId) -> AgentActivityRecord {
    let started_at = Timestamp::now();
    AgentActivityRecord {
        id: ActivityId::new(),
        run_id,
        timeline_ordinal: 0,
        parent_id: None,
        step_id: None,
        kind: AgentActivityKind::ModelTurn,
        status: AgentActivityStatus::Completed,
        started_at,
        completed_at: Some(started_at),
        elapsed_ms: Some(1),
        data: AgentActivityData::ModelTurn {
            model: ModelId::new("deterministic/demo"),
        },
    }
}

#[test]
fn restoring_a_streamed_message_with_a_stale_ordinal_repairs_the_timeline() {
    let root = workspace();
    let task = AgentTask::new("repair the timeline", ModelId::new("deterministic/demo")).unwrap();
    let runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    let mut state = runtime.export_state();
    state
        .messages
        .push(ModelMessage::new(MessageRole::Assistant, "streamed reply"));
    state.message_timeline_ordinals.push(2);
    // A streamed assistant row is flushed before its run assigns the
    // finished message an ordinal, so it restores still reading back as zero
    // and collides with the transcript's first message.
    let collided = state.message_timeline_ordinals.len() - 1;
    state.message_timeline_ordinals[collided] = 0;
    // Activities share the same ordinal space, so one that collides with a
    // message is repaired after the messages.
    let run_id = state.run.id;
    let mut colliding_activity = completed_model_activity(run_id);
    colliding_activity.timeline_ordinal = 1;
    let mut later_activity = completed_model_activity(run_id);
    later_activity.timeline_ordinal = 5;
    state.activities = vec![colliding_activity, later_activity];

    let restored = AgentRuntime::from_state(
        state,
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    )
    .unwrap()
    .export_state();

    assert_eq!(
        restored.message_timeline_ordinals.len(),
        restored.messages.len()
    );
    let mut ordinals = restored.message_timeline_ordinals.clone();
    ordinals.extend(
        restored
            .activities
            .iter()
            .map(|activity| activity.timeline_ordinal),
    );
    ordinals.sort_unstable();
    assert!(ordinals.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(
        restored.message_timeline_ordinals[collided] > restored.message_timeline_ordinals[0],
        "the rescued streamed message keeps its position after the repaired ordinal"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn restoring_a_legacy_zeroed_timeline_seeds_unique_ordinals() {
    let root = workspace();
    let task = AgentTask::new("legacy timeline", ModelId::new("deterministic/demo")).unwrap();
    let runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    let mut state = runtime.export_state();
    let run_id = state.run.id;
    // A database written before the ordinal field existed reads every row
    // back as zero, for both messages and activities.
    state.message_timeline_ordinals.fill(0);
    state.activities = vec![
        completed_model_activity(run_id),
        completed_model_activity(run_id),
    ];
    let message_count = state.messages.len() as u64;

    let restored = AgentRuntime::from_state(
        state,
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    )
    .unwrap()
    .export_state();

    assert_eq!(
        restored.message_timeline_ordinals,
        (0..message_count).collect::<Vec<_>>()
    );
    assert_eq!(restored.activities[0].timeline_ordinal, message_count);
    assert_eq!(restored.activities[1].timeline_ordinal, message_count + 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn recovery_discards_waiting_state_from_finished_runs() {
    let root = workspace();
    let task = AgentTask::new(
        "recover stale waiting state",
        ModelId::new("deterministic/demo"),
    )
    .unwrap();
    let runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    let mut state = runtime.export_state();
    state.run.state = AgentRunState::Completed;
    state.attempts[0].state = AgentRunState::Completed;
    state.attempts[0].completed_at = Some(Timestamp::now());
    state.pending_approval = Some(ToolCall {
        id: loom_core::ToolCallId::new(),
        name: "read_file".to_owned(),
        arguments: serde_json::json!({"path": "README.md"}),
    });
    state.pending_input = Some("stale input".to_owned());

    let restored = AgentRuntime::from_state(
        state,
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    )
    .unwrap();

    assert!(restored.pending_approval().is_none());
    assert!(restored.export_state().pending_input.is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn usage_costs_are_counted_against_the_session_budget() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new("costed", ModelId::new("deterministic/demo")).unwrap();
    let mut runtime = AgentRuntime::new_with_options(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        tools,
        ApprovalPolicy::default(),
        AgentRuntimeOptions {
            limits: SessionLimits {
                max_cost_micros: Some(10),
                ..Default::default()
            },
            input_cost_micros_per_1k: 1_000,
            output_cost_micros_per_1k: 1_000,
            ..Default::default()
        },
    );
    runtime.start().unwrap();
    let patch = runtime
        .messages()
        .iter()
        .filter(|message| message.role == MessageRole::Tool)
        .count();
    assert_eq!(patch, 1);
    let approval = runtime
        .export_state()
        .pending_approval
        .expect("patch approval");
    let events = runtime.approve(approval.id).unwrap();
    assert!(events.iter().all(|event| {
        !matches!(
            event,
            AgentEvent::RunLimitReached { status, .. }
                if status.exceeded.contains(&LimitKind::Cost)
        )
    }));
    let command = runtime
        .export_state()
        .pending_approval
        .expect("command approval");
    let events = runtime.approve(command.id).unwrap();
    assert!(events.iter().any(|event| {
        matches!(
            event,
            AgentEvent::RunLimitReached { status, .. }
                if status.exceeded.contains(&LimitKind::Cost)
        )
    }));
    assert!(runtime.usage().cost_micros >= 10);
    fs::remove_dir_all(root).unwrap();
}
fn context_runtime(root: &std::path::Path) -> AgentRuntime {
    AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("Complete the task", ModelId::new("deterministic/demo")).unwrap(),
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(root).unwrap(),
    )
}

#[test]
fn request_system_instructions_include_builtin_tool_guidance() {
    let all = loom_tools::tool_definitions();
    let guidance_only = super::steps::system_instructions_with_builtin_guidance(None, None, &all);
    assert!(guidance_only.starts_with("General agent instructions:"));
    assert!(guidance_only.contains("Be concise and factual; no filler."));
    assert!(guidance_only.contains("search_text"));
    assert!(guidance_only.contains("propose_plan"));
    assert!(guidance_only.contains("ask_user"));

    let combined = super::steps::system_instructions_with_builtin_guidance(
        Some("Be concise."),
        Some("Ship the durable goal"),
        &all,
    );
    assert!(combined.starts_with("Be concise."));
    let goal = combined.find("Goal-driven work:").expect("goal block");
    let general = combined
        .find("General agent instructions:")
        .expect("general block");
    let tools = combined.find("search_text").expect("tool guidance");
    assert!(
        goal < general && general < tools,
        "the goal follows the client text and precedes the general block and tool guidance"
    );

    // The general block is composed even without client instructions or
    // advertised tools, and the client text always comes first.
    assert_eq!(
        super::steps::system_instructions_with_builtin_guidance(Some("Be concise."), None, &[]),
        format!(
            "Be concise.\n\n{}",
            super::steps::GENERAL_AGENT_INSTRUCTIONS
        )
    );
    assert_eq!(
        super::steps::system_instructions_with_builtin_guidance(None, None, &[]),
        super::steps::GENERAL_AGENT_INSTRUCTIONS
    );
    assert_eq!(
        super::steps::system_instructions_with_builtin_guidance(Some("   "), None, &[]),
        super::steps::GENERAL_AGENT_INSTRUCTIONS
    );
}

#[test]
fn model_request_includes_builtin_tool_guidance() {
    let root = workspace();
    let runtime = context_runtime(&root);
    let (request, _) = runtime.model_request().unwrap();
    assert!(request.tools.iter().any(|tool| tool.name == "search_text"));
    assert!(request.messages.iter().any(|message| {
        message.role == MessageRole::System
            && message.content.contains("General agent instructions:")
            && message.content.contains("search_text")
            && message.content.contains("run_command")
    }));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn model_request_puts_client_instructions_before_the_general_block() {
    let root = workspace();
    let mut runtime = context_runtime(&root);
    runtime.task.system_instructions = Some("Client instructions.".to_owned());
    let (request, _) = runtime.model_request().unwrap();
    let system = request
        .messages
        .iter()
        .find(|message| message.role == MessageRole::System)
        .expect("system instructions message");
    assert!(system.content.starts_with("Client instructions.\n\n"));
    assert!(system.content.contains("General agent instructions:"));
    assert!(system.content.contains("search_text"));
    fs::remove_dir_all(root).unwrap();
}

/// A runtime with a scripted provider and an optional goal, so a test drives
/// the claim and continuation turns exactly.
fn goal_runtime(
    root: &std::path::Path,
    goal: Option<&str>,
    steps: Vec<Vec<ModelStreamEvent>>,
) -> AgentRuntime {
    let mut runtime = context_runtime(root);
    runtime.provider = Some(Box::new(loom_providers::DeterministicProvider {
        descriptor: loom_providers::deterministic_descriptor(),
        steps,
        cursor: 0,
    }));
    runtime.set_goal(goal.map(str::to_owned));
    runtime
}

fn goal_claim_step(summary: &str) -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::TextDelta {
            text: "I can show the goal is reached.".to_owned(),
        },
        ModelStreamEvent::ToolCallDelta {
            call: ToolCall {
                id: loom_core::ToolCallId::new(),
                name: "claim_goal_reached".to_owned(),
                arguments: serde_json::json!({ "summary": summary }),
            },
        },
        ModelStreamEvent::Completed {
            reason: loom_model::FinishReason::ToolCall,
        },
    ]
}

fn reply_step(text: &str) -> Vec<ModelStreamEvent> {
    vec![
        ModelStreamEvent::TextDelta {
            text: text.to_owned(),
        },
        ModelStreamEvent::Completed {
            reason: loom_model::FinishReason::Stop,
        },
    ]
}

/// The goal steers the run: a plain reply is not accepted as the end, and the
/// run finishes only after `claim_goal_reached` records the evidence.
#[test]
fn a_goal_run_continues_until_the_agent_claims_it() {
    let root = workspace();
    let mut runtime = goal_runtime(
        &root,
        Some("Ship the durable goal"),
        vec![
            reply_step("I inspected the workspace."),
            goal_claim_step("The validation suite passes."),
            reply_step("The goal is reached."),
        ],
    );

    let events = runtime.start().unwrap();

    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    assert_eq!(runtime.goal_claim(), Some("The validation suite passes."));
    assert_eq!(runtime.provider_cursor, 3, "one continuation turn was made");
    assert!(runtime.messages().iter().any(|message| {
        message.role == MessageRole::User
            && message.name.as_deref() == Some("loom_goal_continuation")
            && message.content.contains("Ship the durable goal")
    }));
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallCompleted { result, .. }
            if result.name == "claim_goal_reached" && result.success
    )));
    fs::remove_dir_all(root).unwrap();
}

/// A claim without evidence is refused, so the run stays open instead of
/// finishing on a claim it cannot support.
#[test]
fn a_goal_claim_without_evidence_is_answered_with_a_tool_error() {
    let root = workspace();
    let mut runtime = goal_runtime(
        &root,
        Some("Ship the durable goal"),
        vec![goal_claim_step("   "), reply_step("Still working.")],
    );

    let events = runtime.start().unwrap();

    assert_eq!(runtime.goal_claim(), None);
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallCompleted { result, .. }
            if result.name == "claim_goal_reached"
                && !result.success
                && result.output.contains("requires a non-empty summary")
    )));
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    assert!(
        runtime
            .snapshot()
            .summary
            .unwrap_or_default()
            .contains("the goal was not claimed reached"),
        "an unclaimed goal is reported instead of being read as reached"
    );
    fs::remove_dir_all(root).unwrap();
}

/// A run whose model keeps ending its turns without a claim is nudged a bounded
/// number of times and then completes, so it cannot spin forever.
#[test]
fn an_unclaimed_goal_stops_after_the_continuation_budget() {
    let root = workspace();
    let mut runtime = goal_runtime(
        &root,
        Some("Ship the durable goal"),
        vec![reply_step("Done, I think.")],
    );

    runtime.start().unwrap();

    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    assert_eq!(runtime.goal_continuations, MAX_GOAL_CONTINUATIONS);
    assert_eq!(
        runtime
            .messages()
            .iter()
            .filter(|message| message.name.as_deref() == Some("loom_goal_continuation"))
            .count(),
        usize::try_from(MAX_GOAL_CONTINUATIONS).unwrap_or(usize::MAX)
    );
    assert!(
        runtime
            .snapshot()
            .summary
            .unwrap_or_default()
            .contains("the goal was not claimed reached")
    );
    fs::remove_dir_all(root).unwrap();
}

/// The claim tool belongs to the goal: it is advertised only for a goal-driven
/// run, and calling it without a goal is answered as a tool error.
#[test]
fn the_claim_tool_is_only_offered_for_a_goal() {
    let root = workspace();
    let runtime = goal_runtime(&root, None, vec![goal_claim_step("No goal here.")]);
    let (request, _) = runtime.model_request().unwrap();
    assert!(
        !request
            .tools
            .iter()
            .any(|tool| tool.name == "claim_goal_reached")
    );
    assert!(!request.messages.iter().any(|message| {
        message.role == MessageRole::System && message.content.contains("Goal-driven work:")
    }));
    let mut runtime = runtime;
    let events = runtime.start().unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallCompleted { result, .. }
            if result.name == "claim_goal_reached"
                && !result.success
                && result.output.contains("the session has no goal")
    )));
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    fs::remove_dir_all(root).unwrap();
}

/// Agent harnesses (`agy`, `claude`) do not receive Loom's tool schemas, so a
/// session goal must not nag them to call `claim_goal_reached` or loop on
/// unclaimed continuations.
#[test]
fn a_harness_provider_with_a_goal_does_not_loop_asking_for_claim_goal_reached() {
    let root = workspace();
    let mut runtime = context_runtime(&root);
    let mut descriptor = loom_providers::deterministic_descriptor();
    descriptor.capabilities.tool_calling = false;
    runtime.provider = Some(Box::new(loom_providers::DeterministicProvider {
        descriptor,
        steps: vec![reply_step("Implemented and verified.")],
        cursor: 0,
    }));
    runtime.set_goal(Some("Ship slices 1-4".to_owned()));

    let (request, _) = runtime.model_request().unwrap();
    let system = request
        .messages
        .iter()
        .find(|m| m.role == MessageRole::System)
        .expect("system message");
    assert!(
        system.content.contains("Goal-driven work:"),
        "{}",
        system.content
    );
    assert!(
        system.content.contains("Ship slices 1-4"),
        "{}",
        system.content
    );
    assert!(
        !system.content.contains("claim_goal_reached"),
        "harness must not be told to call claim_goal_reached: {}",
        system.content
    );
    assert!(
        !system.content.contains("ask_user"),
        "harness must not be told to call ask_user: {}",
        system.content
    );

    runtime.start().unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    assert_eq!(runtime.goal_continuations, 0);
    assert!(
        !runtime
            .messages()
            .iter()
            .any(|m| m.name.as_deref() == Some("loom_goal_continuation"))
    );
    assert!(
        !runtime
            .snapshot()
            .summary
            .unwrap_or_default()
            .contains("the goal was not claimed reached")
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn harness_plan_context_and_cost_events_update_runtime_state() {
    let root = workspace();
    let mut runtime = context_runtime(&root);
    let mut descriptor = loom_providers::deterministic_descriptor();
    descriptor.capabilities.tool_calling = false;
    runtime.provider = Some(Box::new(loom_providers::DeterministicProvider {
        descriptor,
        steps: vec![vec![
            ModelStreamEvent::Plan {
                plan: loom_model::AgentPlan {
                    steps: vec![loom_model::AgentPlanStep {
                        id: "step-1".to_owned(),
                        description: "Run checks".to_owned(),
                    }],
                    title: None,
                },
            },
            ModelStreamEvent::ContextUsage {
                used_tokens: 4_000,
                total_tokens: 128_000,
            },
            ModelStreamEvent::ProviderCost { cost_micros: 2_500 },
            ModelStreamEvent::TextDelta {
                text: "All done.".to_owned(),
            },
            ModelStreamEvent::Completed {
                reason: loom_model::FinishReason::Stop,
            },
        ]],
        cursor: 0,
    }));

    let events = runtime.start().unwrap();
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::PlanProposed { plan, .. } if plan.steps.len() == 1
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ContextInspected { inspection, .. }
            if inspection.included_tokens == 4_000
                && inspection.budget.context_window == Some(128_000)
    )));
    assert_eq!(runtime.plan().steps.len(), 1);
    assert_eq!(runtime.usage().cost_micros, 2_500);
    fs::remove_dir_all(root).unwrap();
}

/// Changing the goal reopens it: a claim made for the previous goal no longer
/// counts, and setting the same goal again is a no-op.
#[test]
fn changing_the_goal_reopens_the_claim() {
    let root = workspace();
    let mut runtime = goal_runtime(&root, Some("Ship the durable goal"), Vec::new());
    runtime.set_goal(Some("Ship the durable goal".to_owned()));
    assert!(runtime.set_goal(Some("Fix the failing tests".to_owned())));
    assert_eq!(runtime.goal(), Some("Fix the failing tests"));
    assert!(!runtime.set_goal(Some("Fix the failing tests".to_owned())));
    runtime.goal_claim = Some("old evidence".to_owned());
    assert!(runtime.set_goal(None));
    assert_eq!(runtime.goal(), None);
    assert_eq!(runtime.goal_claim(), None);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn model_request_includes_the_general_block_without_tools() {
    let root = workspace();
    let descriptor = loom_model::ModelDescriptor {
        id: ModelId::new("guidance/demo"),
        provider: loom_model::ProviderId::new("guidance"),
        display_name: "Guidance test model".to_owned(),
        context_window: Some(8_192),
        max_input_tokens: Some(4_096),
        max_output_tokens: Some(1_024),
        capabilities: loom_model::ModelCapabilities {
            streaming: true,
            tool_calling: false,
            vision: false,
            json_mode: false,
        },
    };
    let runtime = AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("Answer without tools", descriptor.id.clone()).unwrap(),
        Box::new(PlanThenCompleteProvider {
            descriptor,
            cursor: 0,
        }),
        ToolExecutor::new(&root).unwrap(),
    );

    let (request, _) = runtime.model_request().unwrap();
    assert!(request.tools.is_empty());
    assert!(request.messages.iter().any(|message| {
        message.role == MessageRole::System
            && message.content.starts_with("General agent instructions:")
    }));
    assert!(
        !request
            .messages
            .iter()
            .any(|message| message.content.contains("search_text"))
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn tool_schema_tokens_are_charged_once_and_output_reserve_is_sent() {
    let root = workspace();
    let mut runtime = context_runtime(&root);
    let (baseline, _) = runtime.model_request().unwrap();
    let count = runtime.provider().unwrap().count_tokens(&baseline);
    runtime.options.context.max_input_tokens = Some(count);
    runtime.options.context.reserved_output_tokens = Some(512);
    let (request, inspection) = runtime.model_request().unwrap();
    assert_eq!(inspection.included_tokens, count);
    assert_eq!(inspection.budget.effective_input_tokens, Some(count));
    assert_eq!(request.options.max_output_tokens, Some(512));
    assert!(inspection.within_budget());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_context_limit_error_names_the_model_window_and_tool_schemas() {
    let root = workspace();
    let mut runtime = context_runtime(&root);
    let (baseline, _) = runtime.model_request().unwrap();
    let tool_tokens = runtime.provider().unwrap().count_tokens(&ModelRequest {
        messages: Vec::new(),
        ..baseline
    });
    // Room for the tool schemas and one token more: the task cannot fit.
    runtime.options.context.max_input_tokens = Some(tool_tokens + 1);
    runtime.options.context.reserved_output_tokens = Some(512);
    let error = runtime.model_request().unwrap_err();
    assert_eq!(error.code, ErrorCode::ContextLimitExceeded);
    assert!(
        error.message.contains("tokens needed, 1 available"),
        "{error}"
    );
    assert!(error.message.contains("window 16384 tokens"), "{error}");
    assert!(error.message.contains("output reserve 512"), "{error}");
    assert!(error.message.contains("tool schemas"), "{error}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn model_request_uses_provider_and_remaining_session_token_limits() {
    let root = workspace();
    let descriptor = loom_model::ModelDescriptor {
        id: ModelId::new("limits/demo"),
        provider: loom_model::ProviderId::new("limits"),
        display_name: "Limits test model".to_owned(),
        context_window: Some(8_192),
        max_input_tokens: Some(2_000),
        max_output_tokens: Some(2_048),
        capabilities: loom_model::ModelCapabilities {
            streaming: true,
            tool_calling: false,
            vision: false,
            json_mode: false,
        },
    };
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("Respect provider limits", descriptor.id.clone()).unwrap(),
        Box::new(PlanThenCompleteProvider {
            descriptor,
            cursor: 0,
        }),
        ToolExecutor::new(&root).unwrap(),
    );
    runtime.options.limits.max_output_tokens = Some(512);
    runtime.usage.output_tokens = 100;

    let (request, inspection) = runtime.model_request().unwrap();
    assert_eq!(inspection.budget.context_window, Some(8_192));
    assert_eq!(inspection.budget.requested_input_tokens, Some(2_000));
    assert_eq!(inspection.budget.reserved_output_tokens, 412);
    assert_eq!(request.options.max_output_tokens, Some(412));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn incomplete_model_response_keeps_partial_text_and_fails_without_retrying() {
    let root = workspace();
    let calls = Arc::new(Mutex::new(0));
    let descriptor = loom_model::ModelDescriptor {
        id: ModelId::new("incomplete/demo"),
        provider: loom_model::ProviderId::new("incomplete"),
        display_name: "Incomplete test model".to_owned(),
        context_window: Some(8_192),
        max_input_tokens: None,
        max_output_tokens: Some(4_096),
        capabilities: loom_model::ModelCapabilities {
            streaming: true,
            tool_calling: false,
            vision: false,
            json_mode: false,
        },
    };
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("Keep partial output", descriptor.id.clone()).unwrap(),
        Box::new(IncompleteProvider {
            descriptor,
            calls: Arc::clone(&calls),
        }),
        ToolExecutor::new(&root).unwrap(),
    );

    let mut events = Vec::new();
    runtime.advance_step(&mut events).unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::UsageLimitsReported { limits, .. } if limits.status == "allowed"
    )));
    assert_eq!(runtime.run.state, AgentRunState::Failed);
    assert_eq!(runtime.messages.last().unwrap().content, "partial answer");
    assert_eq!(runtime.usage.output_tokens, 3);
    assert_eq!(*calls.lock().unwrap(), 1);
    fs::remove_dir_all(root).unwrap();
}

fn truncating_descriptor() -> loom_model::ModelDescriptor {
    loom_model::ModelDescriptor {
        id: ModelId::new("truncating/demo"),
        provider: loom_model::ProviderId::new("truncating"),
        display_name: "Truncating test model".to_owned(),
        context_window: Some(8_192),
        max_input_tokens: None,
        max_output_tokens: Some(4_096),
        capabilities: loom_model::ModelCapabilities {
            streaming: true,
            tool_calling: false,
            vision: false,
            json_mode: false,
        },
    }
}

#[test]
fn length_truncated_turn_resumes_and_completes() {
    let root = workspace();
    let descriptor = truncating_descriptor();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("Finish after truncation", descriptor.id.clone()).unwrap(),
        Box::new(TruncatingProvider {
            descriptor,
            cursor: 0,
        }),
        ToolExecutor::new(&root).unwrap(),
    );

    let events = runtime.start().unwrap();

    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::RunCompleted { snapshot }
            if snapshot.state == AgentRunState::Completed
    )));
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    assert!(runtime.messages().iter().any(|message| {
        message.name.as_deref() == Some("loom_output_limit_continuation")
            && message.role == MessageRole::User
    }));
    assert!(runtime.messages().iter().any(|message| {
        message.role == MessageRole::Assistant
            && message.reasoning_content.as_deref() == Some("weighing the options")
    }));
    assert!(runtime.messages().iter().any(|message| {
        message.role == MessageRole::Assistant && message.content == "Concise final answer."
    }));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn repeated_length_truncation_fails_with_a_clear_message() {
    let root = workspace();
    let calls = Arc::new(Mutex::new(0));
    let descriptor = truncating_descriptor();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("Never finish", descriptor.id.clone()).unwrap(),
        Box::new(AlwaysTruncatingProvider {
            descriptor,
            calls: Arc::clone(&calls),
        }),
        ToolExecutor::new(&root).unwrap(),
    );

    runtime.start().unwrap();

    assert_eq!(runtime.snapshot().state, AgentRunState::Failed);
    assert_eq!(
        *calls.lock().unwrap(),
        u8::try_from(MAX_OUTPUT_TRUNCATION_RETRIES + 1).unwrap()
    );
    let summary = runtime.snapshot().summary.unwrap_or_default();
    assert!(
        summary.starts_with(loom_model::AGENT_RUN_FAILURE_SUMMARY_PREFIX),
        "unexpected summary: {summary}"
    );
    assert!(
        summary.contains("output token limit"),
        "unexpected summary: {summary}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn undecodable_tool_call_is_answered_in_turn_and_recovered() {
    let root = workspace();
    let descriptor = truncating_descriptor();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("Resend an undecodable call", descriptor.id.clone()).unwrap(),
        Box::new(UndecodableThenCompleteProvider {
            descriptor,
            cursor: 0,
        }),
        ToolExecutor::new(&root).unwrap(),
    );

    let events = runtime.start().unwrap();

    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    let (name, output) = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolCallCompleted { result, .. } if !result.success => {
                Some((result.name.clone(), result.output.clone()))
            }
            _ => None,
        })
        .expect("the undecodable call must be answered with a failed tool result");
    assert_eq!(name, "write_file");
    assert!(
        output.contains("write_file") && output.contains(UNDECODABLE_REASON),
        "unexpected tool error: {output}"
    );
    assert!(runtime.export_state().messages.iter().any(|message| {
        message.role == MessageRole::Tool
            && message.tool_call_id.is_some()
            && message.content == output
    }));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn repeated_undecodable_calls_fail_and_stay_retryable() {
    let root = workspace();
    let calls = Arc::new(Mutex::new(0));
    let descriptor = truncating_descriptor();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        AgentTask::new("Never decode a tool call", descriptor.id.clone()).unwrap(),
        Box::new(AlwaysUndecodableProvider {
            descriptor,
            calls: Arc::clone(&calls),
        }),
        ToolExecutor::new(&root).unwrap(),
    );

    runtime.start().unwrap();

    assert_eq!(runtime.snapshot().state, AgentRunState::Failed);
    assert_eq!(
        *calls.lock().unwrap(),
        u8::try_from(MAX_INVALID_TOOL_CALL_RETRIES + 1).unwrap()
    );
    let summary = runtime.snapshot().summary.unwrap_or_default();
    assert!(
        summary.contains("write_file"),
        "unexpected summary: {summary}"
    );
    assert!(
        summary.contains("27920 bytes"),
        "unexpected summary: {summary}"
    );
    runtime
        .retry_entry()
        .expect("a failed undecodable call must remain retryable");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_compacted_request_keeps_the_session_goal() {
    let root = workspace();
    let mut runtime = context_runtime(&root);
    runtime.task.system_instructions = Some("Be concise.".to_owned());
    runtime.set_goal(Some("ship the durable goal".to_owned()));
    runtime.options.context.max_input_tokens = Some(4_000);
    for i in 0..30 {
        runtime.messages.push(ModelMessage::new(
            MessageRole::Assistant,
            format!("Step {i}: {}", "work details ".repeat(100)),
        ));
    }
    runtime
        .messages
        .push(ModelMessage::new(MessageRole::Assistant, "latest result"));

    let (request, inspection) = runtime.model_request().unwrap();

    assert!(inspection.compacted, "the fixture forces compaction");
    assert!(
        request.messages.iter().any(|message| {
            message.role == MessageRole::System
                && message.content.contains("Goal-driven work:")
                && message.content.contains("ship the durable goal")
        }),
        "compaction must not drop the goal stated outside the transcript"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_goal_is_stated_on_every_request_with_the_claim_tool() {
    let root = workspace();
    let runtime = goal_runtime(&root, Some("Ship the durable goal"), Vec::new());
    let (request, _) = runtime.model_request().unwrap();
    assert!(
        request
            .tools
            .iter()
            .any(|tool| tool.name == "claim_goal_reached")
    );
    assert!(request.messages.iter().any(|message| {
        message.role == MessageRole::System
            && message.content.contains("Goal-driven work:")
            && message.content.contains("Ship the durable goal")
            && message.content.contains("claim_goal_reached")
    }));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn context_checkpoint_survives_recovery_and_advances_only_for_new_history() {
    let root = workspace();
    let mut runtime = context_runtime(&root);
    runtime.options.context.max_input_tokens = Some(4_000);
    runtime.messages.push(ModelMessage::new(
        MessageRole::User,
        "Keep all public signatures unchanged.",
    ));
    let missing_output_call = ToolCall {
        id: loom_core::ToolCallId::new(),
        name: "read_file".to_owned(),
        arguments: serde_json::json!({"path": "archive.rs"}),
    };
    runtime.messages.push(ModelMessage {
        role: MessageRole::Assistant,
        content: String::new(),
        name: None,
        tool_call_id: None,
        tool_calls: vec![missing_output_call],
        reasoning_content: None,
        provider_session: None,
    });
    for i in 0..30 {
        runtime.messages.push(ModelMessage::new(
            MessageRole::Assistant,
            format!("Step {i}: {}", "work details ".repeat(100)),
        ));
    }
    runtime
        .messages
        .push(ModelMessage::new(MessageRole::Assistant, "latest result"));
    let (request, inspection) = runtime.model_request().unwrap();
    assert!(inspection.compacted);
    let boundary = inspection.summary.as_ref().unwrap().source_message_count;
    assert!(boundary >= 3);
    let initial_count = initial_messages(&runtime.task).len();
    let source = &runtime.messages[initial_count..];
    let repaired = repair_tool_transcript(source.to_vec(), source);
    assert!(repaired[..boundary].iter().any(|message| {
        message.role == MessageRole::Tool
            && message.content == "No tool output was recorded; continue from the current state."
    }));
    assert_eq!(
        inspection.summary.as_ref().unwrap().projection_version,
        CONTEXT_PROJECTION_VERSION
    );
    assert!(
        !inspection
            .summary
            .as_ref()
            .unwrap()
            .source_digest
            .is_empty()
    );
    let digest = inspection.summary.as_ref().unwrap().source_digest.clone();
    runtime.context_checkpoint = inspection.summary.clone();
    runtime.context_inspection = Some(inspection);
    // The general agent instructions are part of every request, so give the
    // restored run room for the saved summary plus that block. The checkpoint
    // must then be reused as-is instead of being recomputed by a new
    // compaction pass that the old, tighter budget would trigger.
    runtime.options.context.max_input_tokens = Some(6_000);
    let state = runtime.export_state();
    let mut legacy = serde_json::to_value(&state).unwrap();
    legacy
        .as_object_mut()
        .unwrap()
        .remove("message_timeline_ordinals");
    let restored_legacy = AgentRuntime::from_state(
        serde_json::from_value(legacy).unwrap(),
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    )
    .unwrap()
    .export_state();
    assert_eq!(
        restored_legacy.message_timeline_ordinals.len(),
        restored_legacy.messages.len()
    );
    let mut restored_ordinals = restored_legacy.message_timeline_ordinals.clone();
    restored_ordinals.extend(
        restored_legacy
            .activities
            .iter()
            .map(|activity| activity.timeline_ordinal),
    );
    restored_ordinals.sort_unstable();
    assert!(restored_ordinals.windows(2).all(|pair| pair[0] < pair[1]));
    let serialized = serde_json::to_string(&state).unwrap();
    let mut restored = AgentRuntime::from_state(
        serde_json::from_str(&serialized).unwrap(),
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    )
    .unwrap();
    let (next_request, next) = restored.model_request().unwrap();
    assert!(!next.compacted);
    assert_eq!(
        next.summary.as_ref().unwrap().source_message_count,
        boundary
    );
    assert_eq!(next.summary.as_ref().unwrap().source_digest, digest);
    assert_eq!(next_request.messages, request.messages);
    assert!(
        next_request
            .messages
            .iter()
            .any(|message| message.content == "Keep all public signatures unchanged.")
    );
    for _ in 0..20 {
        restored.messages.push(ModelMessage::new(
            MessageRole::Assistant,
            "more progress ".repeat(100),
        ));
    }
    restored.messages.push(ModelMessage::new(
        MessageRole::User,
        "Now add a regression test.",
    ));
    let (request, next) = restored.model_request().unwrap();
    assert!(next.compacted);
    assert!(next.summary.unwrap().source_message_count > boundary);
    assert_eq!(
        request.messages.last().unwrap().content,
        "Now add a regression test."
    );
    assert_eq!(state.messages.len(), runtime.messages.len());
    let mut legacy = serde_json::to_value(state).unwrap();
    legacy.as_object_mut().unwrap().remove("context_checkpoint");
    assert!(
        serde_json::from_value::<AgentRuntimeState>(legacy)
            .unwrap()
            .context_checkpoint
            .is_none()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn stale_context_checkpoint_is_rebuilt_from_repaired_history() {
    let root = workspace();
    let mut runtime = context_runtime(&root);
    runtime.options.context.max_input_tokens = Some(4_000);
    runtime.messages.push(ModelMessage::new(
        MessageRole::User,
        "Preserve the existing public API.",
    ));
    for i in 0..30 {
        runtime.messages.push(ModelMessage::new(
            MessageRole::Assistant,
            format!("Step {i}: {}", "work details ".repeat(100)),
        ));
    }
    runtime
        .messages
        .push(ModelMessage::new(MessageRole::Assistant, "latest result"));
    let (_, inspection) = runtime.model_request().unwrap();
    let checkpoint = inspection.summary.unwrap();
    assert!(checkpoint.source_message_count > 0);

    let first_conversation_index = initial_messages(&runtime.task).len();
    runtime.messages[first_conversation_index].content =
        "Revised canonical request. ".to_owned() + &"updated details ".repeat(100);
    runtime.context_checkpoint = Some(checkpoint.clone());

    let (_, rebuilt) = runtime.model_request().unwrap();
    assert!(rebuilt.compacted);
    let rebuilt_summary = rebuilt.summary.unwrap();
    assert_ne!(rebuilt_summary.source_digest, checkpoint.source_digest);
    assert_eq!(
        rebuilt_summary.projection_version,
        CONTEXT_PROJECTION_VERSION
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn explicit_context_window_cannot_raise_the_model_limit() {
    let root = workspace();
    let mut runtime = context_runtime(&root);
    runtime.options.context.context_window = Some(1_000_000);
    let (_, inspection) = runtime.model_request().unwrap();
    assert_eq!(
        inspection.budget.context_window,
        runtime
            .provider()
            .unwrap()
            .descriptor()
            .context_window
            .map(u64::from)
    );
    runtime.options.context.context_window = Some(4_000);
    let (_, inspection) = runtime.model_request().unwrap();
    assert_eq!(inspection.budget.context_window, Some(4_000));
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn unknown_model_uses_a_visible_fallback_and_changed_limits_are_reapplied() {
    let root = workspace();
    let mut runtime = context_runtime(&root);
    let mut descriptor = runtime.provider().unwrap().descriptor().clone();
    descriptor.context_window = None;
    runtime.provider = Some(Box::new(
        loom_providers::OpenAiCompatibleProvider::with_descriptor(
            "http://unused",
            "unused",
            descriptor.clone(),
        ),
    ));
    let (_, inspection) = runtime.model_request().unwrap();
    assert_eq!(inspection.budget.context_window, Some(8_192));
    assert!(
        inspection
            .items
            .iter()
            .any(|item| item.label.contains("fallback"))
    );
    descriptor.context_window = Some(4_096);
    runtime.provider = Some(Box::new(
        loom_providers::OpenAiCompatibleProvider::with_descriptor(
            "http://unused",
            "unused",
            descriptor,
        ),
    ));
    let (_, inspection) = runtime.model_request().unwrap();
    assert_eq!(inspection.budget.context_window, Some(4_096));
    assert!(
        !inspection
            .items
            .iter()
            .any(|item| item.label.contains("fallback"))
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn model_advertising_output_as_large_as_the_context_can_start_a_turn() {
    let root = workspace();
    let mut runtime = context_runtime(&root);
    let mut descriptor = runtime.provider().unwrap().descriptor().clone();
    descriptor.context_window = Some(500_000);
    descriptor.max_output_tokens = Some(500_000);
    runtime.provider = Some(Box::new(DeterministicProvider {
        descriptor,
        steps: vec![vec![ModelStreamEvent::Completed {
            reason: loom_model::FinishReason::Stop,
        }]],
        cursor: 0,
    }));

    let events = runtime.start().unwrap();

    assert!(
        events
            .iter()
            .any(|event| matches!(event, AgentEvent::StepStarted { .. })),
        "the turn starts instead of failing its own context budget"
    );
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::ContextError { .. } | AgentEvent::RunLimitReached { .. }
    )));
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    let inspection = runtime.context_inspection().expect("context inspection");
    assert_eq!(inspection.budget.context_window, Some(500_000));
    assert_eq!(inspection.budget.reserved_output_tokens, 8_192);
    assert_eq!(inspection.budget.effective_input_tokens, Some(491_808));
    fs::remove_dir_all(root).unwrap();
}

/// Acceptance fixture: a representative task must run to completion,
/// execute its tools in model order, and produce the expected workspace
/// change without recovery.
#[test]
fn acceptance_demo_task_completes_with_ordered_tool_calls() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let task = AgentTask::new(
        "inspect, change, and validate the workspace",
        ModelId::new("deterministic/demo"),
    )
    .unwrap();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        tools,
    );

    let mut events = runtime.start().unwrap();
    let mut approved = Vec::new();
    loop {
        if let Some(AgentEvent::RunCompleted { snapshot }) = events
            .iter()
            .find(|event| matches!(event, AgentEvent::RunCompleted { .. }))
        {
            assert_eq!(snapshot.state, AgentRunState::Completed);
            break;
        }
        if let Some(call) = events.iter().find_map(|event| match event {
            AgentEvent::ToolApprovalRequired { call, .. } => Some(call.clone()),
            _ => None,
        }) {
            approved.push(call.name.clone());
            events = runtime.approve(call.id).unwrap();
        } else {
            events = runtime.advance().unwrap();
        }
    }

    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    assert_eq!(
        approved,
        vec!["apply_patch".to_owned(), "run_command".to_owned()]
    );
    assert_eq!(
        fs::read_to_string(root.join("loom-m1-demo.txt")).unwrap(),
        "Loom M1 deterministic demo\n"
    );
    assert!(runtime.usage().tool_calls >= 3);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn read_only_tool_calls_overlap_and_keep_model_order() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    };

    use loom_model::{FinishReason, ModelStreamEvent, ToolDefinition};

    struct SlowRead {
        current: Arc<AtomicUsize>,
        max: Arc<AtomicUsize>,
    }

    impl ToolExtension for SlowRead {
        fn definitions(&self) -> Vec<ToolDefinition> {
            Vec::new()
        }

        fn action_kind(&self, _call: &ToolCall) -> Option<loom_core::ActionKind> {
            Some(loom_core::ActionKind::Read)
        }

        fn execute(&self, call: &ToolCall) -> ToolResult {
            let current = self.current.fetch_add(1, AtomicOrdering::SeqCst) + 1;
            self.max.fetch_max(current, AtomicOrdering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(120));
            let label = call
                .arguments
                .get("label")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("?");
            self.current.fetch_sub(1, AtomicOrdering::SeqCst);
            ToolResult::success(call, format!("read {label}"))
        }
    }

    let root = workspace();
    let current = Arc::new(AtomicUsize::new(0));
    let max = Arc::new(AtomicUsize::new(0));
    let tools = ToolExecutor::new(&root)
        .unwrap()
        .with_extension(Arc::new(SlowRead {
            current: current.clone(),
            max: max.clone(),
        }));
    let call = |label: &str| ToolCall {
        id: loom_core::ToolCallId::new(),
        name: "slow_read".to_owned(),
        arguments: serde_json::json!({ "label": label }),
    };
    let provider = DeterministicProvider {
        descriptor: loom_providers::deterministic_descriptor(),
        steps: vec![
            vec![
                ModelStreamEvent::ToolCallDelta {
                    call: call("first"),
                },
                ModelStreamEvent::ToolCallDelta {
                    call: call("second"),
                },
                ModelStreamEvent::Completed {
                    reason: FinishReason::ToolCall,
                },
            ],
            vec![
                ModelStreamEvent::TextDelta {
                    text: "done".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ],
        ],
        cursor: 0,
    };
    let task = AgentTask::new("read two things", ModelId::new("gpt-6-luna")).unwrap();
    let mut runtime = AgentRuntime::new(AgentSessionId::new(), task, Box::new(provider), tools);
    runtime.set_read_pool(Arc::new(crate::pool::BoundedPool::new(2)));

    runtime.start().unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    assert!(
        max.load(AtomicOrdering::SeqCst) >= 2,
        "read-only tool calls should overlap"
    );
    let outputs = runtime
        .export_state()
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::Tool)
        .map(|message| message.content.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        outputs,
        vec!["read first".to_owned(), "read second".to_owned()]
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn read_only_tool_calls_respect_the_bounded_pool_limit() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    };

    use loom_model::{FinishReason, ModelStreamEvent, ToolDefinition};

    struct SlowRead {
        current: Arc<AtomicUsize>,
        max: Arc<AtomicUsize>,
    }

    impl ToolExtension for SlowRead {
        fn definitions(&self) -> Vec<ToolDefinition> {
            Vec::new()
        }

        fn action_kind(&self, _call: &ToolCall) -> Option<loom_core::ActionKind> {
            Some(loom_core::ActionKind::Read)
        }

        fn execute(&self, call: &ToolCall) -> ToolResult {
            let current = self.current.fetch_add(1, AtomicOrdering::SeqCst) + 1;
            self.max.fetch_max(current, AtomicOrdering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(60));
            let label = call
                .arguments
                .get("label")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("?");
            self.current.fetch_sub(1, AtomicOrdering::SeqCst);
            ToolResult::success(call, format!("read {label}"))
        }
    }

    let root = workspace();
    let current = Arc::new(AtomicUsize::new(0));
    let max = Arc::new(AtomicUsize::new(0));
    let tools = ToolExecutor::new(&root)
        .unwrap()
        .with_extension(Arc::new(SlowRead {
            current: current.clone(),
            max: max.clone(),
        }));
    let call = |label: &str| ToolCall {
        id: loom_core::ToolCallId::new(),
        name: "slow_read".to_owned(),
        arguments: serde_json::json!({ "label": label }),
    };
    let mut first_step = (0..5)
        .map(|index| ModelStreamEvent::ToolCallDelta {
            call: call(&format!("call-{index}")),
        })
        .collect::<Vec<_>>();
    first_step.push(ModelStreamEvent::Completed {
        reason: FinishReason::ToolCall,
    });
    let provider = DeterministicProvider {
        descriptor: loom_providers::deterministic_descriptor(),
        steps: vec![
            first_step,
            vec![
                ModelStreamEvent::TextDelta {
                    text: "done".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ],
        ],
        cursor: 0,
    };
    let task = AgentTask::new("read many things", ModelId::new("gpt-6-luna")).unwrap();
    let mut runtime = AgentRuntime::new(AgentSessionId::new(), task, Box::new(provider), tools);
    runtime.set_read_pool(Arc::new(crate::pool::BoundedPool::new(2)));

    runtime.start().unwrap();
    assert_eq!(runtime.snapshot().state, AgentRunState::Completed);
    let observed = max.load(AtomicOrdering::SeqCst);
    assert!(
        observed >= 2,
        "read-only calls should overlap, observed {observed}"
    );
    assert!(
        observed <= 2,
        "read-only calls must stay within the pool limit, observed {observed}"
    );
    let outputs = runtime
        .export_state()
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::Tool)
        .map(|message| message.content.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        outputs,
        (0..5)
            .map(|index| format!("read call-{index}"))
            .collect::<Vec<_>>()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn provider_reasoning_is_stored_and_replayed_on_assistant_tool_calls() {
    use std::sync::Mutex;

    use loom_model::{FinishReason, ModelStreamEvent};

    struct ReasoningEchoProvider {
        descriptor: loom_model::ModelDescriptor,
        reasoning: String,
        cursor: usize,
        replayed: Arc<Mutex<Option<String>>>,
    }

    impl ModelProvider for ReasoningEchoProvider {
        fn descriptor(&self) -> &loom_model::ModelDescriptor {
            &self.descriptor
        }

        fn stream(
            &mut self,
            request: &ModelRequest,
            _cancel: &CancellationToken,
            sink: &mut dyn loom_model::ModelStreamSink,
        ) -> Result<()> {
            if self.cursor == 0 {
                sink.emit(ModelStreamEvent::ReasoningDelta {
                    text: self.reasoning.clone(),
                })?;
                sink.emit(ModelStreamEvent::ToolCallDelta {
                    call: ToolCall {
                        id: loom_core::ToolCallId::new(),
                        name: "read_file".to_owned(),
                        arguments: serde_json::json!({"path": "notes.txt"}),
                    },
                })?;
                sink.emit(ModelStreamEvent::Completed {
                    reason: FinishReason::ToolCall,
                })?;
            } else {
                let replayed = request
                    .messages
                    .iter()
                    .find(|message| {
                        message.role == MessageRole::Assistant && !message.tool_calls.is_empty()
                    })
                    .and_then(|message| message.reasoning_content.clone());
                *self.replayed.lock().unwrap() = replayed;
                sink.emit(ModelStreamEvent::TextDelta {
                    text: "all done".to_owned(),
                })?;
                sink.emit(ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                })?;
            }
            self.cursor = self.cursor.saturating_add(1);
            Ok(())
        }

        fn reset(&mut self) {
            self.cursor = 0;
        }
    }

    // DeepSeek returns an empty reasoning string about half the time; both
    // forms must be stored and echoed back on the tool-call turn.
    for reasoning in ["checked the workspace", ""] {
        let root = workspace();
        fs::write(root.join("notes.txt"), "some notes\n").unwrap();
        let tools = ToolExecutor::new(&root).unwrap();
        let task = AgentTask::new("read notes", ModelId::new("reasoning/demo")).unwrap();
        let replayed = Arc::new(Mutex::new(None));
        let mut runtime = AgentRuntime::new(
            AgentSessionId::new(),
            task,
            Box::new(ReasoningEchoProvider {
                descriptor: loom_model::ModelDescriptor {
                    id: ModelId::new("reasoning/demo"),
                    provider: loom_model::ProviderId::new("reasoning"),
                    display_name: "Reasoning test provider".to_owned(),
                    context_window: Some(8_192),
                    max_input_tokens: None,
                    max_output_tokens: None,
                    capabilities: loom_model::ModelCapabilities {
                        streaming: true,
                        tool_calling: true,
                        vision: false,
                        json_mode: false,
                    },
                },
                reasoning: reasoning.to_owned(),
                cursor: 0,
                replayed: replayed.clone(),
            }),
            tools,
        );

        runtime.start().unwrap();
        assert_eq!(
            *replayed.lock().unwrap(),
            Some(reasoning.to_owned()),
            "reasoning {reasoning:?} must be replayed on the assistant tool-call turn"
        );
        assert!(runtime.export_state().messages.iter().any(|message| {
            message.role == MessageRole::Assistant
                && message.reasoning_content.as_deref() == Some(reasoning)
        }));
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn thinking_mode_echoes_reasoning_on_every_assistant_turn() {
    let assistant = |reasoning: Option<&str>| {
        let mut message = ModelMessage::new(MessageRole::Assistant, "text");
        message.reasoning_content = reasoning.map(str::to_owned);
        message
    };

    let mut messages = vec![
        ModelMessage::new(MessageRole::User, "task"),
        assistant(Some("checked")),
        ModelMessage::new(MessageRole::Tool, "result"),
        assistant(None),
    ];
    echo_reasoning_on_assistant_turns(&mut messages, true);
    assert_eq!(messages[1].reasoning_content.as_deref(), Some("checked"));
    assert_eq!(
        messages[3].reasoning_content.as_deref(),
        Some(""),
        "a turn without reasoning still echoes an empty field when tools are present"
    );

    // Without tools, or before any reasoning has been seen, nothing changes.
    let mut without_tools = messages.clone();
    without_tools[3].reasoning_content = None;
    echo_reasoning_on_assistant_turns(&mut without_tools, false);
    assert_eq!(without_tools[3].reasoning_content, None);

    let mut without_reasoning = vec![assistant(None)];
    echo_reasoning_on_assistant_turns(&mut without_reasoning, true);
    assert_eq!(without_reasoning[0].reasoning_content, None);
}

#[test]
fn a_running_tool_is_published_as_executing_before_it_completes() {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
    };
    use std::time::{Duration, Instant};

    use loom_model::{FinishReason, ModelStreamEvent, ToolDefinition};

    struct BlockingRead {
        entered: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }

    impl ToolExtension for BlockingRead {
        fn definitions(&self) -> Vec<ToolDefinition> {
            Vec::new()
        }

        fn action_kind(&self, _call: &ToolCall) -> Option<loom_core::ActionKind> {
            Some(loom_core::ActionKind::Read)
        }

        fn execute(&self, call: &ToolCall) -> ToolResult {
            if call.name == "blocking_read" {
                self.entered.store(true, AtomicOrdering::SeqCst);
                while !self.release.load(AtomicOrdering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            ToolResult::success(call, format!("ran {}", call.name))
        }
    }

    let root = workspace();
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let tools = ToolExecutor::new(&root)
        .unwrap()
        .with_extension(Arc::new(BlockingRead {
            entered: entered.clone(),
            release: release.clone(),
        }));
    let call = |name: &str| ToolCall {
        id: loom_core::ToolCallId::new(),
        name: name.to_owned(),
        arguments: serde_json::json!({}),
    };
    let blocking = call("blocking_read");
    // The first step settles a tool result, so the next model turn would
    // otherwise leave the run in the evaluating state while tools execute.
    let provider = DeterministicProvider {
        descriptor: loom_providers::deterministic_descriptor(),
        steps: vec![
            vec![
                ModelStreamEvent::ToolCallDelta {
                    call: call("fast_read"),
                },
                ModelStreamEvent::Completed {
                    reason: FinishReason::ToolCall,
                },
            ],
            vec![
                ModelStreamEvent::ToolCallDelta {
                    call: blocking.clone(),
                },
                ModelStreamEvent::Completed {
                    reason: FinishReason::ToolCall,
                },
            ],
            vec![
                ModelStreamEvent::TextDelta {
                    text: "done".to_owned(),
                },
                ModelStreamEvent::Completed {
                    reason: loom_model::FinishReason::Stop,
                },
            ],
        ],
        cursor: 0,
    };
    let task = AgentTask::new("run a blocking tool", ModelId::new("gpt-6-luna")).unwrap();
    let mut runtime = AgentRuntime::new(AgentSessionId::new(), task, Box::new(provider), tools);

    let published: Arc<Mutex<Vec<AgentEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let collected = published.clone();
    runtime.set_event_observer(Arc::new(move |event: &AgentEvent| {
        collected.lock().unwrap().push(event.clone());
    }));

    let worker = std::thread::spawn(move || runtime.start());

    let deadline = Instant::now() + Duration::from_secs(5);
    while !entered.load(AtomicOrdering::SeqCst) {
        assert!(Instant::now() < deadline, "the blocking tool never started");
        std::thread::sleep(Duration::from_millis(5));
    }

    let events = published.lock().unwrap().clone();
    assert!(
        events.iter().any(|event| matches!(
            event,
            AgentEvent::ToolCallStarted { call, .. } if call.id == blocking.id
        )),
        "a running tool must be published as started before it completes"
    );
    assert!(
        !events.iter().any(|event| matches!(
            event,
            AgentEvent::ToolCallCompleted { result, .. } if result.tool_call_id == blocking.id
        )),
        "the tool must not be reported complete while it is still running"
    );
    assert_eq!(
        events.iter().rev().find_map(|event| match event {
            AgentEvent::RunStateChanged { state, .. } => Some(*state),
            _ => None,
        }),
        Some(AgentRunState::Executing),
        "the run must report executing while a tool is running"
    );

    release.store(true, AtomicOrdering::SeqCst);
    worker.join().unwrap().unwrap();
    fs::remove_dir_all(root).unwrap();
}

/// Replacing the provider changes only the credential the next request uses: the
/// model, the pricing, and the provider cursor stay as they were, and a
/// provider for another model is refused.
#[test]
fn replacing_the_provider_keeps_the_run_model_pricing_and_cursor() {
    let root = workspace();
    let task = AgentTask::new("call a model", ModelId::new("deterministic/demo")).unwrap();
    let mut runtime = AgentRuntime::new(
        AgentSessionId::new(),
        task,
        Box::new(DeterministicProvider::demo()),
        ToolExecutor::new(&root).unwrap(),
    );
    runtime.provider_cursor = 2;
    runtime.options.input_cost_micros_per_1k = 7;
    runtime.options.output_cost_micros_per_1k = 11;
    let model = runtime.snapshot().model.clone();

    let mut foreign = loom_providers::deterministic_descriptor();
    foreign.id = ModelId::new("deterministic/other");
    let error = runtime
        .replace_provider(Box::new(
            loom_providers::OpenAiCompatibleProvider::with_descriptor(
                "http://unused",
                "unused key",
                foreign,
            ),
        ))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidRequest);
    assert_eq!(runtime.provider().unwrap().descriptor().id, model);

    let published: Arc<Mutex<Vec<AgentEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let collected = published.clone();
    runtime.set_event_observer(Arc::new(move |event: &AgentEvent| {
        collected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(event.clone());
    }));

    runtime
        .replace_provider(Box::new(DeterministicProvider::demo()))
        .unwrap();
    assert_eq!(runtime.provider().unwrap().descriptor().id, model);
    assert_eq!(runtime.snapshot().model, model);
    assert_eq!(runtime.provider_cursor, 2);
    assert_eq!(runtime.options.input_cost_micros_per_1k, 7);
    assert_eq!(runtime.options.output_cost_micros_per_1k, 11);
    assert!(published.lock().unwrap().is_empty());
    fs::remove_dir_all(root).unwrap();
}

/// A harness names its conversation before its reply exists; the reply still
/// records it, so a provider built after a restart can resume it.
#[test]
fn the_step_reply_records_the_conversation_its_harness_named() {
    let root = workspace();
    let tools = ToolExecutor::new(&root).unwrap();
    let provider = DeterministicProvider {
        descriptor: loom_providers::deterministic_descriptor(),
        steps: vec![vec![
            ModelStreamEvent::ProviderSession {
                id: "claude-code:s-1".to_owned(),
            },
            ModelStreamEvent::TextDelta {
                text: "hello".to_owned(),
            },
            ModelStreamEvent::Completed {
                reason: loom_model::FinishReason::Stop,
            },
        ]],
        cursor: 0,
    };
    let task = AgentTask::new("greet", ModelId::new("deterministic/demo")).unwrap();
    let mut runtime = AgentRuntime::new(AgentSessionId::new(), task, Box::new(provider), tools);

    runtime.start().unwrap();

    let messages = runtime.messages();
    let reply = messages
        .iter()
        .rfind(|message| message.role == MessageRole::Assistant)
        .unwrap();
    assert_eq!(reply.content, "hello");
    assert_eq!(reply.provider_session.as_deref(), Some("claude-code:s-1"));
    // Only the reply carries it: the task message is not the harness's.
    assert!(
        messages
            .iter()
            .filter(|message| message.role != MessageRole::Assistant)
            .all(|message| message.provider_session.is_none())
    );
    fs::remove_dir_all(root).unwrap();
}
