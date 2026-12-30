use super::*;

/// Connect timeout, in milliseconds, that [`configure_remote_timeouts`] applies
/// to libgit2's socket transports.
///
/// It is chosen to fail well before the operating system's own TCP connect
/// timeout (about 130 seconds on Linux), because a stalled remote otherwise
/// holds the backend thread that issued the Git operation, and the project
/// admission slot that thread serves, for that whole time.
pub const REMOTE_CONNECT_TIMEOUT_MS: i32 = 30_000;

/// Idle timeout, in milliseconds, that [`configure_remote_timeouts`] applies to
/// reads and writes on libgit2's socket transports.
///
/// It bounds a transfer that has stopped making progress, not the total duration
/// of a transfer: a large clone on a slow but working link is not cut off.
pub const REMOTE_TRANSFER_TIMEOUT_MS: i32 = 120_000;

/// Applies libgit2's process-wide connect and transfer timeouts to the remote
/// operations that start after this call.
///
/// `git2` 0.21 exposes no per-operation bound: libgit2 carries one in
/// `git_remote_connect_options.connect_timeout`, but that structure is not part
/// of the bindings, so the only reachable knobs are the `git_libgit2_opts`
/// options `GIT_OPT_SET_SERVER_CONNECT_TIMEOUT` (read when a socket stream is
/// created) and `GIT_OPT_SET_SERVER_TIMEOUT` (read per stalled read or write).
/// Both write C globals. This is a process-wide stop-gap, not a per-operation
/// deadline:
///
/// - The values belong to the whole process and to every libgit2 caller in it.
/// - They apply to connections opened afterwards; one already in flight keeps
///   the values it was created with.
/// - They cover libgit2's own socket transports (HTTP and HTTPS, whose TLS
///   stream wraps the plain socket). Transports that delegate to an external
///   program, such as SSH, use no socket stream and are unaffected.
/// - They bound a stalled remote, they do not retry: nothing here repeats an
///   operation, so a push that reached the remote is never sent twice.
///
/// # Safety
///
/// git2 marks the underlying setters unsafe because they write C globals
/// without synchronisation, and documents that they are only safe before any
/// thread is spawned. Each binary therefore calls this from `main`, before its
/// async runtime is built. Calling it later is a silent no-op at best: a
/// concurrent connection may have copied the previous value, and the write
/// itself races with those copies.
pub unsafe fn configure_remote_timeouts() {
    // SAFETY: the caller's obligation is the ordering documented above, and the
    // timeouts cannot be rejected: libgit2 only refuses a negative value.
    unsafe {
        git2::opts::set_server_connect_timeout_in_milliseconds(REMOTE_CONNECT_TIMEOUT_MS)
            .expect("libgit2 rejects only negative connect timeouts");
        git2::opts::set_server_timeout_in_milliseconds(REMOTE_TRANSFER_TIMEOUT_MS)
            .expect("libgit2 rejects only negative transfer timeouts");
    }
}

/// The proxy options every Loom remote operation passes explicitly.
///
/// libgit2 defaults an operation's proxy options to `GIT_PROXY_NONE`, which for
/// the builtin HTTP transport means no proxy at all: neither `http.<url>.proxy`
/// from Git configuration nor the `http_proxy`/`https_proxy`/`no_proxy`
/// environment variables that the `git` command line honours are consulted, so
/// no clone, fetch, or push succeeds on a network that is only reachable
/// through a proxy. Auto-detection restores that behaviour.
///
/// Unlike the timeout knobs above this is per-operation: the options travel with
/// the single fetch or push that carries them and need no process-global state.
pub(super) fn remote_proxy_options() -> ProxyOptions<'static> {
    let mut proxy = ProxyOptions::new();
    proxy.auto();
    proxy
}

/// Resolves a credential request from a remote against the configured token.
///
/// SSH-key requests are answered with an SSH agent credential, user/password
/// requests with the token as the password, and every other request fails
/// explicitly so the remote reports a useful error instead of replaying the
/// callback. Failures name the remote but never include the token.
pub(super) fn credential_for(
    url: &str,
    username_from_url: Option<&str>,
    allowed_types: git2::CredentialType,
    token: &str,
) -> std::result::Result<Cred, git2::Error> {
    if allowed_types.contains(git2::CredentialType::SSH_KEY) {
        return Cred::ssh_key_from_agent(username_from_url.unwrap_or("git"));
    }
    if allowed_types.contains(git2::CredentialType::USER_PASS_PLAINTEXT) {
        return Cred::userpass_plaintext(username_from_url.unwrap_or("x-access-token"), token);
    }
    Err(git2::Error::from_str(&format!(
        "remote '{url}' requested unsupported credential type {allowed_types:?}; Loom supplies \
         tokens over HTTPS and keys through the SSH agent"
    )))
}

/// Answers a credential request when no token is available: SSH keys come from
/// the agent, and any other request fails explicitly instead of replaying the
/// callback with an empty credential.
pub(super) fn credential_without_token(
    url: &str,
    username_from_url: Option<&str>,
    allowed_types: git2::CredentialType,
) -> std::result::Result<Cred, git2::Error> {
    if allowed_types.contains(git2::CredentialType::SSH_KEY) {
        return Cred::ssh_key_from_agent(username_from_url.unwrap_or("git"));
    }
    Err(git2::Error::from_str(&format!(
        "remote '{url}' requested credentials but Loom holds no token for it"
    )))
}

pub(super) fn git_error(operation: &str, error: git2::Error) -> LoomError {
    LoomError::new(ErrorCode::Vcs, format!("{operation}: {error}"), false)
}

