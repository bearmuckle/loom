use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::{BufReader, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use loom_core::{ErrorCode, EventSequence, LoomError, Result, TaskId, TerminalId, Timestamp};
pub use loom_core::{
    TaskArtifact, TaskEvent, TaskEventRecord, TaskEvidenceLink, TaskKind, TaskSnapshot, TaskSpec,
    TaskStatus, TerminalEvent, TerminalEventRecord, TerminalSnapshot, TerminalStatus,
    TerminalStream,
};
use portable_pty::{
    Child as PtyChild, ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system,
};

const DEFAULT_EVENT_LIMIT: usize = 1024;
const DEFAULT_TASK_OUTPUT_LIMIT: usize = 64 * 1024;
const MAX_OUTPUT_CHUNK: usize = 8 * 1024;
const TASK_READER_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug)]
struct TerminalState {
    snapshot: TerminalSnapshot,
    events: VecDeque<TerminalEventRecord>,
    next_sequence: EventSequence,
}

struct TerminalHandle {
    state: Mutex<TerminalState>,
    child: Mutex<Option<Box<dyn PtyChild + Send + Sync>>>,
    killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
    stdin: Mutex<Option<Box<dyn Write + Send>>>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    cancel_requested: AtomicBool,
}

const MAX_RETAINED_EXITED_TERMINALS: usize = 32;
const MAX_RETAINED_FINISHED_TASKS: usize = 64;

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGKILL: i32 = 9;
    if let Ok(pgid) = i32::try_from(pid)
        && pgid > 0
    {
        // SAFETY: POSIX `kill(2)` targeting the negative process group id
        // created via `CommandExt::process_group(0)` for this child.
        unsafe {
            let _ = kill(-pgid, SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn kill_process_group(_pid: u32) {}

impl std::fmt::Debug for TerminalHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TerminalHandle")
            .field("state", &self.state)
            .field("cancel_requested", &self.cancel_requested)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub struct TerminalManager {
    sessions: Arc<Mutex<BTreeMap<TerminalId, Arc<TerminalHandle>>>>,
    event_limit: usize,
}

impl Default for TerminalManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalManager {
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(BTreeMap::new())),
            event_limit: DEFAULT_EVENT_LIMIT,
        }
    }

    pub fn open(
        &self,
        command: impl Into<String>,
        args: Vec<String>,
        cwd: impl Into<PathBuf>,
    ) -> Result<TerminalSnapshot> {
        self.open_with_env(command, args, cwd, &[])
    }

    /// Opens a terminal with extra environment variables, used to point build
    /// output at the session's Loom-owned cache.
    pub fn open_with_env(
        &self,
        command: impl Into<String>,
        args: Vec<String>,
        cwd: impl Into<PathBuf>,
        env: &[(String, String)],
    ) -> Result<TerminalSnapshot> {
        let command = command.into();
        if command.trim().is_empty() {
            return Err(LoomError::invalid_request(
                "terminal command must not be empty",
            ));
        }
        let cwd = cwd.into();
        if !cwd.is_dir() {
            return Err(LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("terminal cwd '{}' is not a directory", cwd.display()),
                false,
            ));
        }
        let pty = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::ToolExecution,
                    format!("could not allocate terminal: {error}"),
                    false,
                )
            })?;
        let mut builder = CommandBuilder::new(&command);
        builder.args(&args);
        builder.cwd(&cwd);
        // A terminal without the system directories on `PATH` cannot tell an
        // installed program from a missing one.
        if let Some(path) = loom_core::child_path() {
            builder.env("PATH", path);
        }
        for (key, value) in env {
            builder.env(key, value);
        }
        let child = pty.slave.spawn_command(builder).map_err(|error| {
            LoomError::new(
                ErrorCode::ToolExecution,
                format!("could not start terminal '{command}': {error}"),
                false,
            )
        })?;
        let killer = child.clone_killer();
        let stdout = pty.master.try_clone_reader().map_err(|error| {
            LoomError::new(
                ErrorCode::Internal,
                format!("terminal output reader was not available: {error}"),
                false,
            )
        })?;
        let stdin = pty.master.take_writer().map_err(|error| {
            LoomError::new(
                ErrorCode::Internal,
                format!("terminal input writer was not available: {error}"),
                false,
            )
        })?;
        let id = TerminalId::new();
        let now = Timestamp::now();
        let snapshot = TerminalSnapshot {
            id,
            command,
            args,
            cwd: cwd.display().to_string(),
            status: TerminalStatus::Starting,
            started_at: now,
            updated_at: now,
            exited_at: None,
            exit_code: None,
            rows: 24,
            columns: 80,
        };
        let handle = Arc::new(TerminalHandle {
            state: Mutex::new(TerminalState {
                snapshot: snapshot.clone(),
                events: VecDeque::new(),
                next_sequence: EventSequence::default(),
            }),
            child: Mutex::new(Some(child)),
            killer: Mutex::new(Some(killer)),
            stdin: Mutex::new(Some(stdin)),
            master: Mutex::new(Some(pty.master)),
            cancel_requested: AtomicBool::new(false),
        });
        {
            let mut sessions = self
                .sessions
                .lock()
                .map_err(|_| internal_lock_error("terminal manager"))?;
            sessions.insert(id, Arc::clone(&handle));
            evict_exited_terminals(&mut sessions);
        }
        append_terminal_event(
            &handle,
            self.event_limit,
            TerminalEvent::StateChanged {
                status: TerminalStatus::Running,
            },
            |snapshot| snapshot.status = TerminalStatus::Running,
        )?;

        spawn_reader(
            Arc::clone(&handle),
            self.event_limit,
            stdout,
            TerminalStream::Stdout,
        );
        let event_limit = self.event_limit;
        thread::spawn({
            let handle = Arc::clone(&handle);
            move || wait_for_terminal(handle, event_limit)
        });
        snapshot_after(&handle)
    }

    pub fn get(&self, id: TerminalId) -> Result<TerminalSnapshot> {
        let handle = self.handle(id)?;
        snapshot_after(&handle)
    }

    pub fn write_input(&self, id: TerminalId, input: &str) -> Result<()> {
        let handle = self.handle(id)?;
        let mut stdin = handle
            .stdin
            .lock()
            .map_err(|_| internal_lock_error("terminal stdin"))?;
        let stdin = stdin.as_mut().ok_or_else(|| {
            LoomError::new(
                ErrorCode::InvalidState,
                "terminal input is no longer available",
                false,
            )
        })?;
        stdin.write_all(input.as_bytes()).map_err(|error| {
            LoomError::new(
                ErrorCode::ToolExecution,
                format!("could not write terminal input: {error}"),
                false,
            )
        })?;
        stdin.flush().map_err(|error| {
            LoomError::new(
                ErrorCode::ToolExecution,
                format!("could not flush terminal input: {error}"),
                false,
            )
        })
    }

    pub fn resize(&self, id: TerminalId, rows: u16, columns: u16) -> Result<TerminalSnapshot> {
        if rows == 0 || columns == 0 {
            return Err(LoomError::invalid_request(
                "terminal rows and columns must be greater than zero",
            ));
        }
        let handle = self.handle(id)?;
        let mut master = handle
            .master
            .lock()
            .map_err(|_| internal_lock_error("terminal master"))?;
        let Some(master) = master.as_mut() else {
            return Err(LoomError::new(
                ErrorCode::InvalidState,
                "terminal has already exited",
                false,
            ));
        };
        master
            .resize(PtySize {
                rows,
                cols: columns,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::ToolExecution,
                    format!("could not resize terminal: {error}"),
                    false,
                )
            })?;
        append_terminal_event(
            &handle,
            self.event_limit,
            TerminalEvent::Resized { rows, columns },
            |snapshot| {
                snapshot.rows = rows;
                snapshot.columns = columns;
            },
        )?;
        snapshot_after(&handle)
    }

    pub fn cancel(&self, id: TerminalId) -> Result<TerminalSnapshot> {
        let handle = self.handle(id)?;
        let snapshot = snapshot_after(&handle)?;
        if matches!(
            snapshot.status,
            TerminalStatus::Exited | TerminalStatus::Cancelled | TerminalStatus::Failed
        ) {
            return Err(LoomError::new(
                ErrorCode::InvalidState,
                "terminal has already exited",
                false,
            ));
        }
        handle.cancel_requested.store(true, Ordering::SeqCst);
        let mut killer = handle
            .killer
            .lock()
            .map_err(|_| internal_lock_error("terminal killer"))?;
        if let Some(killer) = killer.as_mut() {
            killer.kill().map_err(|error| {
                LoomError::new(
                    ErrorCode::ToolExecution,
                    format!("could not cancel terminal: {error}"),
                    false,
                )
            })?;
        }
        snapshot_after(&handle)
    }

    pub fn events_since(
        &self,
        id: TerminalId,
        after: Option<EventSequence>,
    ) -> Result<Vec<TerminalEventRecord>> {
        let handle = self.handle(id)?;
        Ok(handle
            .state
            .lock()
            .map_err(|_| internal_lock_error("terminal state"))?
            .events
            .iter()
            .filter(|event| after.is_none_or(|sequence| event.sequence > sequence))
            .cloned()
            .collect())
    }

    /// Cancels and drops a specific terminal session (for example when its
    /// owning agent session is deleted).
    pub fn remove(&self, id: TerminalId) {
        let removed = self
            .sessions
            .lock()
            .ok()
            .and_then(|mut sessions| sessions.remove(&id));
        if let Some(handle) = removed {
            terminate_terminal_handle(&handle);
        }
    }

    /// Cancels all active terminals and releases all PTY file descriptors and
    /// buffers on worker shutdown.
    pub fn shutdown(&self) {
        let handles = self
            .sessions
            .lock()
            .ok()
            .map(|mut sessions| {
                let all = sessions.values().cloned().collect::<Vec<_>>();
                sessions.clear();
                all
            })
            .unwrap_or_default();
        for handle in handles {
            terminate_terminal_handle(&handle);
        }
    }

    fn handle(&self, id: TerminalId) -> Result<Arc<TerminalHandle>> {
        self.sessions
            .lock()
            .map_err(|_| internal_lock_error("terminal manager"))?
            .get(&id)
            .cloned()
            .ok_or_else(|| LoomError::not_found("terminal", id))
    }
}

