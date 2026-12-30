use super::*;

/// Terminates a command that exceeded its timeout. On Unix the command runs in
/// its own process group, so the whole tree is killed; otherwise only the
/// direct child is killed. Killing only the direct child can leave grandchildren
/// holding the stdout/stderr pipes open, which would block the output readers.
pub(super) fn terminate_command(child: &mut std::process::Child) {
    #[cfg(unix)]
    kill_process_group(child.id());
    let _ = child.kill();
}

/// Kills every process in the group `pid` leads.
#[cfg(unix)]
pub(super) fn kill_process_group(pid: u32) {
    // Safety: only `kill` is called, and the negative pid addresses the group
    // the command leads, so no unrelated process is targeted.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

pub(super) const GITHUB_NOT_CONNECTED: &str =
    "GitHub is not connected; connect a GitHub account in Loom settings";
pub(super) const GITHUB_WRITE_DISABLED: &str =
    "GitHub write access is disabled; enable writes and pull requests in Loom settings";
pub(super) const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";
pub(super) const GITHUB_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Cap on how many comments or issues a single read pulls back, keeping the
/// response bounded like the other list tools.
pub(super) const GITHUB_PAGE_SIZE: usize = 100;
/// Operation names and documents for the pull request draft-state calls. GitHub
/// exposes draft state only through these two GraphQL mutations, so there is no
/// REST route for either direction.
pub(super) const GITHUB_DRAFT_STATE_OPERATION: &str = "PullRequestDraftState";
pub(super) const GITHUB_DRAFT_STATE_QUERY: &str = concat!(
    "query PullRequestDraftState($owner: String!, $name: String!, $number: Int!) { ",
    "repository(owner: $owner, name: $name) { ",
    "pullRequest(number: $number) { id isDraft url } } }"
);
pub(super) const GITHUB_MARK_READY_OPERATION: &str = "markPullRequestReadyForReview";
pub(super) const GITHUB_MARK_READY_MUTATION: &str = concat!(
    "mutation MarkPullRequestReadyForReview($pullRequestId: ID!) { ",
    "markPullRequestReadyForReview(input: {pullRequestId: $pullRequestId}) { ",
    "pullRequest { id isDraft url } } }"
);
pub(super) const GITHUB_CONVERT_TO_DRAFT_OPERATION: &str = "convertPullRequestToDraft";
pub(super) const GITHUB_CONVERT_TO_DRAFT_MUTATION: &str = concat!(
    "mutation ConvertPullRequestToDraft($pullRequestId: ID!) { ",
    "convertPullRequestToDraft(input: {pullRequestId: $pullRequestId}) { ",
    "pullRequest { id isDraft url } } }"
);
/// Deadline for the advisory `origin` refresh that a push or a pull request
/// reports the checkout's base drift from, and for the explicit refresh
/// `github_fetch` performs. The refresh is bounded so a remote that does not
/// answer within this window cannot hold the tool call: the advisory caller
/// reports the drift as unknown (#282), while `github_fetch` is the caller's own
/// refresh and reports the same expiry as a failed call.
pub(super) const GITHUB_BASE_FRESHNESS_DEADLINE: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub(super) struct CommandOutput {
    pub(super) status: Option<std::process::ExitStatus>,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
    pub(super) stdout_truncated: bool,
    pub(super) stderr_truncated: bool,
    /// Set when the hard timeout expired, so the result names the limit that
    /// ended the command instead of reporting a missing exit status.
    pub(super) timed_out: bool,
    /// The limit the command ran under, reported with a timeout.
    pub(super) timeout_ms: u64,
    /// Set when a descendant kept the output pipes open past their grace, so
    /// the collected output may be missing its tail.
    pub(super) output_incomplete: bool,
}

impl CommandOutput {
    pub(super) fn success(&self) -> bool {
        !self.timed_out && self.status.is_some_and(|status| status.success())
    }

    pub(super) fn render(&self) -> String {
        let stdout = String::from_utf8_lossy(&self.stdout);
        let stderr = String::from_utf8_lossy(&self.stderr);
        let mut text = String::new();
        if !stdout.is_empty() {
            text.push_str("stdout:\n");
            text.push_str(&stdout);
            if self.stdout_truncated {
                text.push_str("\n[stdout truncated]");
            }
        }
        if !stderr.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("stderr:\n");
            text.push_str(&stderr);
            if self.stderr_truncated {
                text.push_str("\n[stderr truncated]");
            }
        }
        if self.output_incomplete {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(
                "[output may be incomplete: a background process kept the command's stdout/stderr open]",
            );
        }
        let status = if self.timed_out {
            format!(
                "command timed out after {}ms and was killed",
                self.timeout_ms
            )
        } else if let Some(status) = self.status {
            format!("exit status: {status}")
        } else {
            "command ended without an exit status".to_owned()
        };
        if text.is_empty() {
            status
        } else {
            format!("{text}\n{status}")
        }
    }
}

