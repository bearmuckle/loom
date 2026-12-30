use super::*;

impl GitService {
    /// Reports the Git operation state of this checkout.
    ///
    /// A non-clean state means an operation such as a merge or rebase is
    /// already in progress and must be recovered explicitly before Loom may
    /// touch the checkout.
    pub fn operation_state(&self) -> Result<RepositoryState> {
        Ok(self.repository()?.state())
    }

    /// Returns true when the checkout has an in-progress Git operation.
    pub fn operation_in_progress(&self) -> Result<bool> {
        Ok(self.operation_state()? != RepositoryState::Clean)
    }

    /// Returns true when `ancestor` is `descendant` or an ancestor of it.
    pub fn is_ancestor(&self, ancestor: Oid, descendant: Oid) -> Result<bool> {
        if ancestor == descendant {
            return Ok(true);
        }
        self.repository()?
            .graph_descendant_of(descendant, ancestor)
            .map_err(|error| git_error("could not verify Git ancestry", error))
    }

    /// String-based wrapper for [`Self::is_ancestor`].
    pub fn is_ancestor_revision(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        let ancestor = Oid::from_str(ancestor).map_err(|error| {
            LoomError::invalid_request(format!(
                "invalid Git ancestor revision '{ancestor}': {error}"
            ))
        })?;
        let descendant = Oid::from_str(descendant).map_err(|error| {
            LoomError::invalid_request(format!(
                "invalid Git descendant revision '{descendant}': {error}"
            ))
        })?;
        self.is_ancestor(ancestor, descendant)
    }

    /// The commits `tip` has that `base` does not, newest first, each with the
    /// identity of the change it introduces.
    ///
    /// The identity is the commit's diff against its first parent with hunk
    /// headers dropped and whitespace removed, so the same change applied under
    /// another commit id, message, author, or line offset keeps its identity:
    /// a cherry-pick, a replay, and a squash of one commit are recognised as
    /// carrying the same work. It is only comparable with identities this crate
    /// produced, never with a persisted value.
    ///
    /// A range larger than [`MAX_PATCH_ID_COMMITS`] is refused instead of
    /// walking an unbounded history.
    pub fn patch_commits_since(&self, base: &str, tip: &str) -> Result<Vec<GitCommitPatch>> {
        let repository = self.repository()?;
        let base_commit = resolve_commit(&repository, base, "base")?.id();
        let tip_commit = resolve_commit(&repository, tip, "tip")?.id();
        let mut walk = repository
            .revwalk()
            .map_err(|error| git_error("could not walk Git history for patch identities", error))?;
        walk.push(tip_commit)
            .map_err(|error| git_error("could not walk from the reviewed revision", error))?;
        walk.hide(base_commit).map_err(|error| {
            git_error(
                "could not exclude the history of the compared base revision",
                error,
            )
        })?;
        let mut commits = Vec::new();
        for revision in walk {
            let revision =
                revision.map_err(|error| git_error("could not walk Git history", error))?;
            let commit = repository
                .find_commit(revision)
                .map_err(|error| git_error("could not read a walked commit", error))?;
            commits.push(GitCommitPatch {
                revision: revision.to_string(),
                summary: commit
                    .summary()
                    .ok()
                    .flatten()
                    .map(str::to_owned)
                    .unwrap_or_else(|| commit.id().to_string()),
                patch_id: commit_patch_id(&repository, &commit)?,
            });
            if commits.len() > MAX_PATCH_ID_COMMITS {
                return Err(LoomError::invalid_state(format!(
                    "the history between {base} and {tip} has more than {MAX_PATCH_ID_COMMITS} commits to compare"
                )));
            }
        }
        Ok(commits)
    }

