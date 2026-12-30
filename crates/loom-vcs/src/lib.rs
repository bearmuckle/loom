use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

use git2::{
    BranchType, Cred, DiffFormat, DiffOptions, Direction, FetchOptions, MergeOptions, Oid,
    ProxyOptions, PushOptions, RemoteCallbacks, Repository, RepositoryState, Signature, Status,
    StatusOptions, WorktreeAddOptions, WorktreeLockStatus, WorktreePruneOptions,
    build::{CheckoutBuilder, RepoBuilder},
};
use loom_core::{ErrorCode, LoomError, Result, Timestamp};
pub use loom_core::{
    GitBranch, GitDiff, GitDiffHunk, GitDiffLine, GitDiffLineKind, GitFileStatus,
    GitFileStatusKind, GitLocalState, GitRepositoryStatus, GitRevisionChangeKind, GitRevisionDiff,
    GitRevisionFileDiff, GitRevisionFileStat, GitUnpushedBranch,
};

#[derive(Clone, Debug)]
pub struct GitService {
    root: PathBuf,
}

/// Outcome of integrating a reviewed child revision into a parent checkout.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MergeIntegrationOutcome {
    /// The parent checkout already contains the child revision.
    AlreadyPresent,
    /// The child revision was integrated by fast-forward.
    FastForward(Oid),
    /// The child revision was integrated with a two-parent merge commit.
    Merged(Oid),
    /// The parent and child conflict; no branch, index, or working tree change
    /// was made and the conflicting paths are reported.
    Conflicted(Vec<String>),
}

/// Outcome of replaying a checkout's own commits onto another revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RebaseIntegrationOutcome {
    /// The own commits were replayed and the checked-out branch now points at
    /// the replayed tip. The tip is the target itself when every replayed
    /// commit had no change left to apply.
    Rebased(Oid),
    /// The own commits include a merge, so replaying them would drop that
    /// merge's resolution; the caller must integrate with a merge instead.
    MergeRequired,
    /// A replayed change does not apply cleanly; the branch, index, and
    /// working tree are untouched and the conflicting paths are reported.
    Conflicted(Vec<String>),
}

/// Deadline applied by callers that have no tighter requirement for a bounded
/// remote refresh.
pub const DEFAULT_REMOTE_REFRESH_DEADLINE: Duration = Duration::from_secs(30);

/// Most commits one patch-identity comparison examines, so a caller that runs
/// the comparison on every turn stays bounded.
pub const MAX_PATCH_ID_COMMITS: usize = 512;

/// Most paths one change-containment comparison examines.
pub const MAX_CHANGE_CARRY_PATHS: usize = 4096;

/// One commit of a range together with the identity of the change it
/// introduces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitCommitPatch {
    /// The commit the identity belongs to.
    pub revision: String,
    /// The commit's subject line, so a review can name the work without
    /// rendering its patch.
    pub summary: String,
    /// Identity of the change this commit introduces. It is comparable only
    /// with identities computed by this crate, never with a persisted value.
    pub patch_id: u64,
}

/// The result of comparing one revision with the change another commit range
/// introduces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitChangeCarry {
    /// Paths the change touches, sorted.
    pub changed_paths: Vec<String>,
    /// Paths whose resulting content at the compared revision differs from the
    /// content the change gives them.
    pub mismatched_paths: Vec<String>,
}

impl GitChangeCarry {
    /// Whether the compared revision holds the whole change. A change that
    /// touches no path is not carried by anything, so it never counts.
    pub fn is_carried(&self) -> bool {
        !self.changed_paths.is_empty() && self.mismatched_paths.is_empty()
    }
}

/// How [`GitService::review_diff_from_revision`] renders a change.
pub struct GitReviewDiffRequest<'a> {
    /// Paths to limit the render to. Empty means every changed path.
    pub paths: &'a [String],
    /// Unified context lines around each change.
    pub context: u32,
    /// Byte budget for one file's patch.
    pub max_bytes_per_file: usize,
    /// Byte budget for every included patch together. Each truncation marker
    /// is one extra line, so the rendered patches stay within this budget and
    /// the markers add a bounded line per truncated file.
    pub max_total_bytes: usize,
}

/// Outcome of [`GitService::create_mirror`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MirrorCreation {
    /// This call cloned the mirror from the source it was given, so the
    /// mirror's heads are the source's heads as of that clone.
    Created,
    /// A mirror already existed at the requested path and was left untouched:
    /// this call performed no clone and therefore knows nothing new about the
    /// mirror's contents.
    Existing,
}

/// How far one local revision is ahead of and behind the default branch a
/// remote fetch resolved.
///
/// `default_branch_revision` is the tip that the fetch performed for this
/// report resolved, so the report is a statement about `fetched_at` and never
/// about a cached `refs/remotes/origin/*` ref. A caller that needs to decide
/// whether a checkout is current can therefore trust the answer without
/// fetching again itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteRefreshReport {
    /// Remote that was fetched; currently always `origin`.
    pub remote: String,
    /// Default branch name the fetch resolved for that remote.
    pub default_branch: String,
    /// Tip of the default branch as resolved by that fetch.
    pub default_branch_revision: String,
    /// Local revision the drift was measured against.
    pub local_revision: String,
    /// Commits the local revision has that the default branch does not.
    pub ahead: usize,
    /// Commits the default branch has that the local revision does not.
    pub behind: usize,
    /// When the fetch behind this report finished.
    pub fetched_at: Timestamp,
}

