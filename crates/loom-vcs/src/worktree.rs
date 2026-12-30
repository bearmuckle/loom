use super::*;

pub(super) fn validate_worktree_name(name: &str) -> Result<()> {
    if name.trim().is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(LoomError::invalid_request(
            "Git worktree name must be a non-empty single path component",
        ));
    }
    Ok(())
}

pub(super) fn remove_new_worktree_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            fs::remove_dir_all(path)
        }
        Ok(_) => {
            return Err(LoomError::new(
                ErrorCode::WorkspaceAccessDenied,
                "refusing to remove a partially created Git worktree path that is not a directory",
                false,
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(LoomError::new(
                ErrorCode::Vcs,
                format!("could not inspect failed Git worktree path: {error}"),
                false,
            ));
        }
    }
    .map_err(|error| {
        LoomError::new(
            ErrorCode::Vcs,
            format!("could not remove partially created Git worktree directory: {error}"),
            false,
        )
    })
}

pub(super) fn cleanup_new_linked_worktree(
    repository: &Repository,
    worktree_name: &str,
    branch_name: &str,
    path: &Path,
    remove_unregistered_path: bool,
) -> Result<()> {
    let mut cleanup_errors = Vec::new();
    let mut worktree_removed = false;
    match repository.find_worktree(worktree_name) {
        Ok(worktree) if worktree.path() == path && worktree_is_on_branch(path, branch_name) => {
            let mut options = WorktreePruneOptions::new();
            options.valid(true).locked(true).working_tree(true);
            match worktree.prune(Some(&mut options)) {
                Ok(()) => worktree_removed = true,
                Err(error) => cleanup_errors.push(format!(
                    "could not prune partially created worktree: {error}"
                )),
            }
        }
        // A same-named worktree may have been created concurrently after the
        // preflight check. Leave it and its path alone; this call owns only its
        // newly created branch.
        Ok(_) => worktree_removed = true,
        Err(error) if error.code() == git2::ErrorCode::NotFound && remove_unregistered_path => {
            match remove_new_worktree_directory(path) {
                Ok(()) => worktree_removed = true,
                Err(error) => cleanup_errors.push(error.message),
            }
        }
        Err(error) if error.code() == git2::ErrorCode::NotFound => worktree_removed = true,
        Err(error) => cleanup_errors.push(format!(
            "could not inspect worktree during setup cleanup: {error}"
        )),
    }

    if worktree_removed {
        match repository.find_branch(branch_name, BranchType::Local) {
            Ok(mut branch) => {
                if let Err(error) = branch.delete() {
                    cleanup_errors.push(format!("could not delete new local branch: {error}"));
                }
            }
            Err(error) if error.code() == git2::ErrorCode::NotFound => {}
            Err(error) => {
                cleanup_errors.push(format!("could not look up new local branch: {error}"))
            }
        }
    }

    if cleanup_errors.is_empty() {
        Ok(())
    } else {
        Err(LoomError::new(
            ErrorCode::Vcs,
            cleanup_errors.join("; "),
            false,
        ))
    }
}

pub(super) fn worktree_is_on_branch(path: &Path, branch_name: &str) -> bool {
    Repository::open(path).ok().is_some_and(|repository| {
        repository
            .head()
            .ok()
            .and_then(|head| head.shorthand().ok().map(|name| name == branch_name))
            .unwrap_or(false)
    })
}

pub(super) fn with_worktree_setup_cleanup(original: LoomError, cleanup: Result<()>) -> LoomError {
    match cleanup {
        Ok(()) => original,
        Err(cleanup) => LoomError::new(
            original.code,
            format!(
                "{}; setup cleanup failed: {}",
                original.message, cleanup.message
            ),
            false,
        ),
    }
}