    /// Compares `revision` with the change `base..tip` introduces.
    ///
    /// The change is described by the content it gives every path it touches,
    /// so a revision that already holds that content carries the change even
    /// when it is a different commit with a different message.
    pub fn change_carry(&self, base: &str, tip: &str, revision: &str) -> Result<GitChangeCarry> {
        let repository = self.repository()?;
        let base_commit = resolve_commit(&repository, base, "base")?;
        let tip_commit = resolve_commit(&repository, tip, "tip")?;
        let compared_commit = resolve_commit(&repository, revision, "revision")?;
        let base_tree = base_commit
            .tree()
            .map_err(|error| git_error("could not read the compared base tree", error))?;
        let tip_tree = tip_commit
            .tree()
            .map_err(|error| git_error("could not read the reviewed tree", error))?;
        let compared_tree = compared_commit
            .tree()
            .map_err(|error| git_error("could not read the compared revision tree", error))?;
        let diff = repository
            .diff_tree_to_tree(Some(&base_tree), Some(&tip_tree), None)
            .map_err(|error| git_error("could not diff the reviewed change", error))?;
        let mut changed_paths = Vec::new();
        let mut mismatched_paths = Vec::new();
        for delta in diff.deltas() {
            let (path, resulting) = match delta.status() {
                git2::Delta::Deleted => (delta.old_file().path(), None),
                git2::Delta::Unmodified
                | git2::Delta::Ignored
                | git2::Delta::Untracked
                | git2::Delta::Conflicted => continue,
                _ => (delta.new_file().path(), Some(delta.new_file().id())),
            };
            let Some(path) = path else { continue };
            let path = path.to_string_lossy().replace('\\', "/");
            let held = compared_tree
                .get_path(Path::new(&path))
                .ok()
                .map(|e| e.id());
            if held != resulting {
                mismatched_paths.push(path.clone());
            }
            changed_paths.push(path);
            if changed_paths.len() > MAX_CHANGE_CARRY_PATHS {
                return Err(LoomError::invalid_state(format!(
                    "the change between {base} and {tip} touches more than {MAX_CHANGE_CARRY_PATHS} paths to compare"
                )));
            }
        }
        changed_paths.sort();
        mismatched_paths.sort();
        Ok(GitChangeCarry {
            changed_paths,
            mismatched_paths,
        })
    }