/// One command stream's output, shared by the reader thread and the caller.
///
/// Every chunk is stored as it arrives, so a stream that has to be abandoned
/// while a backgrounded writer still holds it open keeps the output produced up
/// to that point instead of losing it.
#[derive(Debug)]
pub(super) struct OutputCapture {
    pub(super) cap: usize,
    pub(super) state: Mutex<(Vec<u8>, bool)>,
    pub(super) finished: AtomicBool,
    pub(super) stop: AtomicBool,
}

impl OutputCapture {
    pub(super) fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            cap,
            state: Mutex::new((Vec::new(), false)),
            finished: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        })
    }

    fn push(&self, chunk: &[u8]) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (stored, truncated) = &mut *state;
        if stored.len() < self.cap {
            let take = (self.cap - stored.len()).min(chunk.len());
            stored.extend_from_slice(&chunk[..take]);
            if take < chunk.len() {
                *truncated = true;
            }
        } else {
            *truncated = true;
        }
    }

    fn finish(&self) {
        self.finished.store(true, Ordering::Release);
    }

    fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// Asks the reader to stop instead of waiting for the writer to close the
    /// stream. It then hands over what it read and drops the read end.
    pub(super) fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub(super) fn take(&self) -> (Vec<u8>, bool) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.clone()
    }
}

/// Waits until every capture reached the end of its stream or the deadline
/// passes, returning whether they all finished.
pub(super) fn wait_for_captures(captures: &[&Arc<OutputCapture>], deadline: Instant) -> bool {
    loop {
        if captures.iter().all(|capture| capture.is_finished()) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(COMMAND_POLL_INTERVAL);
    }
}

/// Collects the exit status of a command that was killed, giving up after a
/// bounded grace so a stuck process cannot pin the call.
pub(super) fn reap_command(child: &mut std::process::Child) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + COMMAND_REAP_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(COMMAND_POLL_INTERVAL),
            _ => return None,
        }
    }
}

/// Starts the thread that reads one command stream into `capture`.
///
/// The handle is dropped on purpose, which detaches the reader: the caller
/// bounds its run through `capture` instead of a join that could wait for a
/// writer that never closes the pipe.
#[cfg(unix)]
pub(super) fn spawn_output_reader<R>(capture: Arc<OutputCapture>, stream: R)
where
    R: Read + std::os::fd::AsRawFd + Send + 'static,
{
    let descriptor = stream.as_raw_fd();
    let _ = thread::spawn(move || {
        let mut stream = ReadableStream { stream, descriptor };
        read_stream(&capture, &mut stream);
    });
}

#[cfg(not(unix))]
pub(super) fn spawn_output_reader<R>(capture: Arc<OutputCapture>, mut stream: R)
where
    R: Read + Send + 'static,
{
    let _ = thread::spawn(move || read_stream(&capture, &mut stream));
}

/// Reads one stream until it ends or the capture asks to stop.
pub(super) fn read_stream<C: CommandStream>(capture: &OutputCapture, stream: &mut C) {
    let mut buffer = [0u8; COMMAND_OUTPUT_CHUNK_BYTES];
    loop {
        if capture.stop_requested() {
            break;
        }
        if !stream.await_readable(COMMAND_READER_POLL_INTERVAL) {
            continue;
        }
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => capture.push(&buffer[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    capture.finish();
}

/// A command stream that can be waited on before it is read, so a reader
/// notices a stop request even while no writer produces more output.
pub(super) trait CommandStream: Read {
    fn await_readable(&mut self, timeout: Duration) -> bool;
}

/// A command stream that can be polled for readability.
#[cfg(unix)]
pub(super) struct ReadableStream<R> {
    pub(super) stream: R,
    pub(super) descriptor: std::os::fd::RawFd,
}

#[cfg(unix)]
impl<R: Read> Read for ReadableStream<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.stream.read(buffer)
    }
}

#[cfg(unix)]
impl<R: Read> CommandStream for ReadableStream<R> {
    fn await_readable(&mut self, timeout: Duration) -> bool {
        let mut polled = libc::pollfd {
            fd: self.descriptor,
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
        // Safety: `polled` describes the single descriptor this reader owns,
        // and `poll` only writes the returned events into it. A timeout or an
        // interrupted wait just means no bytes are ready yet.
        unsafe { libc::poll(&mut polled, 1, millis) > 0 }
    }
}

/// Outside Unix a pipe read cannot be interrupted, so the reader waits for the
/// stream itself instead of polling it.
#[cfg(not(unix))]
impl<R: Read> CommandStream for R {
    fn await_readable(&mut self, _timeout: Duration) -> bool {
        true
    }
}
