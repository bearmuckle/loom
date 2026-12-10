//! Embedded in-process backend tests, split by domain.
//!
//! Shared setup lives in [`support`]; each domain module is a thin set of
//! tests over that fixture.

use std::{
    collections::VecDeque,
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

use loom_context::ContextAssemblyOptions;
use loom_core::{
    AgentSessionId, Capability, CapabilitySet, EventSequence, PolicyDecision, ProtocolVersion,
    ToolCallId, WorkspaceId,
};
use loom_process::{TaskEvent, TaskKind, TaskSpec, TaskStatus, TerminalEvent};
use loom_protocol::{
    AgentActivityStatus, AgentInteractionStatus, ApprovalDecision, ClientRequest, ContextRequest,
    ControlRequest, ControlResponse, EventsRequest, EventsResponse, FilesystemRequest,
    FilesystemResponse, ProjectRequest, ProjectResponse, ProviderRequest, ProviderResponse,
    RepositoryRequest, RepositoryResponse, RequestEnvelope, RunRequest, RunResponse, ServerEvent,
    ServerResponse, SessionRequest, SessionResponse, TaskRequest, TaskResponse, TerminalRequest,
    TerminalResponse, UsageRequest, UsageResponse, WorkerNodeConfig, WorkspaceConfig,
    WorkspaceRequest, WorkspaceResponse,
};
use loom_providers::CredentialStore;
use loom_sessionfs::{WorkspaceControl, WorkspaceEdit};

use super::*;
#[allow(unused_imports)]
use support::*;

mod access;
mod activity_content;
mod claude_code;
mod collaboration;
mod event_pages;
mod feed;
mod filesystem;
mod goal;
mod idempotency;
mod identity;
mod project_child;
mod project_child_models;
mod project_child_reliability;
mod project_integration;
mod project_manager;
mod project_migration;
mod project_misc;
mod project_sub_project;
mod project_workspace;
mod providers;
mod read_only_commands;
mod resources;
mod retention;
mod runs;
mod session;
mod session_deletion;
mod session_restore;
mod session_workspace;
mod shutdown;
mod support;
mod title;
mod util;