    /// Integrates a reviewed child commit into the clean checked-out branch at
    /// `expected_parent`.
    ///
    /// A fast-forward is used when the child descends from the parent. When the
    /// parent has advanced independently, the two histories are merged in
    /// memory: a clean result is committed as a two-parent merge commit and
    /// checked out, while a conflict leaves the branch, index, and working tree
    /// completely untouched and returns the conflicting paths.
    pub fn integrate_merge(
        &self,
        expected_parent: Oid,
        child_commit: Oid,
        message: &str,
    ) -> Result<MergeIntegrationOutcome> {
        let repository = self.repository()?;
        if repository.state() != RepositoryState::Clean {
            return Err(LoomError::new(
                ErrorCode::RecoveryRequired,
                "cannot integrate while another Git operation is in progress",
                true,
            ));
        }

        let head = repository
            .head()
            .map_err(|error| git_error("could not read parent Git HEAD", error))?;
        if !head.is_branch() {
            return Err(LoomError::invalid_state(
                "cannot integrate into a detached or non-local Git HEAD",
            ));
        }
        let branch_refname = head
            .name()
            .map_err(|error| git_error("could not read the parent Git branch name", error))?
            .to_owned();
        let head_target = head.target().ok_or_else(|| {
            LoomError::invalid_state("the checked-out Git branch does not point to a commit")
        })?;
        if head_target != expected_parent {
            return Err(LoomError::conflict(format!(
                "parent Git HEAD changed: expected {expected_parent}, found {head_target}"
            )));
        }

        let blocking = blocking_parent_checkout_paths(&repository)?;
        if !blocking.is_empty() {
            return Err(LoomError::conflict(format!(
                "cannot integrate into a parent Git checkout with staged, modified, untracked, or unreadable files: {}",
                blocking.join(", ")
            )));
        }

        if child_commit == expected_parent {
            return Ok(MergeIntegrationOutcome::AlreadyPresent);
        }
        let child = repository
            .find_commit(child_commit)
            .map_err(|error| git_error("could not resolve child Git commit", error))?;
        if repository
            .graph_descendant_of(expected_parent, child_commit)
            .map_err(|error| git_error("could not verify child Git ancestry", error))?
        {
            return Ok(MergeIntegrationOutcome::AlreadyPresent);
        }
        if repository
            .graph_descendant_of(child_commit, expected_parent)
            .map_err(|error| git_error("could not verify child Git ancestry", error))?
        {
            let revision = self.advance_clean_head(expected_parent, child_commit)?;
            return Ok(MergeIntegrationOutcome::FastForward(revision));
        }

        let parent = repository
            .find_commit(expected_parent)
            .map_err(|error| git_error("could not resolve parent Git commit", error))?;
        let mut index = repository
            .merge_commits(&parent, &child, Some(&MergeOptions::new()))
            .map_err(|error| git_error("could not compute project child merge", error))?;
        if index.has_conflicts() {
            return Ok(MergeIntegrationOutcome::Conflicted(index_conflict_paths(
                &index,
            )?));
        }

        let tree_oid = index
            .write_tree_to(&repository)
            .map_err(|error| git_error("could not write project child merge tree", error))?;
        let tree = repository
            .find_tree(tree_oid)
            .map_err(|error| git_error("could not read project child merge tree", error))?;
        let signature = repository
            .signature()
            .or_else(|_| Signature::now("loom", "loom@localhost"))
            .map_err(|error| git_error("could not resolve a Git signature for the merge", error))?;
        let merge_commit = repository
            .commit(
                None,
                &signature,
                &signature,
                message,
                &tree,
                &[&parent, &child],
            )
            .map_err(|error| git_error("could not create the project child merge commit", error))?;
        let merge_commit = repository
            .find_commit(merge_commit)
            .map_err(|error| git_error("could not read the project child merge commit", error))?;

        let mut transaction = repository
            .transaction()
            .map_err(|error| git_error("could not start parent branch update", error))?;
        transaction
            .lock_ref(&branch_refname)
            .map_err(|error| git_error("could not lock parent branch for integration", error))?;
        let locked_target = repository
            .find_reference(&branch_refname)
            .map_err(|error| git_error("could not re-read locked parent branch", error))?
            .target()
            .ok_or_else(|| LoomError::invalid_state("locked parent branch has no target commit"))?;
        if locked_target != expected_parent {
            return Err(LoomError::conflict(format!(
                "parent Git branch changed before integration: expected {expected_parent}, found {locked_target}"
            )));
        }

        let mut checkout = CheckoutBuilder::new();
        checkout.safe().update_index(true);
        if let Err(error) = repository.checkout_tree(merge_commit.as_object(), Some(&mut checkout))
        {
            return Err(git_error(
                &format!(
                    "safe checkout of merge result {} failed; parent branch remains at {expected_parent} and checkout state was preserved",
                    merge_commit.id()
                ),
                error,
            ));
        }

        transaction
            .set_target(
                &branch_refname,
                merge_commit.id(),
                None,
                "loom: merge reviewed project child",
            )
            .map_err(|error| {
                git_error(
                    &format!(
                        "could not update parent branch to {}; checkout state was preserved for recovery",
                        merge_commit.id()
                    ),
                    error,
                )
            })?;
        transaction.commit().map_err(|error| {
            git_error(
                &format!(
                    "could not commit parent branch update to {}; checkout state was preserved for recovery",
                    merge_commit.id()
                ),
                error,
            )
        })?;

        Ok(MergeIntegrationOutcome::Merged(merge_commit.id()))
    }

    /// String-based wrapper for [`Self::integrate_merge`].
    pub fn integrate_merge_revisions(
        &self,
        expected_parent: &str,
        child_commit: &str,
        message: &str,
    ) -> Result<MergeIntegrationOutcome> {
        let expected_parent_oid = Oid::from_str(expected_parent).map_err(|error| {
            LoomError::invalid_request(format!(
                "invalid expected parent Git revision '{expected_parent}': {error}"
            ))
        })?;
        let child_commit_oid = Oid::from_str(child_commit).map_err(|error| {
            LoomError::invalid_request(format!(
                "invalid child Git revision '{child_commit}': {error}"
            ))
        })?;
        self.integrate_merge(expected_parent_oid, child_commit_oid, message)
    }