/// One push request against the `origin` remote.
///
/// `remote_branch` names the remote ref to update when it differs from the
/// local branch name. `lease` turns the update into a force-with-lease rewrite
/// of the target ref. `dry_run` performs every read a push performs and reports
/// what it would change without sending a ref update.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BranchPush<'a> {
    /// Local branch whose tip is pushed.
    pub branch: &'a str,
    /// Remote branch to update; the local branch name when omitted.
    pub remote_branch: Option<&'a str>,
    /// Revision the caller believes the remote ref is at. Supplying it asks for
    /// a force-with-lease rewrite instead of a fast-forward-only push.
    pub lease: Option<&'a str>,
    /// Report the update without performing it.
    pub dry_run: bool,
}

/// What one push or one remote ref deletion did to the `origin` remote.
///
/// Every field describes the update this call performed or would perform,
/// never what a cached `refs/remotes/origin/*` ref says afterwards:
/// `previous_revision` comes from the refs the remote itself advertised, so a
/// checkout that has been idle for hours cannot report a stale revision as the
/// one it replaced.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PushReport {
    /// Full ref name the call updated, deleted, or would update, such as
    /// `refs/heads/loom/topic` or `refs/tags/v1`.
    pub refname: String,
    /// Revision the remote ref held before this call, or `None` when the remote
    /// advertised no such ref, so the push created it.
    pub previous_revision: Option<String>,
    /// Revision the pushed ref points at once the push succeeded, or `None` for
    /// a delete, which leaves no revision behind.
    pub revision: Option<String>,
    /// Commits `revision` carries that `previous_revision` did not, counted over
    /// the range `previous_revision..revision`. `None` exactly when there is no
    /// previous revision (a ref that did not exist has no previous side of the
    /// range to count from), when the previous side cannot be counted, or for a
    /// delete.
    pub commits: Option<usize>,
    /// Whether the pushed tip equals or descends from the previous remote
    /// revision. `Some` only for a branch push that has a previous remote
    /// revision: a new ref, a tag push, and a delete have no fast-forward
    /// question to answer.
    pub fast_forward: Option<bool>,
    /// Whether this call deleted the ref.
    pub deleted: bool,
    /// Whether this call reported the change without performing it.
    pub dry_run: bool,
}

/// One ref the `origin` remote advertises.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteRef {
    /// Full ref name, such as `refs/heads/main` or `refs/tags/v1`.
    pub refname: String,
    /// Revision the remote advertises for that ref.
    pub revision: String,
}

/// How far one local branch is ahead of and behind the head of the same name on
/// the `origin` remote, as resolved by a fetch performed for the report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteBranchTracking {
    /// Branch name, which is both the local branch and the remote head name.
    pub branch: String,
    /// Tip of the local branch.
    pub local_revision: String,
    /// Tip of the remote head, as resolved by that fetch.
    pub remote_revision: String,
    /// Commits the local branch has that the remote head does not.
    pub ahead: usize,
    /// Commits the remote head has that the local branch does not.
    pub behind: usize,
}

/// The refs the `origin` remote advertises, plus tracking for one local branch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteRefsReport {
    /// Remote that was read; currently always `origin`.
    pub remote: String,
    /// Heads the remote advertises, sorted by ref name.
    pub heads: Vec<RemoteRef>,
    /// Tags the remote advertises, sorted by ref name, without peeled entries.
    pub tags: Vec<RemoteRef>,
    /// Ahead/behind of the requested local branch against the remote head of the
    /// same name, when both exist.
    pub tracking: Option<RemoteBranchTracking>,
}

impl GitService {
    pub fn clone_from(
        source: impl AsRef<str>,
        destination: impl AsRef<Path>,
        revision: Option<&str>,
    ) -> Result<Self> {
        Self::clone_from_authenticated(source, destination, revision, None)
    }

    pub fn clone_from_authenticated(
        source: impl AsRef<str>,
        destination: impl AsRef<Path>,
        revision: Option<&str>,
        token: Option<&str>,
    ) -> Result<Self> {
        let destination = destination.as_ref();
        if destination.exists() {
            return Err(LoomError::conflict(format!(
                "repository checkout destination '{}' already exists",
                destination.display()
            )));
        }
        let mut fetch_options = FetchOptions::new();
        if let Some(token) = token {
            let token = token.to_owned();
            let mut callbacks = RemoteCallbacks::new();
            callbacks.credentials(move |url, username_from_url, allowed_types| {
                credential_for(url, username_from_url, allowed_types, &token)
            });
            fetch_options.remote_callbacks(callbacks);
        }
        fetch_options.proxy_options(remote_proxy_options());
        let mut builder = RepoBuilder::new();
        builder.fetch_options(fetch_options);
        let repository = builder
            .clone(source.as_ref(), destination)
            .map_err(|error| git_error("could not clone repository", error))?;
        Self::checkout_cloned_revision(&repository, revision)?;
        Self::open(destination)
    }

    /// Clones a working checkout from a local repository (typically a node's
    /// cached mirror) without any network access, then points `origin` back at
    /// the canonical `origin_url` so pushes and pulls still target the host.
    pub fn clone_from_local(
        source: impl AsRef<Path>,
        destination: impl AsRef<Path>,
        revision: Option<&str>,
        origin_url: &str,
    ) -> Result<Self> {
        let destination = destination.as_ref();
        if destination.exists() {
            return Err(LoomError::conflict(format!(
                "repository checkout destination '{}' already exists",
                destination.display()
            )));
        }
        let source = source.as_ref().to_str().ok_or_else(|| {
            LoomError::invalid_request("local repository mirror path is not valid UTF-8")
        })?;
        let repository = Repository::clone(source, destination)
            .map_err(|error| git_error("could not clone local repository cache", error))?;
        set_origin_url(&repository, origin_url)?;
        Self::checkout_cloned_revision(&repository, revision)?;
        Self::open(destination)
    }