/// The failure a bounded remote refresh reports once `deadline` has expired.
pub(super) fn remote_refresh_deadline_error(deadline: Duration) -> LoomError {
    LoomError::new(
        ErrorCode::DeadlineExceeded,
        format!(
            "refreshing the 'origin' remote did not finish within {} ms; the drift from its default branch is unknown and no cached remote ref was used instead",
            deadline.as_millis()
        ),
        false,
    )
}

/// Waits up to `deadline` for a bounded remote refresh worker to report.
pub(super) fn await_remote_refresh(
    receiver: &mpsc::Receiver<Result<RemoteRefreshReport>>,
    deadline: Duration,
) -> Result<RemoteRefreshReport> {
    match receiver.recv_timeout(deadline) {
        Ok(report) => report,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(remote_refresh_deadline_error(deadline)),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(LoomError::new(
            ErrorCode::Internal,
            "the bounded remote refresh stopped without reporting a result",
            false,
        )),
    }
}

/// Looks up the `origin` remote, reporting a missing remote as such instead of
/// as a generic Git failure.
pub(super) fn find_origin_remote(repository: &Repository) -> Result<git2::Remote<'_>> {
    repository.find_remote("origin").map_err(|error| {
        if error.code() == git2::ErrorCode::NotFound {
            LoomError::not_found("Git remote", "origin")
        } else {
            git_error("could not look up the 'origin' Git remote", error)
        }
    })
}