    /// Message of a committed revision, including its subject and body.
    ///
    /// A commit with no message, or one that is not valid UTF-8, is reported as
    /// an empty message so a caller that reuses the message can fall back to its
    /// own wording instead of failing.
    pub fn commit_message(&self, revision: &str) -> Result<String> {
        let repository = self.repository()?;
        let revision_oid = Oid::from_str(revision).map_err(|error| {
            LoomError::invalid_request(format!(
                "invalid Git revision '{revision}' whose message was requested: {error}"
            ))
        })?;
        let commit = repository.find_commit(revision_oid).map_err(|error| {
            git_error(
                "could not resolve the commit whose message was requested",
                error,
            )
        })?;
        Ok(commit.message().unwrap_or_default().to_owned())
    }

    /// Replays the commits this checkout has and `onto` does not, then moves the
    /// checked-out branch to the replayed tip.
    ///
    /// The replayed commits keep their own messages and authors; only the
    /// committer is this checkout's Git identity. Their revisions change, so the
    /// checkout ends on its own branch at a revision that descends from `onto`.
    ///
    /// Nothing is written until every commit has been replayed, so a replay that
    /// does not apply cleanly reports the conflicting paths and leaves the
    /// branch, index, and working tree exactly as they were, with no rebase in
    /// progress. A checkout whose own commits contain a merge cannot be replayed
    /// without dropping that merge, so the caller is told to merge instead.
    pub fn rebase_onto_revision(&self, onto: &str) -> Result<RebaseIntegrationOutcome> {
        let repository = self.repository()?;
        if repository.state() != RepositoryState::Clean {
            return Err(LoomError::new(
                ErrorCode::RecoveryRequired,
                "cannot replay committed changes while another Git operation is in progress",
                true,
            ));
        }
        let head = repository
            .head()
            .map_err(|error| git_error("could not read Git HEAD", error))?;
        if !head.is_branch() {
            return Err(LoomError::invalid_state(
                "cannot replay the committed changes of a detached or non-local Git HEAD",
            ));
        }
        let branch_refname = head
            .name()
            .map_err(|error| git_error("could not read the Git branch name", error))?
            .to_owned();
        let head_target = head.target().ok_or_else(|| {
            LoomError::invalid_state("the checked-out Git branch does not point to a commit")
        })?;
        let onto_revision = Oid::from_str(onto).map_err(|error| {
            LoomError::invalid_request(format!(
                "invalid Git replay target revision '{onto}': {error}"
            ))
        })?;
        let onto_commit = repository
            .find_commit(onto_revision)
            .map_err(|error| git_error("could not resolve the replay target commit", error))?;

        let merge_base = match repository.merge_base(head_target, onto_revision) {
            Ok(merge_base) => merge_base,
            // Unrelated histories share nothing to replay, so the caller has to
            // integrate them with a merge.
            Err(error) if error.code() == git2::ErrorCode::NotFound => {
                return Ok(RebaseIntegrationOutcome::MergeRequired);
            }
            Err(error) => {
                return Err(git_error(
                    "could not find the merge base of the checkout and its replay target",
                    error,
                ));
            }
        };
        if merge_base == head_target {
            // The target already contains the checked-out revision.
            return Ok(RebaseIntegrationOutcome::Rebased(head_target));
        }

        let mut commits = Vec::new();
        let mut walk = repository
            .revwalk()
            .map_err(|error| git_error("could not walk the commits to replay", error))?;
        walk.set_sorting(git2::Sort::TOPOLOGICAL | git2::Sort::REVERSE)
            .map_err(|error| git_error("could not order the commits to replay", error))?;
        walk.push(head_target)
            .map_err(|error| git_error("could not walk the checked-out revision", error))?;
        walk.hide(merge_base).map_err(|error| {
            git_error("could not exclude the already-integrated history", error)
        })?;
        for id in walk {
            let id =
                id.map_err(|error| git_error("could not walk the commits to replay", error))?;
            let commit = repository
                .find_commit(id)
                .map_err(|error| git_error("could not read a commit to replay", error))?;
            if commit.parent_count() > 1 {
                return Ok(RebaseIntegrationOutcome::MergeRequired);
            }
            commits.push(commit);
        }

        let committer = repository
            .signature()
            .or_else(|_| Signature::now("loom", "loom@localhost"))
            .map_err(|error| {
                git_error("could not resolve a Git signature for the replay", error)
            })?;

        let mut replayed = onto_commit;
        for commit in &commits {
            let our_tree = replayed
                .tree()
                .map_err(|error| git_error("could not read the replay target tree", error))?;
            let their_tree = commit
                .tree()
                .map_err(|error| git_error("could not read a replayed commit tree", error))?;
            // The change a commit introduces is its own tree against its parent
            // tree, which is what applying it to the replayed tip has to use.
            let mut index = match commit.parent(0) {
                Ok(parent) => parent.tree().map_err(|error| {
                    git_error("could not read a replayed commit's parent tree", error)
                }),
                // A commit without a parent introduces its whole tree.
                Err(_) => empty_tree(&repository),
            }
            .and_then(|ancestor| {
                repository
                    .merge_trees(
                        &ancestor,
                        &our_tree,
                        &their_tree,
                        Some(&MergeOptions::new()),
                    )
                    .map_err(|error| git_error("could not replay a committed change", error))
            })?;
            if index.has_conflicts() {
                return Ok(RebaseIntegrationOutcome::Conflicted(index_conflict_paths(
                    &index,
                )?));
            }
            let tree_oid = index
                .write_tree_to(&repository)
                .map_err(|error| git_error("could not write a replayed tree", error))?;
            if tree_oid == our_tree.id() {
                // The change is already in the target; the replay drops it the
                // way `git rebase` drops a commit that becomes empty.
                continue;
            }
            let tree = repository
                .find_tree(tree_oid)
                .map_err(|error| git_error("could not read a replayed tree", error))?;
            let author = commit.author();
            let message = commit.message().unwrap_or_default();
            let replayed_oid = repository
                .commit(None, &author, &committer, message, &tree, &[&replayed])
                .map_err(|error| git_error("could not create a replayed commit", error))?;
            replayed = repository
                .find_commit(replayed_oid)
                .map_err(|error| git_error("could not read a replayed commit", error))?;
        }

        let tip = replayed.id();
        if tip == head_target {
            // Every replayed change was already in the target.
            return Ok(RebaseIntegrationOutcome::Rebased(tip));
        }

        let mut transaction = repository
            .transaction()
            .map_err(|error| git_error("could not start the replay branch update", error))?;
        transaction
            .lock_ref(&branch_refname)
            .map_err(|error| git_error("could not lock the branch for the replay", error))?;
        let locked_target = repository
            .find_reference(&branch_refname)
            .map_err(|error| git_error("could not re-read the locked branch", error))?
            .target()
            .ok_or_else(|| LoomError::invalid_state("the locked branch has no target commit"))?;
        if locked_target != head_target {
            return Err(LoomError::conflict(format!(
                "Git branch changed before the replay: expected {head_target}, found {locked_target}"
            )));
        }

        let mut checkout = CheckoutBuilder::new();
        checkout.safe().update_index(true);
        repository
            .checkout_tree(replayed.as_object(), Some(&mut checkout))
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::RecoveryRequired,
                    format!(
                        "safe checkout of the replayed revision {tip} failed; the branch remains at {head_target} and checkout state was preserved: {error}"
                    ),
                    true,
                )
            })?;
        transaction
            .set_target(
                &branch_refname,
                tip,
                None,
                "loom: replay committed changes onto their integration target",
            )
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::RecoveryRequired,
                    format!(
                        "could not update the branch to the replayed revision {tip}; checkout state was preserved for recovery: {error}"
                    ),
                    true,
                )
            })?;
        transaction.commit().map_err(|error| {
            LoomError::new(
                ErrorCode::RecoveryRequired,
                format!(
                    "could not commit the branch update to the replayed revision {tip}; checkout state was preserved for recovery: {error}"
                ),
                true,
            )
        })?;

        Ok(RebaseIntegrationOutcome::Rebased(tip))
    }

    /// The full commit id `revision` names in this checkout.
    ///
    /// A malformed revision is reported as an invalid request and a well-formed
    /// one that names no commit here as a VCS failure, so a caller can refuse a
    /// target before acting on it instead of failing half-way.
    pub fn resolve_revision(&self, revision: &str) -> Result<String> {
        let repository = self.repository()?;
        let commit = resolve_commit(&repository, revision, "target")?;
        Ok(commit.id().to_string())
    }

    /// Moves the checked-out branch back to a revision it held before.
    ///
    /// A caller uses this to undo commits it just created, for example a replay
    /// whose result failed validation. The checkout has to be clean and free of
    /// another Git operation; the target revision is checked out with Git's safe
    /// strategy, so a checkout that would overwrite a tracked file is refused
    /// with the blocking paths and nothing is moved.
    pub fn restore_branch_to_revision(&self, revision: &str) -> Result<()> {
        let repository = self.repository()?;
        if repository.state() != RepositoryState::Clean {
            return Err(LoomError::new(
                ErrorCode::RecoveryRequired,
                "cannot restore a revision while another Git operation is in progress",
                true,
            ));
        }
        let head = repository
            .head()
            .map_err(|error| git_error("could not read Git HEAD", error))?;
        if !head.is_branch() {
            return Err(LoomError::invalid_state(
                "cannot restore the revision of a detached or non-local Git HEAD",
            ));
        }
        let branch_refname = head
            .name()
            .map_err(|error| git_error("could not read the Git branch name", error))?
            .to_owned();
        let head_target = head.target().ok_or_else(|| {
            LoomError::invalid_state("the checked-out Git branch does not point to a commit")
        })?;
        let blocking = blocking_parent_checkout_paths(&repository)?;
        if !blocking.is_empty() {
            return Err(LoomError::conflict(format!(
                "cannot restore a revision in a Git checkout with staged, modified, untracked, or unreadable files: {}",
                blocking.join(", ")
            )));
        }
        let commit = resolve_commit(&repository, revision, "restore target")?;
        if commit.id() == head_target {
            return Ok(());
        }

        let mut transaction = repository
            .transaction()
            .map_err(|error| git_error("could not start the restore branch update", error))?;
        transaction
            .lock_ref(&branch_refname)
            .map_err(|error| git_error("could not lock the branch for the restore", error))?;
        let locked_target = repository
            .find_reference(&branch_refname)
            .map_err(|error| git_error("could not re-read the locked branch", error))?
            .target()
            .ok_or_else(|| LoomError::invalid_state("the locked branch has no target commit"))?;
        if locked_target != head_target {
            return Err(LoomError::conflict(format!(
                "Git branch changed before the restore: expected {head_target}, found {locked_target}"
            )));
        }

        let mut checkout = CheckoutBuilder::new();
        checkout.safe().update_index(true);
        repository
            .checkout_tree(commit.as_object(), Some(&mut checkout))
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::RecoveryRequired,
                    format!(
                        "safe checkout of the restored revision {} failed; the branch remains at {head_target} and checkout state was preserved: {error}",
                        commit.id()
                    ),
                    true,
                )
            })?;
        transaction
            .set_target(
                &branch_refname,
                commit.id(),
                None,
                "loom: restore the checkout to the revision it held before",
            )
            .map_err(|error| {
                LoomError::new(
                    ErrorCode::RecoveryRequired,
                    format!(
                        "could not update the branch to the restored revision {}; checkout state was preserved for recovery: {error}",
                        commit.id()
                    ),
                    true,
                )
            })?;
        transaction.commit().map_err(|error| {
            LoomError::new(
                ErrorCode::RecoveryRequired,
                format!(
                    "could not commit the branch update to the restored revision {}; checkout state was preserved for recovery: {error}",
                    commit.id()
                ),
                true,
            )
        })?;
        Ok(())
    }
}