    /// Creates a bare mirror of a local checkout at `mirror`, used as the node
    /// cache that later sessions can clone from. The mirror's `origin` points
    /// at `origin_url` so its identity matches the remote repository.
    ///
    /// A mirror that already exists is left exactly as it is, and the returned
    /// [`MirrorCreation::Existing`] says so: this call then knows nothing about
    /// how old the mirror's heads are, and a caller that records freshness must
    /// not treat the result as a fresh clone.
    pub fn create_mirror(
        source: impl AsRef<Path>,
        mirror: impl AsRef<Path>,
        origin_url: &str,
    ) -> Result<MirrorCreation> {
        let mirror = mirror.as_ref();
        if mirror.exists() {
            return Ok(MirrorCreation::Existing);
        }
        if let Some(parent) = mirror.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                LoomError::new(
                    ErrorCode::WorkspaceAccessDenied,
                    format!("could not create repository mirror parent: {error}"),
                    false,
                )
            })?;
        }
        let source = source.as_ref().to_str().ok_or_else(|| {
            LoomError::invalid_request("repository checkout path is not valid UTF-8")
        })?;
        let mut builder = RepoBuilder::new();
        builder.bare(true);
        let repository = builder
            .clone(source, mirror)
            .map_err(|error| git_error("could not create repository mirror", error))?;
        set_origin_url(&repository, origin_url)?;
        Ok(MirrorCreation::Created)
    }

    /// Fetches `origin` into a bare mirror and moves the mirror's own heads to
    /// the tips that fetch resolved.
    ///
    /// A checkout cloned from a mirror takes its `refs/remotes/origin/*` from
    /// the mirror's `refs/heads/*`, so a mirror that is only fetched leaves
    /// those frozen at the clone it was created from and every later checkout
    /// starts from that tip. This call therefore runs the bounded fetch of
    /// [`Self::refresh_origin_default_branch`] (the same worker thread, deadline,
    /// credentials and report) and then advances the mirror's heads locally to
    /// the fetched remote-tracking tips, which costs no network access.
    ///
    /// The mirror must be bare: its heads are moved with a forced reference
    /// update, which is only safe when nothing is checked out.
    pub fn refresh_mirror_heads(
        &self,
        token: Option<&str>,
        deadline: Duration,
    ) -> Result<RemoteRefreshReport> {
        if !self.repository()?.is_bare() {
            return Err(LoomError::invalid_request(
                "refreshing mirror heads requires a bare repository",
            ));
        }
        let report = self.refresh_origin_default_branch(None, token, deadline)?;
        self.advance_mirror_heads()?;
        Ok(report)
    }

    /// Points every head a mirror holds a fetched `origin` tip for at that tip.
    ///
    /// Returns how many heads were advanced. Symbolic remote refs, such as
    /// `refs/remotes/origin/HEAD`, are skipped because they hold no tip of their
    /// own.
    fn advance_mirror_heads(&self) -> Result<usize> {
        let repository = self.repository()?;
        let mut fetched = Vec::new();
        let references = repository
            .references_glob("refs/remotes/origin/*")
            .map_err(|error| git_error("could not list the fetched remote refs", error))?;
        for reference in references {
            let reference = reference
                .map_err(|error| git_error("could not read a fetched remote ref", error))?;
            let name = reference.name().ok().and_then(strip_origin_prefix);
            if let (Some(name), Some(target)) = (name, reference.target()) {
                fetched.push((name.to_owned(), target));
            }
        }
        let advanced = fetched.len();
        for (name, target) in fetched {
            repository
                .reference(
                    &format!("refs/heads/{name}"),
                    target,
                    true,
                    "loom mirror refresh",
                )
                .map_err(|error| {
                    git_error(
                        &format!("could not advance the mirror branch '{name}'"),
                        error,
                    )
                })?;
        }
        Ok(advanced)
    }

    /// Whether `revision` resolves in this repository, either directly or as
    /// `refs/remotes/origin/<revision>`.
    ///
    /// This is the resolution [`Self::checkout_cloned_revision`] performs, so a
    /// caller can tell before cloning whether the source it is about to clone
    /// from can satisfy a requested revision.
    pub fn resolves_revision(&self, revision: &str) -> bool {
        let Ok(repository) = self.repository() else {
            return false;
        };
        repository.revparse_single(revision).is_ok()
            || repository
                .revparse_single(&format!("refs/remotes/origin/{revision}"))
                .is_ok()
    }

    fn checkout_cloned_revision(repository: &Repository, revision: Option<&str>) -> Result<()> {
        if let Some(revision) = revision {
            let object = repository
                .revparse_single(revision)
                .or_else(|_| repository.revparse_single(&format!("refs/remotes/origin/{revision}")))
                .map_err(|error| {
                    git_error(
                        &format!("could not resolve requested repository revision '{revision}'"),
                        error,
                    )
                })?;
            let commit = object.peel_to_commit().map_err(|error| {
                git_error("requested repository revision is not a commit", error)
            })?;
            repository
                .checkout_tree(commit.as_object(), None)
                .map_err(|error| git_error("could not check out requested revision", error))?;
            repository
                .set_head_detached(commit.id())
                .map_err(|error| git_error("could not set detached repository head", error))?;
        }
        Ok(())
    }

    pub fn init(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        if !root.is_dir() {
            return Err(LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("Git root '{}' is not a directory", root.display()),
                false,
            ));
        }
        let root = fs::canonicalize(&root).map_err(|error| {
            LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("could not resolve Git root '{}': {error}", root.display()),
                false,
            )
        })?;
        Repository::init(&root).map_err(|error| git_error("could not initialize Git", error))?;
        Self::open(root)
    }

    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let requested = root.into();
        if !requested.is_dir() {
            return Err(LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("Git root '{}' is not a directory", requested.display()),
                false,
            ));
        }
        let root = fs::canonicalize(&requested).map_err(|error| {
            LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!(
                    "could not resolve Git root '{}': {error}",
                    requested.display()
                ),
                false,
            )
        })?;
        Repository::open(&root)
            .map_err(|error| git_error("could not open Git repository", error))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The repository's effective commit identity (`user.name`/`user.email`),
    /// including any inherited global or system configuration.
    ///
    /// Returns `None` when either half is unset or blank, because Git cannot
    /// create a commit without both.
    pub fn configured_identity(&self) -> Result<Option<(String, String)>> {
        let repository = self.repository()?;
        let name = repository
            .config()
            .and_then(|config| config.get_string("user.name"))
            .ok()
            .filter(|value| !value.trim().is_empty());
        let email = repository
            .config()
            .and_then(|config| config.get_string("user.email"))
            .ok()
            .filter(|value| !value.trim().is_empty());
        Ok(match (name, email) {
            (Some(name), Some(email)) => Some((name, email)),
            _ => None,
        })
    }

    /// Sets the repository-local commit identity so commits created in this
    /// checkout are attributed to `name`/`email` instead of whatever the host
    /// environment happens to provide.
    pub fn set_identity(&self, name: &str, email: &str) -> Result<()> {
        if name.trim().is_empty() || email.trim().is_empty() {
            return Err(LoomError::invalid_request(
                "commit identity name and email must not be empty",
            ));
        }
        let repository = self.repository()?;
        let mut config = repository
            .config()
            .map_err(|error| git_error("could not read Git configuration", error))?;
        config
            .set_str("user.name", name)
            .and_then(|()| config.set_str("user.email", email))
            .map_err(|error| git_error("could not set the repository commit identity", error))
    }

    pub fn status(&self) -> Result<GitRepositoryStatus> {
        let repository = self.repository()?;
        let branch = repository
            .head()
            .ok()
            .and_then(|head| head.shorthand().ok().map(str::to_owned));
        let head = repository
            .head()
            .ok()
            .and_then(|head| head.target())
            .map(|oid| oid.to_string());
        let mut options = StatusOptions::new();
        options
            .include_untracked(true)
            .recurse_untracked_dirs(true)
            .renames_head_to_index(true)
            .renames_index_to_workdir(true);
        let statuses = repository
            .statuses(Some(&mut options))
            .map_err(|error| git_error("could not read Git status", error))?;
        let index_counts = count_diff_lines(&repository, true)?;
        let worktree_counts = count_diff_lines(&repository, false)?;
        let mut files = Vec::new();
        for entry in &statuses {
            let status = entry.status();
            let path = entry
                .path()
                .map_err(|error| git_error("Git status contained invalid UTF-8", error))?
                .to_owned();
            let original_path = entry
                .head_to_index()
                .or_else(|| entry.index_to_workdir())
                .and_then(|delta| delta.old_file().path())
                .filter(|old_path| *old_path != Path::new(&path))
                .map(|old_path| old_path.to_string_lossy().replace('\\', "/"));
            files.push(GitFileStatus {
                index_additions: index_counts.get(&path).map_or(0, |counts| counts.0),
                index_deletions: index_counts.get(&path).map_or(0, |counts| counts.1),
                worktree_additions: worktree_counts.get(&path).map_or(0, |counts| counts.0),
                worktree_deletions: worktree_counts.get(&path).map_or(0, |counts| counts.1),
                path,
                original_path,
                index: status_kind(status, true),
                worktree: status_kind(status, false),
                conflicted: status.is_conflicted(),
            });
        }
        let conflicts = files
            .iter()
            .filter(|file| file.conflicted)
            .map(|file| file.path.clone())
            .collect::<Vec<_>>();
        Ok(GitRepositoryStatus {
            root: self.root.display().to_string(),
            branch,
            head,
            clean: files.is_empty(),
            files,
            conflicts,
            captured_at: Timestamp::now(),
        })
    }

    pub fn diff(&self, path: Option<&str>, staged: bool) -> Result<GitDiff> {
        self.render_diff(path, staged, None)
    }

    /// Renders a diff bounded to `max_bytes`.
    ///
    /// The bound keeps whole lines and ends on a line boundary. Where it cuts
    /// through a hunk, that hunk declares the lines it actually carries, so a
    /// bounded render stays a valid patch and `hunks` describes exactly what
    /// `patch` contains.
    pub fn diff_limited(
        &self,
        path: Option<&str>,
        staged: bool,
        max_bytes: usize,
    ) -> Result<GitDiff> {
        self.render_diff(path, staged, Some(max_bytes))
    }

    fn render_diff(
        &self,
        path: Option<&str>,
        staged: bool,
        max_bytes: Option<usize>,
    ) -> Result<GitDiff> {
        let normalized = path.map(|path| self.validate_path(path)).transpose()?;
        let repository = self.repository()?;
        let mut options = DiffOptions::new();
        options
            .include_untracked(true)
            .recurse_untracked_dirs(true)
            .show_untracked_content(true);
        if let Some(path) = normalized.as_deref() {
            options
                .pathspec(path)
                .map_err(|error| git_error("could not configure Git diff pathspec", error))?;
        }
        let diff = if staged {
            let head = repository
                .head()
                .ok()
                .and_then(|head| head.peel_to_tree().ok());
            repository
                .diff_tree_to_index(head.as_ref(), None, Some(&mut options))
                .map_err(|error| git_error("could not create staged Git diff", error))?
        } else {
            repository
                .diff_index_to_workdir(None, Some(&mut options))
                .map_err(|error| git_error("could not create Git diff", error))?
        };
        render_git_diff(diff, normalized, staged, max_bytes)
    }

    /// Compares a base commit with the current index and working tree.
    ///
    /// The output is a bounded prefix of the rendered patch and hunks. A line
    /// that would exceed `max_bytes` is omitted whole and marks the result as
    /// truncated. `staged` is false because the result combines staged and
    /// unstaged changes relative to the requested base revision.
    pub fn diff_from_revision(&self, base_revision: &str, max_bytes: usize) -> Result<GitDiff> {
        let base_oid = Oid::from_str(base_revision).map_err(|error| {
            LoomError::invalid_request(format!(
                "invalid Git base revision '{base_revision}': {error}"
            ))
        })?;
        let repository = self.repository()?;
        let base = repository
            .find_commit(base_oid)
            .map_err(|error| git_error("could not resolve Git diff base commit", error))?;
        let tree = base
            .tree()
            .map_err(|error| git_error("could not read Git diff base tree", error))?;
        let mut options = DiffOptions::new();
        options
            .include_untracked(true)
            .recurse_untracked_dirs(true)
            .show_untracked_content(true);
        let diff = repository
            .diff_tree_to_workdir_with_index(Some(&tree), Some(&mut options))
            .map_err(|error| git_error("could not create Git diff from base revision", error))?;
        render_git_diff(diff, None, false, Some(max_bytes))
    }

    /// Summarises the change between a base commit and the current index and
    /// working tree: one entry per path with its kind of change and line
    /// counts, and no patch body.
    ///
    /// The entry order is the render order of the underlying diff, so a caller
    /// that also renders patches sees the same paths in the same order.
    pub fn review_stat_from_revision(
        &self,
        base_revision: &str,
    ) -> Result<Vec<GitRevisionFileStat>> {
        let base_oid = Oid::from_str(base_revision).map_err(|error| {
            LoomError::invalid_request(format!(
                "invalid Git base revision '{base_revision}': {error}"
            ))
        })?;
        let repository = self.repository()?;
        let base = repository
            .find_commit(base_oid)
            .map_err(|error| git_error("could not resolve Git stat base commit", error))?;
        let tree = base
            .tree()
            .map_err(|error| git_error("could not read Git stat base tree", error))?;
        let mut options = DiffOptions::new();
        options
            .include_untracked(true)
            .recurse_untracked_dirs(true)
            .show_untracked_content(true);
        let mut diff = repository
            .diff_tree_to_workdir_with_index(Some(&tree), Some(&mut options))
            .map_err(|error| git_error("could not create Git stat from base revision", error))?;
        detect_review_renames(&mut diff)?;
        let mut stats = Vec::new();
        for index in 0..diff.deltas().len() {
            let Some(delta) = diff.get_delta(index) else {
                continue;
            };
            let Some((path, original_path, change)) = review_change(&delta) else {
                continue;
            };
            let binary = delta.old_file().is_binary() || delta.new_file().is_binary();
            let (additions, deletions) =
                match git2::Patch::from_diff(&diff, index).map_err(|error| {
                    git_error("could not read a Git patch for its line counts", error)
                })? {
                    Some(patch) => {
                        let (_, additions, deletions) = patch
                            .line_stats()
                            .map_err(|error| git_error("could not count Git patch lines", error))?;
                        (
                            u32::try_from(additions).unwrap_or(u32::MAX),
                            u32::try_from(deletions).unwrap_or(u32::MAX),
                        )
                    }
                    None => (0, 0),
                };
            stats.push(GitRevisionFileStat {
                path,
                original_path,
                change,
                additions,
                deletions,
                binary,
            });
        }
        Ok(stats)
    }

    /// Renders a bounded patch of the change between a base commit and the
    /// current index and working tree.
    ///
    /// `request.paths` limits the render to those paths, `context` sets the
    /// unified context, and the two byte budgets cut both one file and the
    /// whole render at a line boundary. A cut file ends with a line saying it
    /// was cut and how to read the rest, and the result lists every truncated
    /// path apart, so no truncation is silent.
    pub fn review_diff_from_revision(
        &self,
        base_revision: &str,
        request: &GitReviewDiffRequest<'_>,
    ) -> Result<GitRevisionDiff> {
        let base_oid = Oid::from_str(base_revision).map_err(|error| {
            LoomError::invalid_request(format!(
                "invalid Git base revision '{base_revision}': {error}"
            ))
        })?;
        let repository = self.repository()?;
        let base = repository
            .find_commit(base_oid)
            .map_err(|error| git_error("could not resolve Git review base commit", error))?;
        let tree = base
            .tree()
            .map_err(|error| git_error("could not read Git review base tree", error))?;
        let mut options = DiffOptions::new();
        options
            .include_untracked(true)
            .recurse_untracked_dirs(true)
            .show_untracked_content(true)
            .context_lines(request.context);
        for path in request.paths {
            options
                .pathspec(self.validate_path(path)?)
                .map_err(|error| git_error("could not configure Git diff pathspec", error))?;
        }
        let mut diff = repository
            .diff_tree_to_workdir_with_index(Some(&tree), Some(&mut options))
            .map_err(|error| git_error("could not create Git review from base revision", error))?;
        detect_review_renames(&mut diff)?;
        let mut rendered = GitRevisionDiff::default();
        let mut used = 0usize;
        for index in 0..diff.deltas().len() {
            let Some(delta) = diff.get_delta(index) else {
                continue;
            };
            let Some((path, _, _)) = review_change(&delta) else {
                continue;
            };
            let remaining = request.max_total_bytes.saturating_sub(used);
            if remaining == 0 {
                rendered.omitted_paths.push(path);
                continue;
            }
            let binary = delta.old_file().is_binary() || delta.new_file().is_binary();
            let patch = git2::Patch::from_diff(&diff, index)
                .map_err(|error| git_error("could not read a Git patch for review", error))?;
            let (additions, deletions, full) = match patch {
                Some(mut patch) => {
                    let (_, additions, deletions) = patch
                        .line_stats()
                        .map_err(|error| git_error("could not count Git patch lines", error))?;
                    let buffer = patch
                        .to_buf()
                        .map_err(|error| git_error("could not render a Git patch", error))?;
                    (
                        u32::try_from(additions).unwrap_or(u32::MAX),
                        u32::try_from(deletions).unwrap_or(u32::MAX),
                        String::from_utf8_lossy(buffer.as_ref()).into_owned(),
                    )
                }
                None => (
                    0,
                    0,
                    format!(
                        "Binary file {path} differs; read_child_file cannot show its content\n"
                    ),
                ),
            };
            let limit = request.max_bytes_per_file.min(remaining);
            let (text, truncated) = bound_patch_text(&full, limit, &path);
            if truncated {
                rendered.truncated_paths.push(path.clone());
            }
            used += text.len();
            rendered.files.push(GitRevisionFileDiff {
                path,
                patch: text,
                binary,
                truncated,
                additions,
                deletions,
            });
        }
        Ok(rendered)
    }

    pub fn branches(&self) -> Result<Vec<GitBranch>> {
        let repository = self.repository()?;
        let branches = repository
            .branches(Some(BranchType::Local))
            .map_err(|error| git_error("could not list Git branches", error))?;
        let mut result = Vec::new();
        for branch in branches {
            let (branch, _) =
                branch.map_err(|error| git_error("could not read Git branch", error))?;
            let name = branch
                .name()
                .map_err(|error| git_error("Git branch contained invalid UTF-8", error))?
                .to_owned();
            if name.is_empty() {
                continue;
            }
            let upstream = branch
                .upstream()
                .ok()
                .and_then(|upstream| upstream.name().ok().map(str::to_owned));
            result.push(GitBranch {
                name,
                current: branch.is_head(),
                upstream,
            });
        }
        Ok(result)
    }

    pub fn current_branch(&self) -> Result<Option<String>> {
        Ok(self
            .repository()?
            .head()
            .ok()
            .filter(|head| head.is_branch())
            .and_then(|head| head.shorthand().ok().map(str::to_owned)))
    }

    /// Reports what exists only in this checkout: uncommitted files, and
    /// commits on local branches (or a detached `HEAD`) that no remote-tracking
    /// ref contains. It reads local refs only and never contacts a remote, so
    /// a remote that moved on is not seen; the answer is what a fresh clone of
    /// the last fetched remote state would lose.
    pub fn local_state(&self) -> Result<GitLocalState> {
        let repository = self.repository()?;
        let mut options = StatusOptions::new();
        options.include_untracked(true).recurse_untracked_dirs(true);
        let uncommitted = repository
            .statuses(Some(&mut options))
            .map_err(|error| git_error("could not read Git status", error))?
            .iter()
            .filter(|entry| !entry.status().contains(Status::IGNORED))
            .count();
        let has_remote = !repository
            .remotes()
            .map_err(|error| git_error("could not list Git remotes", error))?
            .is_empty();
        let unpushed_commits = |tip: Oid| -> Result<u32> {
            let mut walk = repository
                .revwalk()
                .map_err(|error| git_error("could not walk Git history", error))?;
            walk.push(tip)
                .map_err(|error| git_error("could not walk Git history", error))?;
            // A repository without remote-tracking refs has nothing to hide.
            let _ = walk.hide_glob("refs/remotes/*");
            Ok(u32::try_from(walk.count()).unwrap_or(u32::MAX))
        };
        let mut unpushed = Vec::new();
        let branches = repository
            .branches(Some(BranchType::Local))
            .map_err(|error| git_error("could not list Git branches", error))?;
        for branch in branches {
            let (branch, _) =
                branch.map_err(|error| git_error("could not read a Git branch", error))?;
            let Some(tip) = branch.get().target() else {
                continue;
            };
            let commits = unpushed_commits(tip)?;
            if commits > 0 {
                unpushed.push(GitUnpushedBranch {
                    branch: branch.name().ok().unwrap_or("(unnamed)").to_owned(),
                    commits,
                    has_upstream: branch.upstream().is_ok(),
                });
            }
        }
        if repository.head_detached().unwrap_or(false)
            && let Some(tip) = repository.head().ok().and_then(|head| head.target())
        {
            let commits = unpushed_commits(tip)?;
            if commits > 0 {
                unpushed.push(GitUnpushedBranch {
                    branch: "(detached HEAD)".to_owned(),
                    commits,
                    has_upstream: false,
                });
            }
        }
        unpushed.sort_by(|left, right| left.branch.cmp(&right.branch));
        Ok(GitLocalState {
            uncommitted_files: u32::try_from(uncommitted).unwrap_or(u32::MAX),
            unpushed,
            has_remote,
        })
    }

    /// Creates a linked worktree at `path`, based on `base_commit`, and checks
    /// out a newly created local branch in it.
    ///
    /// Worktree names and local branch names must be unused. The target path's
    /// parent directory must already exist, and the target must not overlap
    /// this repository's working tree.
    pub fn create_linked_worktree(
        &self,
        worktree_name: &str,
        branch_name: &str,
        path: impl AsRef<Path>,
        base_commit: Oid,
    ) -> Result<Self> {
        validate_worktree_name(worktree_name)?;
        let path = self.validate_new_worktree_path(path.as_ref())?;
        let repository = self.repository()?;

        let worktrees = repository
            .worktrees()
            .map_err(|error| git_error("could not list Git worktrees", error))?;
        let worktree_name_exists = worktrees.iter().try_fold(false, |found, name| {
            let name =
                name.map_err(|error| git_error("could not read Git worktree name", error))?;
            Ok::<_, LoomError>(found || name == worktree_name)
        })?;
        if worktree_name_exists {
            return Err(LoomError::conflict(format!(
                "Git worktree '{worktree_name}' already exists"
            )));
        }
        if repository
            .find_reference(&format!("refs/heads/{branch_name}"))
            .is_ok()
        {
            return Err(LoomError::conflict(format!(
                "local Git branch '{branch_name}' already exists"
            )));
        }

        let commit = repository
            .find_commit(base_commit)
            .map_err(|error| git_error("could not resolve Git worktree base commit", error))?;

        let branch = match repository.branch(branch_name, &commit, false) {
            Ok(branch) => branch,
            Err(error) => return Err(git_error("could not create Git worktree branch", error)),
        };
        let branch_reference = branch.into_reference();
        let mut options = WorktreeAddOptions::new();
        options.reference(Some(&branch_reference));
        let worktree = match repository.worktree(worktree_name, &path, Some(&options)) {
            Ok(worktree) => worktree,
            Err(error) => {
                let remove_unregistered_path = error.code() != git2::ErrorCode::Exists;
                let original = git_error("could not create linked Git worktree", error);
                drop(branch_reference);
                let cleanup = cleanup_new_linked_worktree(
                    &repository,
                    worktree_name,
                    branch_name,
                    &path,
                    remove_unregistered_path,
                );
                return Err(with_worktree_setup_cleanup(original, cleanup));
            }
        };
        drop(worktree);
        drop(branch_reference);

        match Self::open(&path) {
            Ok(worktree) => Ok(worktree),
            Err(error) => {
                let cleanup = cleanup_new_linked_worktree(
                    &repository,
                    worktree_name,
                    branch_name,
                    &path,
                    true,
                );
                Err(with_worktree_setup_cleanup(error, cleanup))
            }
        }
    }

    /// Creates a linked worktree from a persisted commit OID string.
    pub fn create_linked_worktree_at_revision(
        &self,
        worktree_name: &str,
        branch_name: &str,
        path: impl AsRef<Path>,
        base_revision: &str,
    ) -> Result<Self> {
        let base_commit = Oid::from_str(base_revision).map_err(|error| {
            LoomError::invalid_request(format!(
                "invalid Git worktree base revision '{base_revision}': {error}"
            ))
        })?;
        self.create_linked_worktree(worktree_name, branch_name, path, base_commit)
    }

    /// Opens a linked worktree only when its registered name and path match.
    pub fn open_linked_worktree(
        &self,
        worktree_name: &str,
        path: impl AsRef<Path>,
    ) -> Result<Self> {
        validate_worktree_name(worktree_name)?;
        let repository = self.repository()?;
        let worktree = repository.find_worktree(worktree_name).map_err(|error| {
            if error.code() == git2::ErrorCode::NotFound {
                LoomError::not_found("Git worktree", worktree_name)
            } else {
                git_error("could not find registered Git worktree", error)
            }
        })?;
        let registered_path = worktree.path();
        for candidate in [path.as_ref(), registered_path] {
            match fs::symlink_metadata(candidate) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(LoomError::new(
                        ErrorCode::WorkspaceAccessDenied,
                        format!(
                            "refusing to open linked Git worktree '{worktree_name}' through symlink path '{}'",
                            candidate.display()
                        ),
                        false,
                    ));
                }
                Ok(_) => {}
                Err(error) => {
                    return Err(LoomError::new(
                        ErrorCode::WorkspaceAccessDenied,
                        format!(
                            "could not inspect linked Git worktree path '{}': {error}",
                            candidate.display()
                        ),
                        false,
                    ));
                }
            }
        }
        worktree
            .validate()
            .map_err(|error| git_error("registered Git worktree is invalid", error))?;

        let requested_path = fs::canonicalize(path.as_ref()).map_err(|error| {
            LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("could not resolve requested Git worktree path: {error}"),
                false,
            )
        })?;
        let registered_path = fs::canonicalize(registered_path).map_err(|error| {
            LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("could not resolve registered Git worktree path: {error}"),
                false,
            )
        })?;
        if requested_path != registered_path {
            return Err(LoomError::conflict(format!(
                "path '{}' does not match the registered path for Git worktree '{worktree_name}'",
                path.as_ref().display()
            )));
        }
        Self::open(registered_path)
    }

    /// Reports whether a named linked worktree is locked.
    ///
    /// A worktree that is no longer registered is reported as unlocked so a
    /// caller can treat a missing registration as an already removed checkout.
    pub fn linked_worktree_is_locked(&self, worktree_name: &str) -> Result<bool> {
        validate_worktree_name(worktree_name)?;
        let repository = self.repository()?;
        let worktree = match repository.find_worktree(worktree_name) {
            Ok(worktree) => worktree,
            Err(error) if error.code() == git2::ErrorCode::NotFound => return Ok(false),
            Err(error) => {
                return Err(git_error("could not find registered Git worktree", error));
            }
        };
        match worktree.is_locked() {
            Ok(WorktreeLockStatus::Locked(_)) => Ok(true),
            Ok(WorktreeLockStatus::Unlocked) => Ok(false),
            Err(error) => Err(git_error(
                "could not inspect Git worktree lock state",
                error,
            )),
        }
    }

    /// Removes a named linked worktree and prunes its Git metadata.
    ///
    /// A worktree with tracked, untracked, ignored, or staged changes is kept
    /// unless `force` is true. Its local branch is deliberately retained.
    pub fn remove_linked_worktree(&self, worktree_name: &str, force: bool) -> Result<()> {
        validate_worktree_name(worktree_name)?;
        let repository = self.repository()?;
        let worktree = repository.find_worktree(worktree_name).map_err(|error| {
            if error.code() == git2::ErrorCode::NotFound {
                LoomError::not_found("Git worktree", worktree_name)
            } else {
                git_error("could not open linked Git worktree", error)
            }
        })?;
        let path = worktree.path().to_path_buf();

        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(LoomError::new(
                    ErrorCode::WorkspaceAccessDenied,
                    format!(
                        "refusing to remove linked Git worktree '{worktree_name}' because its path is a symlink"
                    ),
                    false,
                ));
            }
            Ok(_) => {
                worktree.validate().map_err(|error| {
                    git_error(
                        "could not validate linked Git worktree before removal",
                        error,
                    )
                })?;
                let checkout = Repository::open(&path)
                    .map_err(|error| git_error("could not inspect linked Git worktree", error))?;
                let mut options = StatusOptions::new();
                options
                    .include_untracked(true)
                    .recurse_untracked_dirs(true)
                    .include_ignored(true)
                    .recurse_ignored_dirs(true);
                let statuses = checkout.statuses(Some(&mut options)).map_err(|error| {
                    git_error("could not inspect linked Git worktree changes", error)
                })?;
                if !statuses.is_empty() && !force {
                    return Err(LoomError::conflict(format!(
                        "Git worktree '{worktree_name}' has changes; pass force only when its contents may be discarded"
                    )));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(LoomError::new(
                    ErrorCode::WorkspaceAccessDenied,
                    format!("could not inspect linked Git worktree path: {error}"),
                    false,
                ));
            }
        }

        if matches!(worktree.is_locked(), Ok(WorktreeLockStatus::Locked(_))) && !force {
            return Err(LoomError::conflict(format!(
                "Git worktree '{worktree_name}' is locked; pass force only when its lock may be removed"
            )));
        }

        let mut options = WorktreePruneOptions::new();
        options.valid(true).locked(force).working_tree(true);
        worktree
            .prune(Some(&mut options))
            .map_err(|error| git_error("could not remove linked Git worktree", error))
    }

    pub fn conflicts(&self) -> Result<Vec<String>> {
        Ok(self.status()?.conflicts)
    }

    fn validate_path(&self, path: &str) -> Result<String> {
        let candidate = Path::new(path);
        if path.trim().is_empty()
            || candidate.is_absolute()
            || candidate
                .components()
                .any(|component| matches!(component, Component::ParentDir | Component::Prefix(_)))
        {
            return Err(LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("Git path '{path}' must stay inside the repository root"),
                false,
            ));
        }
        Ok(candidate.to_string_lossy().replace('\\', "/"))
    }

    fn validate_new_worktree_path(&self, path: &Path) -> Result<PathBuf> {
        if !path.is_absolute()
            || path
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(LoomError::invalid_request(
                "Git worktree destination must be an absolute path without parent traversal",
            ));
        }
        let parent = path.parent().ok_or_else(|| {
            LoomError::invalid_request("Git worktree destination must have a parent directory")
        })?;
        let file_name = path.file_name().ok_or_else(|| {
            LoomError::invalid_request("Git worktree destination must name a directory")
        })?;
        let parent = fs::canonicalize(parent).map_err(|error| {
            LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                format!("could not resolve Git worktree destination parent: {error}"),
                false,
            )
        })?;
        let path = parent.join(file_name);
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                return Err(LoomError::conflict(format!(
                    "Git worktree destination '{}' already exists",
                    path.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(LoomError::new(
                    ErrorCode::WorkspaceAccessDenied,
                    format!("could not inspect Git worktree destination: {error}"),
                    false,
                ));
            }
        }
        if path.starts_with(&self.root) || self.root.starts_with(&path) {
            return Err(LoomError::invalid_request(
                "Git worktree destination must not overlap the source working tree",
            ));
        }
        Ok(path)
    }

    fn repository(&self) -> Result<Repository> {
        Repository::open(&self.root)
            .map_err(|error| git_error("could not open Git repository", error))
    }
}

mod diff;
mod integrate;
mod remote;
mod worktree;

use diff::*;
use remote::*;
pub use remote::{
    REMOTE_CONNECT_TIMEOUT_MS, REMOTE_TRANSFER_TIMEOUT_MS, configure_remote_timeouts,
};
use worktree::*;

#[cfg(test)]
mod tests;
