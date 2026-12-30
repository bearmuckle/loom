use super::*;

/// Resolves a revision string to the commit it names, reporting a malformed
/// revision as an invalid request rather than a VCS failure.
pub(super) fn resolve_commit<'repo>(
    repository: &'repo Repository,
    revision: &str,
    role: &str,
) -> Result<git2::Commit<'repo>> {
    let oid = Oid::from_str(revision).map_err(|error| {
        LoomError::invalid_request(format!("invalid Git {role} revision '{revision}': {error}"))
    })?;
    repository
        .find_commit(oid)
        .map_err(|error| git_error(&format!("could not resolve Git {role} revision"), error))
}

/// Identity of the change one commit introduces against its first parent.
///
/// Hunk headers, line numbers, the commit message, and all whitespace are left
/// out, so the same change keeps its identity wherever it is applied. A
/// binary change carries no patch lines, so its resulting content is hashed
/// instead, and a change that only moves a file mode is identified by the
/// modes alone.
pub(super) fn commit_patch_id(repository: &Repository, commit: &git2::Commit<'_>) -> Result<u64> {
    let tree = commit
        .tree()
        .map_err(|error| git_error("could not read a commit tree for its patch identity", error))?;
    let parent_tree = match commit.parents().next() {
        Some(parent) => Some(
            parent
                .tree()
                .map_err(|error| git_error("could not read a commit parent tree", error))?,
        ),
        // A commit without a parent introduces its whole tree.
        None => None,
    };
    let diff = repository
        .diff_tree_to_tree(parent_tree.as_ref(), Some(&tree), None)
        .map_err(|error| git_error("could not diff a commit for its patch identity", error))?;
    let mut id = PatchIdHasher::new();
    for delta in diff.deltas() {
        id.write(b"\0file\0");
        id.write(format!("{:?}", delta.status()).as_bytes());
        id.write(b"\0");
        write_optional_path(&mut id, delta.old_file().path());
        id.write(b"\0");
        write_optional_path(&mut id, delta.new_file().path());
        id.write(b"\0");
        id.write(&u32::from(delta.old_file().mode()).to_le_bytes());
        id.write(&u32::from(delta.new_file().mode()).to_le_bytes());
        if delta.old_file().is_binary() || delta.new_file().is_binary() {
            id.write(delta.new_file().id().as_bytes());
        }
    }
    diff.print(DiffFormat::Patch, |_delta, _hunk, line| {
        let origin = line.origin();
        if matches!(origin, ' ' | '+' | '-') {
            id.write(&[origin as u8]);
            id.write(&strip_patch_whitespace(line.content()));
            id.write(b"\0");
        }
        true
    })
    .map_err(|error| git_error("could not render a commit patch identity", error))?;
    Ok(id.finish())
}

/// Writes one optional patch path, so a delta without a side stays distinct
/// from one whose path is literally empty.
pub(super) fn write_optional_path(id: &mut PatchIdHasher, path: Option<&Path>) {
    match path {
        Some(path) => id.write(path.to_string_lossy().as_bytes()),
        None => id.write(b"-"),
    }
}

/// The bytes of one patch line without any whitespace, so an identity does not
/// depend on indentation, line endings, or trailing whitespace.
pub(super) fn strip_patch_whitespace(content: &[u8]) -> Vec<u8> {
    content
        .iter()
        .copied()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect()
}

/// A small deterministic 64-bit FNV-1a accumulator for patch identities.
pub(super) struct PatchIdHasher(pub(super) u64);

impl PatchIdHasher {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn finish(self) -> u64 {
        self.0
    }
}

/// Detects renames and copies in a review diff, so a moved path is reported as
/// one rename instead of a deletion plus an addition.
pub(super) fn detect_review_renames(diff: &mut git2::Diff<'_>) -> Result<()> {
    let mut options = git2::DiffFindOptions::new();
    options.renames(true).copies(true);
    diff.find_similar(Some(&mut options))
        .map_err(|error| git_error("could not detect renames in a Git review", error))
}

/// The reviewed path, the path it came from, and the kind of change.
pub(super) fn review_change(
    delta: &git2::DiffDelta<'_>,
) -> Option<(String, Option<String>, GitRevisionChangeKind)> {
    match delta.status() {
        git2::Delta::Deleted => {
            path_of(&delta.old_file()).map(|path| (path, None, GitRevisionChangeKind::Deleted))
        }
        git2::Delta::Renamed | git2::Delta::Copied => path_of(&delta.new_file()).map(|path| {
            let original = path_of(&delta.old_file()).filter(|original| *original != path);
            let change = if delta.status() == git2::Delta::Renamed {
                GitRevisionChangeKind::Renamed
            } else {
                GitRevisionChangeKind::Copied
            };
            (path, original, change)
        }),
        git2::Delta::Added | git2::Delta::Untracked => {
            path_of(&delta.new_file()).map(|path| (path, None, GitRevisionChangeKind::New))
        }
        git2::Delta::Unmodified
        | git2::Delta::Ignored
        | git2::Delta::Conflicted
        | git2::Delta::Typechange
        | git2::Delta::Unreadable
        | git2::Delta::Modified => {
            path_of(&delta.new_file()).map(|path| (path, None, GitRevisionChangeKind::Modified))
        }
    }
}