/// Runs one remote operation on a worker thread the caller waits at most
/// `deadline` for, so a stalled remote delays the caller by that deadline and
/// then reports [`ErrorCode::DeadlineExceeded`]. The worker is detached when the
/// deadline expires; it holds no lock and its eventual result is discarded.
///
/// `operation` names the read in every failure, so an expired read is never
/// mistaken for an answer.
pub(super) fn bounded_remote_operation<T>(
    thread_name: &str,
    operation: &str,
    deadline: Duration,
    run: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T>
where
    T: Send + 'static,
{
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name(thread_name.to_owned())
        .spawn(move || {
            let _ = sender.send(run());
        })
        .map_err(|error| {
            LoomError::new(
                ErrorCode::Internal,
                format!("could not start the bounded remote operation ({operation}): {error}"),
                false,
            )
        })?;
    match receiver.recv_timeout(deadline) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(LoomError::new(
            ErrorCode::DeadlineExceeded,
            format!(
                "{operation} did not finish within {} ms; no cached remote ref was used instead",
                deadline.as_millis()
            ),
            false,
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(LoomError::new(
            ErrorCode::Internal,
            format!(
                "the bounded remote operation ({operation}) stopped without reporting a result"
            ),
            false,
        )),
    }
}

/// Parses a revision the remote advertised, naming the ref in every failure.
pub(super) fn remote_revision_oid(previous: &str, refname: &str) -> Result<Oid> {
    Oid::from_str(previous).map_err(|error| {
        LoomError::new(
            ErrorCode::Vcs,
            format!(
                "the 'origin' remote advertised an unreadable revision '{previous}' for '{refname}': {error}"
            ),
            false,
        )
    })
}

/// Counts the commits in the range `previous..revision` a push landed.
///
/// Counted with a revision walk rather than a merge-base comparison: replacing
/// history with an unrelated one is a legitimate force push, and the range is
/// then every commit the pushed revision carries.
pub(super) fn count_landed_commits(
    repository: &Repository,
    previous: Oid,
    revision: Oid,
) -> Result<usize> {
    let mut walk = repository
        .revwalk()
        .map_err(|error| git_error("could not walk the Git history", error))?;
    walk.push(revision).map_err(|error| {
        git_error(
            &format!("could not walk the pushed revision {revision}"),
            error,
        )
    })?;
    walk.hide(previous).map_err(|error| {
        git_error(
            &format!("could not walk up to the previous remote revision {previous}"),
            error,
        )
    })?;
    Ok(walk.count())
}

/// Commits a tag push lands, counted from the peeled previous remote revision to
/// the peeled local one. `None` when either side does not peel to a commit, such
/// as a tag of a blob: there is then no commit range to count.
pub(super) fn peeled_commit_commits(
    repository: &Repository,
    previous: &str,
    revision: Oid,
) -> Result<Option<usize>> {
    let peeled = |revision: &str| {
        repository
            .revparse_single(revision)
            .and_then(|object| object.peel_to_commit())
            .ok()
            .map(|commit| commit.id())
    };
    let (Some(previous_commit), Some(revision_commit)) =
        (peeled(previous), peeled(&revision.to_string()))
    else {
        return Ok(None);
    };
    count_landed_commits(repository, previous_commit, revision_commit).map(Some)
}

/// The `refs/remotes/origin/*` ref a fetched ref name is materialised as. A tag
/// keeps its `tags/` segment so it cannot shadow a branch of the same name.
pub(super) fn remote_tracking_refname(refname: &str) -> String {
    let short = refname
        .strip_prefix("refs/heads/")
        .map(str::to_owned)
        .or_else(|| {
            refname
                .strip_prefix("refs/tags/")
                .map(|tag| format!("tags/{tag}"))
        })
        .unwrap_or_else(|| refname.to_owned());
    format!("refs/remotes/origin/{short}")
}

/// Revision `origin` advertises for the full ref name `refname`, read from the
/// refs the remote sends when it is contacted for a fetch. `None` means the
/// remote advertises no such ref, so a push would create it.
///
/// Runs on a bounded worker thread, so it never opens a second repository handle
/// on the caller's behalf.
pub(super) fn read_remote_ref(root: &Path, refname: &str, token: &str) -> Result<Option<String>> {
    let repository = Repository::open(root)
        .map_err(|error| git_error("could not open Git repository", error))?;
    let mut remote = find_origin_remote(&repository)?;
    let token = token.to_owned();
    let mut callbacks = RemoteCallbacks::new();
    callbacks.credentials(move |url, username_from_url, allowed_types| {
        credential_for(url, username_from_url, allowed_types, &token)
    });
    // The connection guard holds the mutable borrow of the remote, so it is
    // dropped before the refs are read; libgit2 keeps the refs the remote
    // advertised available after the connection closes.
    let connection = remote
        .connect_auth(
            Direction::Fetch,
            Some(callbacks),
            Some(remote_proxy_options()),
        )
        .map_err(|error| git_error("could not contact the 'origin' remote", error))?;
    drop(connection);
    let heads = remote.list().map_err(|error| {
        git_error(
            "could not read the refs the 'origin' remote advertises",
            error,
        )
    })?;
    Ok(heads
        .iter()
        .find(|head| head.name() == refname)
        .map(|head| head.oid().to_string()))
}

/// Fetches the full ref name `refname` from `origin` into
/// `refs/remotes/origin/<short name>`, so a revision the remote advertises but
/// this checkout does not hold yet becomes readable.
///
/// Runs on a bounded worker thread, so it never opens a second repository handle
/// on the caller's behalf.
pub(super) fn fetch_remote_ref(
    root: &Path,
    refname: &str,
    revision: &str,
    token: &str,
) -> Result<()> {
    let repository = Repository::open(root)
        .map_err(|error| git_error("could not open Git repository", error))?;
    let mut remote = find_origin_remote(&repository)?;
    let token = token.to_owned();
    let mut callbacks = RemoteCallbacks::new();
    callbacks.credentials(move |url, username_from_url, allowed_types| {
        credential_for(url, username_from_url, allowed_types, &token)
    });
    let mut fetch_options = FetchOptions::new();
    fetch_options.remote_callbacks(callbacks);
    fetch_options.proxy_options(remote_proxy_options());
    let refspec = format!("+{refname}:{}", remote_tracking_refname(refname));
    remote
        .fetch(&[refspec.as_str()], Some(&mut fetch_options), None)
        .map_err(|error| {
            git_error(
                &format!("could not fetch the remote revision {revision} of '{refname}'"),
                error,
            )
        })
}

/// Reads the refs the `origin` remote advertises and, when `branch` is given and
/// both sides exist, the ahead/behind of that local branch against the remote
/// head of the same name.
///
/// Runs on a bounded worker thread, so it never opens a second repository handle
/// on the caller's behalf.
pub(super) fn read_remote_refs(
    root: &Path,
    branch: Option<&str>,
    token: &str,
) -> Result<RemoteRefsReport> {
    let repository = Repository::open(root)
        .map_err(|error| git_error("could not open Git repository", error))?;
    let mut remote = find_origin_remote(&repository)?;
    let connection_token = token.to_owned();
    let mut callbacks = RemoteCallbacks::new();
    callbacks.credentials(move |url, username_from_url, allowed_types| {
        credential_for(url, username_from_url, allowed_types, &connection_token)
    });
    // The connection guard holds the mutable borrow of the remote, so it is
    // dropped before the refs are read; libgit2 keeps the refs the remote
    // advertised available after the connection closes.
    let connection = remote
        .connect_auth(
            Direction::Fetch,
            Some(callbacks),
            Some(remote_proxy_options()),
        )
        .map_err(|error| git_error("could not contact the 'origin' remote", error))?;
    drop(connection);
    let advertised = remote.list().map_err(|error| {
        git_error(
            "could not read the refs the 'origin' remote advertises",
            error,
        )
    })?;
    let mut heads = Vec::new();
    let mut tags = Vec::new();
    for reference in advertised {
        let refname = reference.name();
        // A peeled tag entry names the commit the tag points at; it is not a ref
        // the remote holds, so it is not reported as one.
        if refname.ends_with("^{}") {
            continue;
        }
        let advertised_ref = RemoteRef {
            refname: refname.to_owned(),
            revision: reference.oid().to_string(),
        };
        if refname.starts_with("refs/heads/") {
            heads.push(advertised_ref);
        } else if refname.starts_with("refs/tags/") {
            tags.push(advertised_ref);
        }
    }
    heads.sort_by(|left, right| left.refname.cmp(&right.refname));
    tags.sort_by(|left, right| left.refname.cmp(&right.refname));
    let tracking = match branch {
        Some(branch) => remote_branch_tracking(&repository, &mut remote, branch, &heads, token)?,
        None => None,
    };
    Ok(RemoteRefsReport {
        remote: "origin".to_owned(),
        heads,
        tags,
        tracking,
    })
}

/// Ahead/behind of the local branch `branch` against the remote head of the same
/// name, materialised with one fetch into `refs/remotes/origin/<branch>`.
///
/// `None` when the remote advertises no such head or the checkout has no local
/// branch of that name: there is then nothing to compare.
pub(super) fn remote_branch_tracking(
    repository: &Repository,
    remote: &mut git2::Remote<'_>,
    branch: &str,
    heads: &[RemoteRef],
    token: &str,
) -> Result<Option<RemoteBranchTracking>> {
    let refname = format!("refs/heads/{branch}");
    if !heads.iter().any(|head| head.refname == refname) {
        return Ok(None);
    }
    let local_branch = match repository.find_branch(branch, BranchType::Local) {
        Ok(local_branch) => local_branch,
        Err(error) if error.code() == git2::ErrorCode::NotFound => return Ok(None),
        Err(error) => return Err(git_error("could not look up local Git branch", error)),
    };
    let local_commit = local_branch
        .into_reference()
        .peel_to_commit()
        .map_err(|error| {
            git_error(
                &format!("could not read the local Git branch '{branch}' as a commit"),
                error,
            )
        })?;
    let token_owned = token.to_owned();
    let mut callbacks = RemoteCallbacks::new();
    callbacks.credentials(move |url, username_from_url, allowed_types| {
        credential_for(url, username_from_url, allowed_types, &token_owned)
    });
    let mut fetch_options = FetchOptions::new();
    fetch_options.remote_callbacks(callbacks);
    fetch_options.proxy_options(remote_proxy_options());
    let refspec = format!("+{refname}:{}", remote_tracking_refname(&refname));
    remote
        .fetch(&[refspec.as_str()], Some(&mut fetch_options), None)
        .map_err(|error| {
            git_error(
                &format!("could not fetch the remote head '{refname}' for branch tracking"),
                error,
            )
        })?;
    let tracking_refname = remote_tracking_refname(&refname);
    let remote_commit = repository
        .find_reference(&tracking_refname)
        .and_then(|reference| reference.peel_to_commit())
        .map_err(|error| {
            git_error(
                &format!(
                    "the fetch left no remote head at '{tracking_refname}' to compare '{branch}' against"
                ),
                error,
            )
        })?;
    let (ahead, behind) = repository
        .graph_ahead_behind(local_commit.id(), remote_commit.id())
        .map_err(|error| {
            git_error(
                &format!("could not compare local branch '{branch}' with its remote head"),
                error,
            )
        })?;
    Ok(Some(RemoteBranchTracking {
        branch: branch.to_owned(),
        local_revision: local_commit.id().to_string(),
        remote_revision: remote_commit.id().to_string(),
        ahead,
        behind,
    }))
}

/// Fetches every head of `origin` into `refs/remotes/origin/*` and resolves the
/// default-branch tip from that fetch.
///
/// Runs on the refresh worker thread, so it never opens a second repository
/// handle on the caller's behalf.
pub(super) fn fetch_origin_default_branch(
    root: &Path,
    local_revision: Option<&str>,
    token: Option<&str>,
) -> Result<RemoteRefreshReport> {
    let repository = Repository::open(root)
        .map_err(|error| git_error("could not open Git repository", error))?;
    let mut remote = find_origin_remote(&repository)?;
    let token = token.map(str::to_owned);
    let mut callbacks = RemoteCallbacks::new();
    callbacks.credentials(
        move |url, username_from_url, allowed_types| match token.as_deref() {
            Some(token) => credential_for(url, username_from_url, allowed_types, token),
            None => credential_without_token(url, username_from_url, allowed_types),
        },
    );
    let mut fetch_options = FetchOptions::new();
    fetch_options.remote_callbacks(callbacks);
    remote
        .fetch(
            &["+refs/heads/*:refs/remotes/origin/*"],
            Some(&mut fetch_options),
            None,
        )
        .map_err(|error| git_error("could not fetch the 'origin' remote", error))?;

    let default_branch = resolve_remote_default_branch(&repository, &remote)?;
    let default_branch_refname = format!("refs/remotes/origin/{default_branch}");
    let default_branch_commit = repository
        .find_reference(&default_branch_refname)
        .and_then(|reference| reference.peel_to_commit())
        .map_err(|error| {
            git_error(
                &format!(
                    "the fetch left no default branch at '{default_branch_refname}' to compare against"
                ),
                error,
            )
        })?;
    let local_commit = match local_revision {
        Some(revision) => repository
            .revparse_single(revision)
            .and_then(|object| object.peel_to_commit())
            .map_err(|error| {
                git_error(
                    &format!("could not resolve local revision '{revision}'"),
                    error,
                )
            })?,
        None => repository
            .head()
            .and_then(|head| head.peel_to_commit())
            .map_err(|error| {
                git_error(
                    "could not resolve the checkout HEAD for the remote refresh",
                    error,
                )
            })?,
    };
    let (ahead, behind) = repository
        .graph_ahead_behind(local_commit.id(), default_branch_commit.id())
        .map_err(|error| {
            git_error(
                "could not compare the local revision with the fetched default branch",
                error,
            )
        })?;
    Ok(RemoteRefreshReport {
        remote: "origin".to_owned(),
        default_branch,
        default_branch_revision: default_branch_commit.id().to_string(),
        local_revision: local_commit.id().to_string(),
        ahead,
        behind,
        fetched_at: Timestamp::now(),
    })
}

/// Resolves the default branch name of a fetched remote.
///
/// The name is taken from the live connection when the remote advertises its
/// default branch, and otherwise from the cached `refs/remotes/origin/HEAD`
/// (or the conventional `main`/`master`). Only the name may come from a cached
/// ref; the revision compared against is always read from the remote-tracking
/// ref that this fetch just updated.
pub(super) fn resolve_remote_default_branch(
    repository: &Repository,
    remote: &git2::Remote,
) -> Result<String> {
    let advertised = remote
        .default_branch()
        .ok()
        .and_then(|name| name.as_str().ok().map(str::to_owned));
    if let Some(name) = advertised.as_deref() {
        // The advertised name is normally a full ref name such as
        // `refs/heads/main`, but a short name is accepted as-is because the
        // caller verifies that the fetched ref exists before using it.
        let name = strip_heads_prefix(name).unwrap_or(name);
        if !name.is_empty() {
            return Ok(name.to_owned());
        }
    }
    if let Some(name) = repository
        .find_reference("refs/remotes/origin/HEAD")
        .ok()
        .and_then(|reference| {
            reference
                .symbolic_target()
                .ok()
                .flatten()
                .map(str::to_owned)
        })
        .as_deref()
        .and_then(strip_origin_prefix)
    {
        return Ok(name.to_owned());
    }
    for candidate in ["main", "master"] {
        if repository
            .find_reference(&format!("refs/remotes/origin/{candidate}"))
            .is_ok()
        {
            return Ok(candidate.to_owned());
        }
    }
    Err(LoomError::new(
        ErrorCode::Vcs,
        "the 'origin' remote did not report a default branch and no origin/main or origin/master ref exists after the fetch",
        false,
    ))
}

pub(super) fn strip_heads_prefix(refname: &str) -> Option<&str> {
    refname.strip_prefix("refs/heads/")
}

pub(super) fn strip_origin_prefix(refname: &str) -> Option<&str> {
    refname.strip_prefix("refs/remotes/origin/")
}

/// Points the `origin` remote at `origin_url`, creating it if the repository
/// was cloned from a local mirror and has no `origin` yet.
pub(super) fn set_origin_url(repository: &Repository, origin_url: &str) -> Result<()> {
    let result = if repository.find_remote("origin").is_ok() {
        repository.remote_set_url("origin", origin_url)
    } else {
        repository.remote("origin", origin_url).map(|_| ())
    };
    result.map_err(|error| git_error("could not set repository origin", error))
}

impl GitService {
    /// Returns the configured fetch URL for a remote, if the remote exists.
    pub fn remote_url(&self, name: &str) -> Result<Option<String>> {
        let repository = self.repository()?;
        match repository.find_remote(name) {
            Ok(remote) => remote
                .url()
                .map(|url| Some(url.to_owned()))
                .map_err(|error| git_error("could not read Git remote URL", error)),
            Err(error) if error.code() == git2::ErrorCode::NotFound => Ok(None),
            Err(error) => Err(git_error("could not read Git remote", error)),
        }
    }

    /// Fetches `origin` with a bounded deadline and reports the remote's
    /// default-branch tip together with how far `local_revision` (the
    /// checkout's `HEAD` when omitted) is ahead of and behind it.
    ///
    /// The report describes the fetch performed by this call, never a cached
    /// `refs/remotes/origin/*` ref, so a checkout that has been idle for hours
    /// cannot conclude from this report that its base matches upstream. A
    /// failed or expired refresh returns an error instead of a cached answer;
    /// the caller decides how to degrade.
    ///
    /// The fetch runs on a worker thread that the caller waits at most
    /// `deadline` for, so a stalled remote delays the caller by at most that
    /// deadline and then reports [`ErrorCode::DeadlineExceeded`]. The worker is
    /// detached when the deadline expires; it holds no lock and its eventual
    /// result is discarded. A zero deadline never starts a worker, because its
    /// result could not be awaited and the fetch would only mutate the
    /// checkout after the caller had already been told the answer is unknown.
    ///
    /// `token` authenticates HTTPS remotes the same way as
    /// [`Self::push_branch_authenticated`] and is never written to the
    /// repository configuration.
    pub fn refresh_origin_default_branch(
        &self,
        local_revision: Option<&str>,
        token: Option<&str>,
        deadline: Duration,
    ) -> Result<RemoteRefreshReport> {
        if deadline.is_zero() {
            return Err(remote_refresh_deadline_error(deadline));
        }
        let root = self.root.clone();
        let local_revision = local_revision.map(str::to_owned);
        let token = token.map(str::to_owned);
        let (sender, receiver) = mpsc::channel();
        thread::Builder::new()
            .name("loom-vcs-remote-refresh".to_owned())
            .spawn(move || {
                let report =
                    fetch_origin_default_branch(&root, local_revision.as_deref(), token.as_deref());
                let _ = sender.send(report);
            })
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::Internal,
                    format!("could not start the bounded remote refresh: {error}"),
                    false,
                )
            })?;
        await_remote_refresh(&receiver, deadline)
    }

    /// Pushes a local branch to the `origin` remote using the supplied access
    /// token and reports what the push changed.
    ///
    /// The branch must already exist and point at a commit. `push.remote_branch`
    /// names the remote ref to update when it differs from the local branch name.
    /// The update is fast-forward-only unless `push.lease` is supplied: the
    /// remote rejects a non-fast-forward push, and a lease turns the push into a
    /// force-with-lease rewrite of the target ref.
    ///
    /// Before pushing, the refs the remote advertises are read on a bounded
    /// worker (the deadline, credentials, and proxy options of
    /// [`Self::refresh_origin_default_branch`]), and the revision that read
    /// resolves for the target ref is what the report's previous revision
    /// states, so the report never describes a cached `refs/remotes/origin/*`
    /// ref. A read that does not finish within `deadline` fails the push instead
    /// of reporting an unknown update. With `push.dry_run` the same reads are
    /// performed and the same report is returned, and no ref update is sent. The
    /// token is used only for this push and the reads it performs and is never
    /// written to the repository configuration.
    pub fn push_branch_authenticated(
        &self,
        push: BranchPush<'_>,
        token: &str,
        deadline: Duration,
    ) -> Result<PushReport> {
        let remote_branch = push.remote_branch.unwrap_or(push.branch);
        let refname = format!("refs/heads/{remote_branch}");
        if !git2::Reference::is_valid_name(&refname) {
            return Err(LoomError::invalid_request(format!(
                "'{remote_branch}' is not a valid Git branch name"
            )));
        }
        let repository = self.repository()?;
        let revision = repository
            .find_branch(push.branch, BranchType::Local)
            .map_err(|error| {
                if error.code() == git2::ErrorCode::NotFound {
                    LoomError::not_found("local Git branch", push.branch)
                } else {
                    git_error("could not look up local Git branch", error)
                }
            })?
            .into_reference()
            .target()
            .ok_or_else(|| {
                LoomError::invalid_state(format!(
                    "local Git branch '{}' does not point to a commit",
                    push.branch
                ))
            })?;
        // The remote's own advertisement of the target ref decides both the lease
        // and the previous revision the report names, so nothing here trusts a
        // cached remote-tracking ref.
        let previous = self.remote_ref_revision(&refname, token, deadline)?;
        if let Some(lease) = push.lease
            && previous
                .as_deref()
                .is_none_or(|previous| !previous.eq_ignore_ascii_case(lease))
        {
            return Err(LoomError::conflict(match previous.as_deref() {
                Some(previous) => format!(
                    "the remote branch '{refname}' is at {previous}, not at the lease {lease}; the push was refused and the remote ref was left unchanged"
                ),
                None => format!(
                    "the remote branch '{refname}' does not exist, so the lease {lease} cannot match; the push was refused and the remote ref was left unchanged"
                ),
            }));
        }
        let (commits, fast_forward) = match previous.as_deref() {
            Some(previous) => {
                let commits = self.landed_commits(
                    &repository,
                    previous,
                    revision,
                    &refname,
                    token,
                    deadline,
                )?;
                let previous_oid = remote_revision_oid(previous, &refname)?;
                // The range above is materialised, so the previous revision is
                // readable here. A rewritten history is a legitimate lease push,
                // which is exactly the report that says the update is not a
                // fast-forward.
                let fast_forward = revision == previous_oid
                    || repository
                        .graph_descendant_of(revision, previous_oid)
                        .map_err(|error| {
                            git_error(
                                &format!(
                                    "could not verify that the pushed revision {revision} descends from the previous remote revision {previous} of '{refname}'"
                                ),
                                error,
                            )
                        })?;
                (Some(commits), Some(fast_forward))
            }
            None => (None, None),
        };
        if !push.dry_run {
            // Only a verified lease rewrites the ref, so only then is the refspec
            // forced; without one the remote rejects an update that is not a
            // fast-forward. The refspec source is the revision resolved above, so
            // the ref that is updated is the revision the report names.
            let forced = if push.lease.is_some() { "+" } else { "" };
            self.push_refspec(
                &repository,
                &format!("{forced}{revision}:{refname}"),
                "could not push Git branch",
                token,
            )?;
        }
        Ok(PushReport {
            refname,
            previous_revision: previous,
            revision: Some(revision.to_string()),
            commits,
            fast_forward,
            deleted: false,
            dry_run: push.dry_run,
        })
    }

    /// Pushes the local tag `tag` to `refs/tags/<tag>` on the `origin` remote.
    ///
    /// The tag must already exist locally. The pushed value is the tag's own
    /// target object, so an annotated tag is pushed as the tag object and not as
    /// the commit it peels to. The previous remote revision is read on the same
    /// bounded worker as a branch push, and the commit range is counted from the
    /// peeled previous tag to the peeled local tag when both peel. No lease
    /// applies to a tag, so `fast_forward` is `None`. With `dry_run` the same
    /// reads are performed and no ref update is sent.
    pub fn push_tag_authenticated(
        &self,
        tag: &str,
        dry_run: bool,
        token: &str,
        deadline: Duration,
    ) -> Result<PushReport> {
        let refname = format!("refs/tags/{tag}");
        if !git2::Reference::is_valid_name(&refname) {
            return Err(LoomError::invalid_request(format!(
                "'{tag}' is not a valid Git tag name"
            )));
        }
        let repository = self.repository()?;
        let revision = repository
            .find_reference(&refname)
            .map_err(|error| {
                if error.code() == git2::ErrorCode::NotFound {
                    LoomError::not_found("local Git tag", tag)
                } else {
                    git_error("could not look up local Git tag", error)
                }
            })?
            .target()
            .ok_or_else(|| {
                LoomError::invalid_state(format!(
                    "local Git tag '{tag}' does not point to an object"
                ))
            })?;
        let previous = self.remote_ref_revision(&refname, token, deadline)?;
        let commits = match previous.as_deref() {
            Some(previous) => {
                self.materialize_remote_revision(&repository, previous, &refname, token, deadline)?;
                peeled_commit_commits(&repository, previous, revision)?
            }
            None => None,
        };
        if !dry_run {
            self.push_refspec(
                &repository,
                &format!("{revision}:{refname}"),
                "could not push Git tag",
                token,
            )?;
        }
        Ok(PushReport {
            refname,
            previous_revision: previous,
            revision: Some(revision.to_string()),
            commits,
            fast_forward: None,
            deleted: false,
            dry_run,
        })
    }

    /// Deletes the full ref name `refname` from the `origin` remote.
    ///
    /// `refname` must be a valid full ref name. The ref the remote advertises is
    /// read first; a ref the remote does not advertise is reported as
    /// [`ErrorCode::NotFound`] naming the ref, because there is nothing to
    /// delete. The report names the previous revision and holds no new revision.
    /// With `dry_run` the read is performed and the deletion is not.
    pub fn delete_remote_ref_authenticated(
        &self,
        refname: &str,
        dry_run: bool,
        token: &str,
        deadline: Duration,
    ) -> Result<PushReport> {
        if !git2::Reference::is_valid_name(refname) {
            return Err(LoomError::invalid_request(format!(
                "'{refname}' is not a valid full Git ref name to delete"
            )));
        }
        let previous = self
            .remote_ref_revision(refname, token, deadline)?
            .ok_or_else(|| {
                LoomError::new(
                    ErrorCode::NotFound,
                    format!(
                        "the 'origin' remote advertises no ref '{refname}', so there is nothing to delete"
                    ),
                    false,
                )
            })?;
        if !dry_run {
            let repository = self.repository()?;
            self.push_refspec(
                &repository,
                &format!(":{refname}"),
                "could not delete the remote Git ref",
                token,
            )?;
        }
        Ok(PushReport {
            refname: refname.to_owned(),
            previous_revision: Some(previous),
            revision: None,
            commits: None,
            fast_forward: None,
            deleted: true,
            dry_run,
        })
    }

    /// Sends one refspec to the `origin` remote with the push credentials.
    fn push_refspec(
        &self,
        repository: &Repository,
        refspec: &str,
        operation: &str,
        token: &str,
    ) -> Result<()> {
        let mut remote = find_origin_remote(repository)?;
        let token = token.to_owned();
        let mut callbacks = RemoteCallbacks::new();
        callbacks.credentials(move |url, username_from_url, allowed_types| {
            credential_for(url, username_from_url, allowed_types, &token)
        });
        callbacks.push_update_reference(|reference, status| match status {
            Some(status) => Err(git2::Error::from_str(&format!(
                "remote rejected updating {reference}: {status}"
            ))),
            None => Ok(()),
        });
        let mut push_options = PushOptions::new();
        push_options.remote_callbacks(callbacks);
        push_options.proxy_options(remote_proxy_options());
        remote
            .push(&[refspec], Some(&mut push_options))
            .map_err(|error| git_error(operation, error))?;
        Ok(())
    }

    /// Revision the `origin` remote advertises for `refname`, or `None` when the
    /// remote advertises no such ref.
    ///
    /// The read runs on a bounded worker with the credentials of a push and looks
    /// at the refs the remote itself advertised, so a cached
    /// `refs/remotes/origin/*` ref is never used as a stand-in for it.
    fn remote_ref_revision(
        &self,
        refname: &str,
        token: &str,
        deadline: Duration,
    ) -> Result<Option<String>> {
        let root = self.root.clone();
        let refname = refname.to_owned();
        let token = token.to_owned();
        let operation =
            format!("reading the revision the 'origin' remote advertises for '{refname}'");
        bounded_remote_operation(
            "loom-vcs-remote-ref-read",
            &operation,
            deadline,
            move || read_remote_ref(&root, &refname, &token),
        )
    }

    /// Makes a revision the remote advertises readable in this checkout.
    ///
    /// A previous revision the remote advertises but the checkout cannot read is
    /// the case a report matters most in: the remote moved on since this checkout
    /// was cloned, so the range is measured against what the remote really held,
    /// materialised with one bounded fetch into
    /// `refs/remotes/origin/<short name>`.
    fn materialize_remote_revision(
        &self,
        repository: &Repository,
        previous: &str,
        refname: &str,
        token: &str,
        deadline: Duration,
    ) -> Result<()> {
        let previous_oid = remote_revision_oid(previous, refname)?;
        let present = repository
            .odb()
            .map_err(|error| git_error("could not read the repository object database", error))?
            .exists(previous_oid);
        if present {
            return Ok(());
        }
        let root = self.root.clone();
        let refname = refname.to_owned();
        let fetched = previous.to_owned();
        let token = token.to_owned();
        let operation = format!(
            "fetching the revision '{previous}' the 'origin' remote advertises for '{refname}'"
        );
        bounded_remote_operation(
            "loom-vcs-remote-ref-fetch",
            &operation,
            deadline,
            move || fetch_remote_ref(&root, &refname, &fetched, &token),
        )
    }

    /// Commits the pushed branch revision carries that the previous remote
    /// revision did not, which is the range `previous..revision` a push landed.
    fn landed_commits(
        &self,
        repository: &Repository,
        previous: &str,
        revision: Oid,
        refname: &str,
        token: &str,
        deadline: Duration,
    ) -> Result<usize> {
        self.materialize_remote_revision(repository, previous, refname, token, deadline)?;
        let previous_oid = remote_revision_oid(previous, refname)?;
        let previous_commit = repository.find_commit(previous_oid).map_err(|error| {
            git_error(
                &format!(
                    "could not read the previous remote revision {previous} of '{refname}' after fetching it"
                ),
                error,
            )
        })?;
        count_landed_commits(repository, previous_commit.id(), revision)
    }

    /// Lists the refs the `origin` remote itself advertises and, when a local
    /// branch is named, how far it is ahead of and behind the remote head of the
    /// same name.
    ///
    /// The whole read runs on one bounded worker with the credentials of a push,
    /// so a stalled remote delays the caller by at most `deadline`. The heads and
    /// tags come from the remote's advertisement, never from cached
    /// `refs/remotes/origin/*` refs. When `branch` is given and both a local
    /// branch and a remote head of that name exist, that one head is fetched into
    /// `refs/remotes/origin/<branch>` and the tracking report is measured against
    /// it; `ahead` counts the commits the local branch has that the remote head
    /// does not.
    pub fn remote_refs_authenticated(
        &self,
        branch: Option<&str>,
        token: &str,
        deadline: Duration,
    ) -> Result<RemoteRefsReport> {
        let root = self.root.clone();
        let branch = branch.map(str::to_owned);
        let token = token.to_owned();
        bounded_remote_operation(
            "loom-vcs-remote-refs-read",
            "listing the refs the 'origin' remote advertises",
            deadline,
            move || read_remote_refs(&root, branch.as_deref(), &token),
        )
    }

    /// Fast-forwards the currently checked-out local branch to `target_commit`.
    ///
    /// The parent checkout must be clean, attached to a local branch, and at
    /// `expected_head`. The target must descend from that expected revision.
    /// Checkout uses Git's safe strategy; if checkout or the ref update fails,
    /// the resulting checkout state is preserved for inspection and recovery.
    pub fn advance_clean_head(&self, expected_head: Oid, target_commit: Oid) -> Result<Oid> {
        let repository = self.repository()?;
        if repository.state() != git2::RepositoryState::Clean {
            return Err(LoomError::invalid_state(
                "cannot fast-forward while another Git operation is in progress",
            ));
        }

        let head = repository
            .head()
            .map_err(|error| git_error("could not read parent Git HEAD", error))?;
        if !head.is_branch() {
            return Err(LoomError::invalid_state(
                "cannot fast-forward a detached or non-local Git HEAD",
            ));
        }
        let branch_refname = head
            .name()
            .map_err(|error| git_error("could not read the parent Git branch name", error))?;
        let head_target = head.target().ok_or_else(|| {
            LoomError::invalid_state("the checked-out Git branch does not point to a commit")
        })?;
        if head_target != expected_head {
            return Err(LoomError::conflict(format!(
                "parent Git HEAD changed: expected {expected_head}, found {head_target}"
            )));
        }

        let blocking = blocking_parent_checkout_paths(&repository)?;
        if !blocking.is_empty() {
            return Err(LoomError::conflict(format!(
                "cannot fast-forward a parent Git checkout with staged, modified, untracked, or unreadable files: {}",
                blocking.join(", ")
            )));
        }

        let target = repository
            .find_commit(target_commit)
            .map_err(|error| git_error("could not resolve fast-forward target commit", error))?;
        if target_commit != expected_head
            && !repository
                .graph_descendant_of(target_commit, expected_head)
                .map_err(|error| git_error("could not verify fast-forward ancestry", error))?
        {
            return Err(LoomError::conflict(format!(
                "target commit {target_commit} is not a descendant of expected parent HEAD {expected_head}"
            )));
        }
        if target_commit == expected_head {
            return Ok(expected_head);
        }

        let mut transaction = repository
            .transaction()
            .map_err(|error| git_error("could not start parent branch update", error))?;
        transaction
            .lock_ref(branch_refname)
            .map_err(|error| git_error("could not lock parent branch for fast-forward", error))?;
        let locked_target = repository
            .find_reference(branch_refname)
            .map_err(|error| git_error("could not re-read locked parent branch", error))?
            .target()
            .ok_or_else(|| LoomError::invalid_state("locked parent branch has no target commit"))?;
        if locked_target != expected_head {
            return Err(LoomError::conflict(format!(
                "parent Git branch changed before fast-forward: expected {expected_head}, found {locked_target}"
            )));
        }

        let mut checkout = CheckoutBuilder::new();
        checkout.safe().update_index(true);
        if let Err(error) = repository.checkout_tree(target.as_object(), Some(&mut checkout)) {
            return Err(git_error(
                &format!(
                    "safe checkout of fast-forward target {target_commit} failed; parent branch remains at {expected_head} and checkout state was preserved"
                ),
                error,
            ));
        }

        let checked_out_branch_target = repository
            .find_reference(branch_refname)
            .map_err(|error| {
                git_error(
                    "could not verify parent branch after checkout; checkout state was preserved",
                    error,
                )
            })?
            .target()
            .ok_or_else(|| {
                LoomError::invalid_state(
                    "parent branch lost its target after checkout; checkout state was preserved",
                )
            })?;
        if checked_out_branch_target != expected_head {
            return Err(LoomError::conflict(format!(
                "parent branch changed during fast-forward checkout: expected {expected_head}, found {checked_out_branch_target}; checkout state was preserved"
            )));
        }

        transaction
            .set_target(
                branch_refname,
                target_commit,
                None,
                "loom: fast-forward parent worktree",
            )
            .map_err(|error| {
                git_error(
                    &format!(
                        "could not update parent branch to {target_commit}; checkout state was preserved for recovery"
                    ),
                    error,
                )
            })?;
        transaction.commit().map_err(|error| {
            git_error(
                &format!(
                    "could not commit parent branch update to {target_commit}; checkout state was preserved for recovery"
                ),
                error,
            )
        })?;

        Ok(target_commit)
    }

    /// String-based wrapper for callers that persist Git revisions as text.
    pub fn advance_clean_head_revisions(
        &self,
        expected_head: &str,
        target_commit: &str,
    ) -> Result<String> {
        let expected_head_oid = Oid::from_str(expected_head).map_err(|error| {
            LoomError::invalid_request(format!(
                "invalid expected parent Git revision '{expected_head}': {error}"
            ))
        })?;
        let target_commit_oid = Oid::from_str(target_commit).map_err(|error| {
            LoomError::invalid_request(format!(
                "invalid target Git revision '{target_commit}': {error}"
            ))
        })?;
        self.advance_clean_head(expected_head_oid, target_commit_oid)
            .map(|revision| revision.to_string())
    }
}