fn spawn_reader<R: Read + Send + 'static>(
    handle: Arc<TerminalHandle>,
    event_limit: usize,
    reader: R,
    stream: TerminalStream,
) {
    thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut buffer = vec![0_u8; MAX_OUTPUT_CHUNK];
        loop {
            let read = match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) => {
                    let _ = append_terminal_event(
                        &handle,
                        event_limit,
                        TerminalEvent::Output {
                            stream,
                            chunk: format!("[terminal output error: {error}]"),
                        },
                        |_| {},
                    );
                    break;
                }
            };
            let chunk = String::from_utf8_lossy(&buffer[..read]).into_owned();
            let _ = append_terminal_event(
                &handle,
                event_limit,
                TerminalEvent::Output { stream, chunk },
                |_| {},
            );
        }
    });
}

fn release_terminal_resources(handle: &TerminalHandle) {
    if let Ok(mut stdin) = handle.stdin.lock() {
        *stdin = None;
    }
    if let Ok(mut killer) = handle.killer.lock() {
        *killer = None;
    }
    if let Ok(mut child) = handle.child.lock() {
        *child = None;
    }
    if let Ok(mut master) = handle.master.lock() {
        *master = None;
    }
}

fn terminate_terminal_handle(handle: &TerminalHandle) {
    handle.cancel_requested.store(true, Ordering::SeqCst);
    if let Ok(mut killer) = handle.killer.lock()
        && let Some(killer) = killer.as_mut()
    {
        let _ = killer.kill();
    }
    release_terminal_resources(handle);
}