pub(super) fn path_of(file: &git2::DiffFile<'_>) -> Option<String> {
    file.path()
        .map(|path| path.to_string_lossy().replace('\\', "/"))
}

/// Cuts a patch at a whole line within `limit` bytes and names the cut, so a
/// reader cannot mistake a short patch for the whole change.
pub(super) fn bound_patch_text(patch: &str, limit: usize, path: &str) -> (String, bool) {
    if patch.len() <= limit {
        return (patch.to_owned(), false);
    }
    let mut end = limit.min(patch.len());
    while end > 0 && !patch.is_char_boundary(end) {
        end -= 1;
    }
    let cut = patch[..end].rfind('\n').map_or(0, |index| index + 1);
    let mut text = patch[..cut].to_owned();
    text.push_str(&format!(
        "... [loom: patch truncated after {cut} of {} bytes; read the rest with read_child_file(task_id, {path:?}, line_start, line_end)]\n",
        patch.len()
    ));
    (text, true)
}

pub(super) fn render_git_diff(
    diff: git2::Diff<'_>,
    path: Option<String>,
    staged: bool,
    max_bytes: Option<usize>,
) -> Result<GitDiff> {
    let mut patch = Vec::new();
    let mut hunks: Vec<GitDiffHunk> = Vec::new();
    let mut truncated = false;
    // Where the open hunk's header starts in the patch, so a hunk whose body
    // did not fit at all can be removed whole, and the end of the last hunk
    // that arrived complete, so a cut between hunks keeps only whole output.
    let mut hunk_patch_start = 0usize;
    let mut whole_patch_len = 0usize;
    let mut whole_hunks = 0usize;
    let mut old_used = 0u32;
    let mut new_used = 0u32;
    let print_result = diff.print(DiffFormat::Patch, |_delta, hunk, line| {
        let new_hunk = hunk.and_then(|hunk| {
            let is_new = hunks.last().is_none_or(|last| {
                last.old_start != hunk.old_start() || last.new_start != hunk.new_start()
            });
            is_new.then(|| {
                old_used = 0;
                new_used = 0;
                GitDiffHunk {
                    old_start: hunk.old_start(),
                    old_lines: hunk.old_lines(),
                    new_start: hunk.new_start(),
                    new_lines: hunk.new_lines(),
                    lines: Vec::new(),
                }
            })
        });
        let origin = line.origin();
        let contents = line.content();
        let has_prefix = matches!(origin, ' ' | '+' | '-');
        let output_line_len = contents.len() + usize::from(has_prefix);
        if max_bytes.is_some_and(|limit| output_line_len > limit.saturating_sub(patch.len())) {
            truncated = true;
            if has_prefix && new_hunk.is_none() {
                // The cut landed in the open hunk's body: keep the lines that
                // fit under counts that describe them.
                match hunks.last_mut() {
                    Some(hunk) if hunk.lines.is_empty() => {
                        patch.truncate(hunk_patch_start);
                        hunks.pop();
                    }
                    Some(hunk) => {
                        hunk.old_lines = old_used;
                        hunk.new_lines = new_used;
                    }
                    None => {}
                }
            } else {
                // The cut landed between hunks or inside a file header, so drop
                // the partial tail and keep the last whole hunk.
                patch.truncate(whole_patch_len);
                hunks.truncate(whole_hunks);
            }
            return false;
        }
        if let Some(hunk) = new_hunk {
            hunk_patch_start = patch.len();
            hunks.push(hunk);
        }
        if has_prefix {
            patch.push(origin as u8);
            if let Some(hunk) = hunks.last_mut() {
                let kind = match origin {
                    '+' => GitDiffLineKind::Added,
                    '-' => GitDiffLineKind::Removed,
                    _ => GitDiffLineKind::Context,
                };
                hunk.lines.push(GitDiffLine {
                    kind,
                    old_line: line.old_lineno(),
                    new_line: line.new_lineno(),
                    content: String::from_utf8_lossy(contents)
                        .trim_end_matches('\n')
                        .trim_end_matches('\r')
                        .to_owned(),
                });
                match origin {
                    '+' => new_used += 1,
                    '-' => old_used += 1,
                    _ => {
                        old_used += 1;
                        new_used += 1;
                    }
                }
            }
        }
        patch.extend_from_slice(contents);
        if has_prefix
            && hunks
                .last()
                .is_some_and(|hunk| old_used == hunk.old_lines && new_used == hunk.new_lines)
        {
            whole_patch_len = patch.len();
            whole_hunks = hunks.len();
        }
        true
    });
    if let Err(error) = print_result
        && (!truncated || error.code() != git2::ErrorCode::User)
    {
        return Err(git_error("could not render Git diff", error));
    }
    let binary = diff
        .deltas()
        .any(|delta| delta.old_file().is_binary() || delta.new_file().is_binary());
    let patch = String::from_utf8(patch).map_err(|error| {
        LoomError::new(
            ErrorCode::Vcs,
            format!("Git diff contained invalid UTF-8: {error}"),
            false,
        )
    })?;
    Ok(GitDiff {
        path,
        staged,
        patch,
        binary,
        hunks,
        truncated,
    })
}