fn evict_exited_terminals(sessions: &mut BTreeMap<TerminalId, Arc<TerminalHandle>>) {
    let mut exited = sessions
        .iter()
        .filter_map(|(id, handle)| {
            let state = handle.state.lock().ok()?;
            matches!(
                state.snapshot.status,
                TerminalStatus::Exited | TerminalStatus::Cancelled | TerminalStatus::Failed
            )
            .then_some((
                *id,
                state
                    .snapshot
                    .exited_at
                    .unwrap_or(state.snapshot.updated_at),
            ))
        })
        .collect::<Vec<_>>();
    if exited.len() <= MAX_RETAINED_EXITED_TERMINALS {
        return;
    }
    exited.sort_by_key(|(_, exited_at)| *exited_at);
    let drop_count = exited.len() - MAX_RETAINED_EXITED_TERMINALS;
    for (id, _) in exited.into_iter().take(drop_count) {
        sessions.remove(&id);
    }
}

fn wait_for_terminal(handle: Arc<TerminalHandle>, event_limit: usize) {
    let status = match handle.child.lock() {
        Ok(mut child) => child.as_mut().and_then(|child| child.wait().ok()),
        Err(_) => None,
    };
    // Release PTY master FD, stdin writer, and child handles immediately upon
    // process exit so `/dev/ptmx` FDs do not leak for the lifetime of the
    // worker.
    release_terminal_resources(&handle);
    let cancelled = handle.cancel_requested.load(Ordering::SeqCst);
    let exit_code = status
        .as_ref()
        .map(|status| status.exit_code().min(i32::MAX as u32) as i32);
    let terminal_status = if cancelled {
        TerminalStatus::Cancelled
    } else if status.is_some_and(|status| status.success()) {
        TerminalStatus::Exited
    } else {
        TerminalStatus::Failed
    };
    let _ = append_terminal_event(
        &handle,
        event_limit,
        TerminalEvent::Exited {
            status: terminal_status,
            exit_code,
        },
        |snapshot| {
            snapshot.status = terminal_status;
            snapshot.exit_code = exit_code;
            snapshot.exited_at = Some(Timestamp::now());
        },
    );
}

fn append_terminal_event(
    handle: &TerminalHandle,
    event_limit: usize,
    event: TerminalEvent,
    update: impl FnOnce(&mut TerminalSnapshot),
) -> Result<()> {
    let mut state = handle
        .state
        .lock()
        .map_err(|_| internal_lock_error("terminal state"))?;
    update(&mut state.snapshot);
    state.snapshot.updated_at = Timestamp::now();
    state.next_sequence = state.next_sequence.next();
    let record = TerminalEventRecord {
        sequence: state.next_sequence,
        terminal_id: state.snapshot.id,
        event,
    };
    state.events.push_back(record);
    while state.events.len() > event_limit {
        state.events.pop_front();
    }
    Ok(())
}

fn snapshot_after(handle: &TerminalHandle) -> Result<TerminalSnapshot> {
    Ok(handle
        .state
        .lock()
        .map_err(|_| internal_lock_error("terminal state"))?
        .snapshot
        .clone())
}

#[derive(Debug)]
struct TaskState {
    snapshot: TaskSnapshot,
    events: VecDeque<TaskEventRecord>,
    next_sequence: EventSequence,
    output_limit: usize,
}