pub(super) fn count_diff_lines(
    repository: &Repository,
    staged: bool,
) -> Result<BTreeMap<String, (u32, u32)>> {
    let mut options = DiffOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .show_untracked_content(true);
    let diff = if staged {
        let head = repository
            .head()
            .ok()
            .and_then(|head| head.peel_to_tree().ok());
        repository.diff_tree_to_index(head.as_ref(), None, Some(&mut options))
    } else {
        repository.diff_index_to_workdir(None, Some(&mut options))
    }
    .map_err(|error| git_error("could not count Git diff lines", error))?;
    let mut counts: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    diff.print(DiffFormat::Patch, |delta, _hunk, line| {
        let Some(path) = delta.new_file().path().or_else(|| delta.old_file().path()) else {
            return true;
        };
        let entry = counts
            .entry(path.to_string_lossy().replace('\\', "/"))
            .or_default();
        match line.origin() {
            '+' => entry.0 = entry.0.saturating_add(1),
            '-' => entry.1 = entry.1.saturating_add(1),
            _ => {}
        }
        true
    })
    .map_err(|error| git_error("could not count Git diff lines", error))?;
    Ok(counts)
}

/// Collects the paths that block a fast-forward or merge into a parent
/// checkout: staged, modified, untracked, unreadable, or conflicted files.
///
/// Ignored paths are deliberately excluded. A path that neither the parent nor
/// the child revision tracks cannot conflict with a fast-forward or merge, so
/// ignored build output such as `target/` must not block integration. libgit2's
/// safe checkout still refuses to overwrite a file that the target revision
/// tracks, so a genuine collision remains protected. Naming the blocking paths
/// also makes the error actionable instead of listing five file states.
pub(super) fn blocking_parent_checkout_paths(repository: &Repository) -> Result<Vec<String>> {
    let mut options = StatusOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_unreadable(true)
        .include_unreadable_as_untracked(true);
    let statuses = repository
        .statuses(Some(&mut options))
        .map_err(|error| git_error("could not inspect parent Git checkout", error))?;
    let mut paths = Vec::new();
    for entry in statuses.iter() {
        let path = entry
            .path()
            .map_err(|error| git_error("Git status contained invalid UTF-8", error))?;
        paths.push(path.to_owned());
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Conflicting paths of a merge or replay index, in a stable order.
pub(super) fn index_conflict_paths(index: &git2::Index) -> Result<Vec<String>> {
    let conflicts = index
        .conflicts()
        .map_err(|error| git_error("could not inspect Git conflict paths", error))?;
    let mut paths = Vec::new();
    for conflict in conflicts {
        let conflict =
            conflict.map_err(|error| git_error("could not read a Git conflict path", error))?;
        if let Some(entry) = conflict.our.or(conflict.their).or(conflict.ancestor) {
            paths.push(String::from_utf8_lossy(&entry.path).replace('\\', "/"));
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// The empty tree, which is the parent tree of a commit without a parent.
pub(super) fn empty_tree<'repo>(repository: &'repo Repository) -> Result<git2::Tree<'repo>> {
    let oid = repository
        .treebuilder(None)
        .and_then(|builder| builder.write())
        .map_err(|error| git_error("could not write the empty Git tree", error))?;
    repository
        .find_tree(oid)
        .map_err(|error| git_error("could not read the empty Git tree", error))
}

pub(super) fn status_kind(status: Status, index: bool) -> GitFileStatusKind {
    if status.is_conflicted() {
        return GitFileStatusKind::Conflicted;
    }
    if status.is_ignored() {
        return GitFileStatusKind::Ignored;
    }
    if index {
        if status.is_index_renamed() {
            GitFileStatusKind::Renamed
        } else if status.is_index_new() {
            GitFileStatusKind::Added
        } else if status.is_index_modified() {
            GitFileStatusKind::Modified
        } else if status.is_index_deleted() {
            GitFileStatusKind::Deleted
        } else {
            GitFileStatusKind::Unknown
        }
    } else if status.is_wt_renamed() {
        GitFileStatusKind::Renamed
    } else if status.is_wt_new() {
        GitFileStatusKind::Untracked
    } else if status.is_wt_modified() {
        GitFileStatusKind::Modified
    } else if status.is_wt_deleted() {
        GitFileStatusKind::Deleted
    } else {
        GitFileStatusKind::Unknown
    }
}