#[derive(Debug)]
struct TaskHandle {
    id: TaskId,
    state: Mutex<TaskState>,
    child: Mutex<Option<Child>>,
    readers: Mutex<Vec<thread::JoinHandle<()>>>,
    cancel_requested: AtomicBool,
    artifact_paths: Vec<String>,
    root: PathBuf,
    allowed_roots: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct TaskSupervisor {
    root: PathBuf,
    allowed_roots: Arc<Mutex<Vec<PathBuf>>>,
    tasks: Arc<Mutex<BTreeMap<TaskId, Arc<TaskHandle>>>>,
    event_limit: usize,
}

impl TaskSupervisor {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        if !root.is_dir() {
            return Err(LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("task root '{}' is not a directory", root.display()),
                false,
            ));
        }
        Ok(Self {
            root: fs::canonicalize(root).map_err(|error| {
                LoomError::new(
                    ErrorCode::WorkspaceAccessDenied,
                    format!("could not resolve task root: {error}"),
                    false,
                )
            })?,
            tasks: Arc::new(Mutex::new(BTreeMap::new())),
            allowed_roots: Arc::new(Mutex::new(Vec::new())),
            event_limit: DEFAULT_EVENT_LIMIT,
        })
    }

    pub fn set_allowed_roots(&self, roots: Vec<PathBuf>) -> Result<()> {
        *self
            .allowed_roots
            .lock()
            .map_err(|_| internal_lock_error("task allowed roots"))? = roots;
        Ok(())
    }

    pub fn start(&self, spec: TaskSpec) -> Result<TaskSnapshot> {
        if spec.command.trim().is_empty() {
            return Err(LoomError::invalid_request("task command must not be empty"));
        }
        let cwd = self.resolve_relative(spec.cwd.as_deref().unwrap_or("."))?;
        for artifact_path in &spec.artifact_paths {
            validate_relative_path(artifact_path)?;
        }
        let id = TaskId::new();
        let now = Timestamp::now();
        let output_limit = spec
            .output_limit_bytes
            .unwrap_or(DEFAULT_TASK_OUTPUT_LIMIT)
            .max(1);
        let snapshot = TaskSnapshot {
            id,
            kind: spec.kind,
            label: if spec.label.trim().is_empty() {
                spec.command.clone()
            } else {
                spec.label.clone()
            },
            command: spec.command.clone(),
            args: spec.args.clone(),
            cwd: cwd.display().to_string(),
            status: TaskStatus::Queued,
            started_at: now,
            updated_at: now,
            completed_at: None,
            exit_code: None,
            output: String::new(),
            output_truncated: false,
            artifacts: Vec::new(),
            evidence: Vec::new(),
        };
        let mut command = Command::new(&spec.command);
        command
            .args(&spec.args)
            .current_dir(&cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null());
        // A task must not inherit a `PATH` that hides installed programs.
        if let Some(path) = loom_core::child_path() {
            command.env("PATH", path);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        loom_core::prefer_child_oom_kill(&mut command, loom_core::CHILD_TOOL_OOM_SCORE_ADJ);
        let mut child = command.spawn().map_err(|error| {
            LoomError::new(
                ErrorCode::ToolExecution,
                format!("could not start task '{}': {error}", spec.command),
                false,
            )
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            LoomError::new(
                ErrorCode::Internal,
                "task stdout pipe was not available",
                false,
            )
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            LoomError::new(
                ErrorCode::Internal,
                "task stderr pipe was not available",
                false,
            )
        })?;
        let handle = Arc::new(TaskHandle {
            id,
            state: Mutex::new(TaskState {
                snapshot: snapshot.clone(),
                events: VecDeque::new(),
                next_sequence: EventSequence::default(),
                output_limit,
            }),
            child: Mutex::new(Some(child)),
            readers: Mutex::new(Vec::new()),
            cancel_requested: AtomicBool::new(false),
            artifact_paths: spec.artifact_paths,
            root: self.root.clone(),
            allowed_roots: self
                .allowed_roots
                .lock()
                .map_err(|_| internal_lock_error("task allowed roots"))?
                .clone(),
        });
        {
            let mut tasks = self
                .tasks
                .lock()
                .map_err(|_| internal_lock_error("task supervisor"))?;
            tasks.insert(id, Arc::clone(&handle));
            evict_finished_tasks(&mut tasks);
        }
        append_task_event(
            &handle,
            self.event_limit,
            TaskEvent::StateChanged {
                status: TaskStatus::Running,
            },
            |snapshot| snapshot.status = TaskStatus::Running,
        )?;
        let readers = vec![
            spawn_task_reader(Arc::clone(&handle), self.event_limit, stdout),
            spawn_task_reader(Arc::clone(&handle), self.event_limit, stderr),
        ];
        *handle
            .readers
            .lock()
            .map_err(|_| internal_lock_error("task readers"))? = readers;
        let event_limit = self.event_limit;
        thread::spawn({
            let handle = Arc::clone(&handle);
            move || wait_for_task(handle, event_limit)
        });
        snapshot_after_task(&handle)
    }

    pub fn get(&self, id: TaskId) -> Result<TaskSnapshot> {
        let handle = self.handle(id)?;
        snapshot_after_task(&handle)
    }

    pub fn list(&self) -> Result<Vec<TaskSnapshot>> {
        let handles = self
            .tasks
            .lock()
            .map_err(|_| internal_lock_error("task supervisor"))?
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut snapshots = handles
            .iter()
            .map(|handle| snapshot_after_task(handle))
            .collect::<Result<Vec<_>>>()?;
        snapshots.sort_by_key(|snapshot| std::cmp::Reverse(snapshot.updated_at));
        Ok(snapshots)
    }

    pub fn cancel(&self, id: TaskId) -> Result<TaskSnapshot> {
        let handle = self.handle(id)?;
        let snapshot = snapshot_after_task(&handle)?;
        if matches!(
            snapshot.status,
            TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
        ) {
            return Err(LoomError::new(
                ErrorCode::InvalidState,
                "task has already finished",
                false,
            ));
        }
        handle.cancel_requested.store(true, Ordering::SeqCst);
        let mut child = handle
            .child
            .lock()
            .map_err(|_| internal_lock_error("task child"))?;
        if let Some(child) = child.as_mut() {
            kill_process_group(child.id());
            let _ = child.kill();
        }
        snapshot_after_task(&handle)
    }

    /// Cancels all running tasks (including their process groups) and clears
    /// retained handles on session deletion or worker shutdown.
    pub fn shutdown(&self) {
        let handles = self
            .tasks
            .lock()
            .ok()
            .map(|mut tasks| {
                let all = tasks.values().cloned().collect::<Vec<_>>();
                tasks.clear();
                all
            })
            .unwrap_or_default();
        for handle in handles {
            handle.cancel_requested.store(true, Ordering::SeqCst);
            if let Ok(mut child) = handle.child.lock()
                && let Some(child) = child.as_mut()
            {
                kill_process_group(child.id());
                let _ = child.kill();
            }
        }
    }

    pub fn events_since(
        &self,
        id: TaskId,
        after: Option<EventSequence>,
    ) -> Result<Vec<TaskEventRecord>> {
        let handle = self.handle(id)?;
        Ok(handle
            .state
            .lock()
            .map_err(|_| internal_lock_error("task state"))?
            .events
            .iter()
            .filter(|event| after.is_none_or(|sequence| event.sequence > sequence))
            .cloned()
            .collect())
    }

    fn handle(&self, id: TaskId) -> Result<Arc<TaskHandle>> {
        self.tasks
            .lock()
            .map_err(|_| internal_lock_error("task supervisor"))?
            .get(&id)
            .cloned()
            .ok_or_else(|| LoomError::not_found("task", id))
    }

    fn resolve_relative(&self, relative: &str) -> Result<PathBuf> {
        validate_relative_path(relative)?;
        let path = Path::new(relative);
        let resolved = fs::canonicalize(self.root.join(path)).map_err(|error| {
            LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("could not resolve task path '{relative}': {error}"),
                false,
            )
        })?;
        let allowed_roots = self
            .allowed_roots
            .lock()
            .map_err(|_| internal_lock_error("task allowed roots"))?;
        if !resolved.starts_with(&self.root)
            && !allowed_roots.iter().any(|root| resolved.starts_with(root))
        {
            return Err(LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("task path '{relative}' must stay inside the workspace root"),
                false,
            ));
        }

        Ok(resolved)
    }
}

fn evict_finished_tasks(tasks: &mut BTreeMap<TaskId, Arc<TaskHandle>>) {
    let mut finished = tasks
        .iter()
        .filter_map(|(id, handle)| {
            let state = handle.state.lock().ok()?;
            matches!(
                state.snapshot.status,
                TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
            )
            .then_some((*id, state.snapshot.updated_at))
        })
        .collect::<Vec<_>>();
    if finished.len() <= MAX_RETAINED_FINISHED_TASKS {
        return;
    }
    finished.sort_by_key(|(_, updated_at)| *updated_at);
    let drop_count = finished.len() - MAX_RETAINED_FINISHED_TASKS;
    for (id, _) in finished.into_iter().take(drop_count) {
        tasks.remove(&id);
    }
}

fn validate_relative_path(relative: &str) -> Result<()> {
    let path = Path::new(relative);
    if path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::Prefix(_)))
    {
        return Err(LoomError::new(
            ErrorCode::WorkspaceAccessDenied,
            format!("task path '{relative}' must stay inside the workspace root"),
            false,
        ));
    }
    Ok(())
}

fn spawn_task_reader<R: Read + Send + 'static>(
    handle: Arc<TaskHandle>,
    event_limit: usize,
    reader: R,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut buffer = vec![0_u8; MAX_OUTPUT_CHUNK];
        loop {
            let read = match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) => {
                    let _ = append_task_output(
                        &handle,
                        event_limit,
                        format!("[task output error: {error}]"),
                    );
                    break;
                }
            };
            let chunk = String::from_utf8_lossy(&buffer[..read]).into_owned();
            let _ = append_task_output(&handle, event_limit, chunk);
        }
    })
}

/// Waits for the stdout and stderr readers to reach EOF so the terminal
/// snapshot contains all output. The wait is bounded because a task whose
/// descendants keep the pipe write ends open never reaches EOF; in that case
/// the readers are left running and their late appends still update the
/// snapshot. No `state` or `child` lock is held while waiting.
fn await_task_readers(handle: &TaskHandle) {
    let readers = match handle.readers.lock() {
        Ok(mut readers) => std::mem::take(&mut *readers),
        Err(_) => return,
    };
    let deadline = Instant::now() + TASK_READER_DRAIN_TIMEOUT;
    loop {
        if readers.iter().all(thread::JoinHandle::is_finished) {
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    for reader in readers {
        if reader.is_finished() {
            let _ = reader.join();
        }
    }
}

fn append_task_output(handle: &TaskHandle, event_limit: usize, chunk: String) -> Result<()> {
    let mut state = handle
        .state
        .lock()
        .map_err(|_| internal_lock_error("task state"))?;
    let remaining = state
        .output_limit
        .saturating_sub(state.snapshot.output.len());
    if remaining == 0 {
        state.snapshot.output_truncated = true;
        return Ok(());
    }
    let output = if chunk.len() > remaining {
        state.snapshot.output_truncated = true;
        let mut cutoff = remaining;
        while cutoff > 0 && !chunk.is_char_boundary(cutoff) {
            cutoff -= 1;
        }
        chunk[..cutoff].to_owned()
    } else {
        chunk
    };
    state.snapshot.output.push_str(&output);
    state.snapshot.updated_at = Timestamp::now();
    state.next_sequence = state.next_sequence.next();
    let sequence = state.next_sequence;
    let task_id = state.snapshot.id;
    state.events.push_back(TaskEventRecord {
        sequence,
        task_id,
        event: TaskEvent::OutputChunk { chunk: output },
    });
    while state.events.len() > event_limit {
        state.events.pop_front();
    }
    Ok(())
}

fn wait_for_task(handle: Arc<TaskHandle>, event_limit: usize) {
    let status = loop {
        let mut child = match handle.child.lock() {
            Ok(child) => child,
            Err(_) => return,
        };
        let result = child.as_mut().map(Child::try_wait);
        drop(child);
        match result {
            Some(Ok(Some(status))) => break Some(status),
            Some(Ok(None)) => {}
            Some(Err(_)) | None => break None,
        }
        thread::sleep(Duration::from_millis(10));
    };
    await_task_readers(&handle);
    let cancelled = handle.cancel_requested.load(Ordering::SeqCst);
    let exit_code = status.and_then(|status| status.code());
    let task_status = if cancelled {
        TaskStatus::Cancelled
    } else if status.is_some_and(|status| status.success()) {
        TaskStatus::Completed
    } else {
        TaskStatus::Failed
    };
    let artifacts = handle
        .artifact_paths
        .iter()
        .map(|path| {
            let resolved = handle.root.join(path);
            let metadata = fs::canonicalize(&resolved)
                .ok()
                .filter(|resolved| {
                    resolved.starts_with(&handle.root)
                        || handle
                            .allowed_roots
                            .iter()
                            .any(|root| resolved.starts_with(root))
                })
                .and_then(|resolved| fs::metadata(resolved).ok());
            TaskArtifact {
                path: path.clone(),
                exists: metadata.is_some(),
                size: metadata.map_or(0, |metadata| metadata.len()),
            }
        })
        .collect::<Vec<_>>();
    let evidence = artifacts
        .iter()
        .map(|artifact| TaskEvidenceLink {
            label: format!("{} evidence", artifact.path),
            uri: format!("loom://task/{}/artifact/{}", handle.id, artifact.path),
            artifact_path: artifact.path.clone(),
            exists: artifact.exists,
        })
        .collect::<Vec<_>>();
    let _ = append_task_event(
        &handle,
        event_limit,
        TaskEvent::Completed {
            status: task_status,
            exit_code,
            artifacts: artifacts.clone(),
        },
        |snapshot| {
            snapshot.status = task_status;
            snapshot.exit_code = exit_code;
            snapshot.completed_at = Some(Timestamp::now());
            snapshot.artifacts = artifacts;
            snapshot.evidence = evidence;
        },
    );
}

fn append_task_event(
    handle: &TaskHandle,
    event_limit: usize,
    event: TaskEvent,
    update: impl FnOnce(&mut TaskSnapshot),
) -> Result<()> {
    let mut state = handle
        .state
        .lock()
        .map_err(|_| internal_lock_error("task state"))?;
    update(&mut state.snapshot);
    state.snapshot.updated_at = Timestamp::now();
    state.next_sequence = state.next_sequence.next();
    let sequence = state.next_sequence;
    let task_id = state.snapshot.id;
    state.events.push_back(TaskEventRecord {
        sequence,
        task_id,
        event,
    });
    while state.events.len() > event_limit {
        state.events.pop_front();
    }
    Ok(())
}

fn snapshot_after_task(handle: &TaskHandle) -> Result<TaskSnapshot> {
    Ok(handle
        .state
        .lock()
        .map_err(|_| internal_lock_error("task state"))?
        .snapshot
        .clone())
}

fn internal_lock_error(resource: &str) -> LoomError {
    LoomError::new(
        ErrorCode::Internal,
        format!("{resource} lock was poisoned"),
        true,
    )
}

#[cfg(test)]
mod tests {
    use std::{fs, thread, time::Duration};

    use loom_core::AgentSessionId;

    use super::*;

    fn command(script: &str) -> (String, Vec<String>) {
        if cfg!(windows) {
            ("cmd".to_owned(), vec!["/C".to_owned(), script.to_owned()])
        } else {
            ("sh".to_owned(), vec!["-c".to_owned(), script.to_owned()])
        }
    }

    fn wait_terminal(manager: &TerminalManager, id: TerminalId) -> TerminalSnapshot {
        for _ in 0..100 {
            let snapshot = manager.get(id).unwrap();
            if matches!(
                snapshot.status,
                TerminalStatus::Exited | TerminalStatus::Failed | TerminalStatus::Cancelled
            ) {
                return snapshot;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("terminal did not finish");
    }

    #[test]
    fn terminal_streams_output_and_records_resize_and_exit() {
        let root = std::env::temp_dir().join(format!("loom-process-{}", AgentSessionId::new()));
        fs::create_dir_all(&root).unwrap();
        let (program, args) = command("printf hello");
        let manager = TerminalManager::new();
        let terminal = manager.open(program, args, &root).unwrap();
        manager.resize(terminal.id, 40, 120).unwrap();
        let finished = wait_terminal(&manager, terminal.id);
        assert_eq!(finished.status, TerminalStatus::Exited);
        let events = manager.events_since(terminal.id, None).unwrap();
        assert!(
            manager
                .events_since(terminal.id, Some(EventSequence::new(1)))
                .unwrap()
                .len()
                < events.len()
        );
        assert!(events.iter().any(|event| {
            matches!(
                event.event,
                TerminalEvent::Output { ref chunk, .. } if chunk.contains("hello")
            )
        }));
        assert!(events.iter().any(|event| {
            matches!(
                event.event,
                TerminalEvent::Resized {
                    rows: 40,
                    columns: 120
                }
            )
        }));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn terminal_rejects_invalid_commands_dimensions_and_unknown_ids() {
        let root = std::env::temp_dir().join(format!("loom-process-{}", AgentSessionId::new()));
        fs::create_dir_all(&root).unwrap();
        let manager = TerminalManager::new();
        assert_eq!(
            manager.open("  ", Vec::new(), &root).unwrap_err().code,
            ErrorCode::InvalidRequest
        );
        assert_eq!(
            manager
                .open("sh", Vec::new(), root.join("missing"))
                .unwrap_err()
                .code,
            ErrorCode::WorkspaceAccessDenied
        );
        let unknown = TerminalId::new();
        assert_eq!(manager.get(unknown).unwrap_err().code, ErrorCode::NotFound);
        assert_eq!(
            manager.events_since(unknown, None).unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(
            manager.resize(unknown, 0, 80).unwrap_err().code,
            ErrorCode::InvalidRequest
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn terminal_input_and_cancellation_are_explicit() {
        let root = std::env::temp_dir().join(format!("loom-process-{}", AgentSessionId::new()));
        fs::create_dir_all(&root).unwrap();
        let (program, args) = command(if cfg!(windows) {
            "set /p value & echo %value%"
        } else {
            "read value; printf \"$value\""
        });
        let manager = TerminalManager::new();
        let terminal = manager.open(program, args, &root).unwrap();
        manager.write_input(terminal.id, "input\n").unwrap();
        let finished = wait_terminal(&manager, terminal.id);
        assert_eq!(finished.status, TerminalStatus::Exited);
        let (program, args) = command(if cfg!(windows) {
            "ping -n 3 127.0.0.1 > nul"
        } else {
            "sleep 2"
        });
        let cancellable = manager.open(program, args, &root).unwrap();
        manager.cancel(cancellable.id).unwrap();
        let cancelled = wait_terminal(&manager, cancellable.id);
        assert_eq!(cancelled.status, TerminalStatus::Cancelled);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn task_output_is_bounded_and_artifacts_are_reported() {
        let root = std::env::temp_dir().join(format!("loom-task-{}", AgentSessionId::new()));
        fs::create_dir_all(&root).unwrap();
        let (program, args) = command(if cfg!(windows) {
            "echo artifact>artifact.txt & echo 1234567890"
        } else {
            "printf artifact > artifact.txt; printf 1234567890"
        });
        let supervisor = TaskSupervisor::new(&root).unwrap();
        let task = supervisor
            .start(TaskSpec {
                kind: TaskKind::Test,
                label: "bounded test".to_owned(),
                command: program,
                args,
                cwd: None,
                output_limit_bytes: Some(5),
                artifact_paths: vec!["artifact.txt".to_owned()],
            })
            .unwrap();
        for _ in 0..100 {
            let current = supervisor.get(task.id).unwrap();
            if matches!(
                current.status,
                TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
            ) {
                assert!(current.output.len() <= 5);
                assert!(current.output_truncated);
                assert!(current.artifacts[0].exists);
                assert!(current.evidence[0].uri.starts_with("loom://task/"));
                fs::remove_dir_all(root).unwrap();
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("task did not finish");
    }

    #[test]
    fn task_paths_reject_absolute_and_parent_traversal_but_allow_nested_paths() {
        assert!(validate_relative_path("src/main.rs").is_ok());
        assert_eq!(
            validate_relative_path("../outside.txt").unwrap_err().code,
            ErrorCode::WorkspaceAccessDenied
        );
        assert_eq!(
            validate_relative_path("/etc/passwd").unwrap_err().code,
            ErrorCode::WorkspaceAccessDenied
        );
        #[cfg(windows)]
        assert_eq!(
            validate_relative_path("C:\\Windows\\system.ini")
                .unwrap_err()
                .code,
            ErrorCode::WorkspaceAccessDenied
        );
    }

    #[test]
    fn tasks_report_spawn_failures_and_failed_exit_without_claiming_missing_artifacts() {
        let root = std::env::temp_dir().join(format!("loom-task-{}", AgentSessionId::new()));
        fs::create_dir_all(&root).unwrap();
        let supervisor = TaskSupervisor::new(&root).unwrap();
        let invalid_command = TaskSpec {
            kind: TaskKind::Test,
            label: String::new(),
            command: "  ".to_owned(),
            args: Vec::new(),
            cwd: None,
            output_limit_bytes: None,
            artifact_paths: Vec::new(),
        };
        assert_eq!(
            supervisor.start(invalid_command).unwrap_err().code,
            ErrorCode::InvalidRequest
        );
        let missing_program = TaskSpec {
            kind: TaskKind::Test,
            label: String::new(),
            command: "loom-command-that-does-not-exist".to_owned(),
            args: Vec::new(),
            cwd: None,
            output_limit_bytes: None,
            artifact_paths: Vec::new(),
        };
        assert_eq!(
            supervisor.start(missing_program).unwrap_err().code,
            ErrorCode::ToolExecution
        );
        let (program, args) = command(if cfg!(windows) {
            "echo failed & exit /b 7"
        } else {
            "printf failed; exit 7"
        });
        let task = supervisor
            .start(TaskSpec {
                kind: TaskKind::Test,
                label: String::new(),
                command: program,
                args,
                cwd: None,
                output_limit_bytes: Some(32),
                artifact_paths: vec!["missing.txt".to_owned()],
            })
            .unwrap();
        for _ in 0..100 {
            let current = supervisor.get(task.id).unwrap();
            if matches!(
                current.status,
                TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
            ) {
                assert_eq!(current.status, TaskStatus::Failed);
                assert!(!current.artifacts[0].exists);
                assert_eq!(current.artifacts[0].size, 0);
                assert!(!current.evidence[0].exists);
                assert_eq!(
                    supervisor.cancel(task.id).unwrap_err().code,
                    ErrorCode::InvalidState
                );
                fs::remove_dir_all(root).unwrap();
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("task did not finish");
    }

    #[cfg(unix)]
    #[test]
    fn terminals_and_tasks_always_run_with_a_path_covering_the_baseline() {
        let root = std::env::temp_dir().join(format!("loom-path-{}", AgentSessionId::new()));
        fs::create_dir_all(&root).unwrap();
        // A program that prints the `PATH` it was started with.
        let (program, args) = command("printf %s \"$PATH\"");

        let manager = TerminalManager::new();
        let terminal = manager.open(program.clone(), args.clone(), &root).unwrap();
        let finished = wait_terminal(&manager, terminal.id);
        assert_eq!(finished.status, TerminalStatus::Exited);
        let terminal_path = manager
            .events_since(terminal.id, None)
            .unwrap()
            .into_iter()
            .filter_map(|event| match event.event {
                TerminalEvent::Output { chunk, .. } => Some(chunk),
                _ => None,
            })
            .collect::<String>();

        let supervisor = TaskSupervisor::new(&root).unwrap();
        let task = supervisor
            .start(TaskSpec {
                kind: TaskKind::Command,
                label: "path".to_owned(),
                command: program,
                args,
                cwd: None,
                output_limit_bytes: None,
                artifact_paths: Vec::new(),
            })
            .unwrap();
        let mut task_path = None;
        for _ in 0..100 {
            let current = supervisor.get(task.id).unwrap();
            if matches!(
                current.status,
                TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
            ) {
                task_path = Some(current.output);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let task_path = task_path.expect("task did not finish");
        for path in [terminal_path.as_str(), task_path.as_str()] {
            for directory in ["/usr/local/bin", "/usr/bin", "/bin"] {
                assert!(
                    path.split(':').any(|entry| entry == directory),
                    "'{path}' must carry the baseline directory {directory}"
                );
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn task_working_directory_can_use_an_explicitly_allowed_external_root() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("loom-task-{}", AgentSessionId::new()));
        let external = std::env::temp_dir().join(format!("loom-task-{}", AgentSessionId::new()));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&external).unwrap();
        symlink(&external, root.join("mounted")).unwrap();
        let supervisor = TaskSupervisor::new(&root).unwrap();
        supervisor
            .set_allowed_roots(vec![external.clone()])
            .unwrap();
        let (program, args) = command("pwd");
        let task = supervisor
            .start(TaskSpec {
                kind: TaskKind::Test,
                label: "external root".to_owned(),
                command: program,
                args,
                cwd: Some("mounted".to_owned()),
                output_limit_bytes: None,
                artifact_paths: Vec::new(),
            })
            .unwrap();
        for _ in 0..100 {
            let current = supervisor.get(task.id).unwrap();
            if current.status == TaskStatus::Completed {
                assert!(current.output.contains(external.to_str().unwrap()));
                fs::remove_dir_all(root).unwrap();
                fs::remove_dir_all(external).unwrap();
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("task did not finish");
    }

    #[test]
    fn exited_terminal_releases_pty_master_handle() {
        let root = std::env::temp_dir().join(format!("loom-pty-fd-{}", AgentSessionId::new()));
        fs::create_dir_all(&root).unwrap();
        let (program, args) = command("echo done");
        let manager = TerminalManager::new();
        let terminal = manager.open(program, args, &root).unwrap();
        let finished = wait_terminal(&manager, terminal.id);
        assert_eq!(finished.status, TerminalStatus::Exited);
        let handle = manager.handle(terminal.id).unwrap();
        assert!(
            handle.master.lock().unwrap().is_none(),
            "PTY master FD must be released once the terminal exits"
        );
        assert!(handle.stdin.lock().unwrap().is_none());
        assert!(handle.child.lock().unwrap().is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_task_terminates_its_process_group() {
        let root = std::env::temp_dir().join(format!("loom-pgid-{}", AgentSessionId::new()));
        fs::create_dir_all(&root).unwrap();
        let supervisor = TaskSupervisor::new(&root).unwrap();
        let (program, args) = command("sleep 60 & echo CHILD=$!; wait");
        let task = supervisor
            .start(TaskSpec {
                kind: TaskKind::Command,
                label: "pgid-test".to_owned(),
                command: program,
                args,
                cwd: None,
                output_limit_bytes: None,
                artifact_paths: Vec::new(),
            })
            .unwrap();
        let mut child_pid: Option<i32> = None;
        for _ in 0..100 {
            let current = supervisor.get(task.id).unwrap();
            if let Some(rest) = current.output.split("CHILD=").nth(1)
                && let Some(line) = rest.lines().next()
                && let Ok(pid) = line.trim().parse::<i32>()
            {
                child_pid = Some(pid);
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let child_pid = child_pid.expect("task should report grandchild pid");
        supervisor.cancel(task.id).unwrap();

        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        let mut reaped = false;
        for _ in 0..100 {
            let alive = unsafe { kill(child_pid, 0) == 0 };
            if !alive {
                reaped = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            reaped,
            "grandchild pid {child_pid} should be terminated with the task's process group"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
