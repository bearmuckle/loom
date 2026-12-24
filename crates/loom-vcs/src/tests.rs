use std::{fs, path::PathBuf, process::Command};

use loom_core::AgentSessionId;

use super::*;

fn repository() -> (GitService, PathBuf) {
    let root = std::env::temp_dir().join(format!("loom-git-{}", AgentSessionId::new()));
    fs::create_dir(&root).unwrap();
    run(&root, &["init", "-q"]);
    run(&root, &["config", "user.email", "loom@example.test"]);
    run(&root, &["config", "user.name", "Loom Test"]);
    fs::write(root.join("README.md"), "before\n").unwrap();
    run(&root, &["add", "--", "README.md"]);
    run(&root, &["commit", "-qm", "initial"]);
    (GitService::open(&root).unwrap(), root)
}

fn run(root: &Path, arguments: &[&str]) {
    assert!(
        Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_COMMON_DIR")
            .args(arguments)
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
}

fn descendant_commit(git: &GitService, root: &Path) -> (Oid, String, String) {
    let parent_branch = git.current_branch().unwrap().unwrap();
    let child_branch = format!("codex/ff-{}", loom_core::RepositoryId::new());
    run(root, &["checkout", "-qb", &child_branch]);
    fs::write(root.join("README.md"), "after\n").unwrap();
    run(root, &["add", "--", "README.md"]);
    run(root, &["commit", "-qm", "child change"]);
    let target = git.repository().unwrap().head().unwrap().target().unwrap();
    run(root, &["checkout", "-q", &parent_branch]);
    (target, child_branch, parent_branch)
}

#[test]
fn local_state_reports_uncommitted_files_and_commits_no_remote_has() {
    let (git, root) = repository();
    let clean = git.local_state().unwrap();
    // The seed commit is on no remote, and there is no remote at all.
    assert!(!clean.has_remote);
    assert_eq!(clean.uncommitted_files, 0);
    assert_eq!(clean.unpushed.len(), 1);
    assert_eq!(clean.unpushed[0].commits, 1);
    assert!(!clean.unpushed[0].has_upstream);

    // A clone of it has the remote and nothing local.
    let clone_root = std::env::temp_dir().join(format!("loom-git-{}", AgentSessionId::new()));
    run(
        &root,
        &[
            "clone",
            "-q",
            root.to_str().unwrap(),
            clone_root.to_str().unwrap(),
        ],
    );
    let clone = GitService::open(&clone_root).unwrap();
    let state = clone.local_state().unwrap();
    assert!(state.has_remote);
    assert!(state.is_fully_pushed());

    // Work in the clone is reported until it is on the remote.
    fs::write(clone_root.join("new.txt"), "x").unwrap();
    run(&clone_root, &["config", "user.email", "loom@example.test"]);
    run(&clone_root, &["config", "user.name", "Loom Test"]);
    assert_eq!(clone.local_state().unwrap().uncommitted_files, 1);
    run(&clone_root, &["add", "--", "new.txt"]);
    run(&clone_root, &["commit", "-qm", "local"]);
    let state = clone.local_state().unwrap();
    assert_eq!(state.uncommitted_files, 0);
    assert_eq!(state.unpushed.len(), 1);
    assert_eq!(state.unpushed[0].commits, 1);
    assert!(state.unpushed[0].has_upstream);
    assert!(!state.is_fully_pushed());

    let _ = fs::remove_dir_all(clone_root);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cloning_creates_an_independent_working_tree() {
    let (source, source_root) = repository();
    let destination =
        std::env::temp_dir().join(format!("loom-git-clone-{}", loom_core::RepositoryId::new()));
    let cloned =
        GitService::clone_from(source.root().to_string_lossy(), &destination, None).unwrap();
    fs::write(cloned.root().join("README.md"), "changed in clone\n").unwrap();
    assert_eq!(
        fs::read_to_string(source.root().join("README.md")).unwrap(),
        "before\n"
    );
    assert!(!cloned.status().unwrap().clean);
    fs::remove_dir_all(destination).unwrap();
    fs::remove_dir_all(source_root).unwrap();
}

/// The token path builds its own fetch options, with the credential callback
/// and the shared proxy options attached. A local source never asks for
/// credentials, so this cannot prove the callback answers a real remote, but
/// it does prove the options still clone over the local transport, and that
/// the token is not required to reach the checkout.
#[test]
fn clone_with_a_supplied_token_clones_a_local_source() {
    let (source, source_root) = repository();
    let destination =
        std::env::temp_dir().join(format!("loom-git-token-{}", loom_core::RepositoryId::new()));
    let cloned = GitService::clone_from_authenticated(
        source.root().to_string_lossy(),
        &destination,
        Some("HEAD"),
        Some("test-token"),
    )
    .unwrap();
    // The requested revision was resolved and checked out by the clone.
    assert_eq!(
        cloned.status().unwrap().head.as_deref(),
        source.status().unwrap().head.as_deref()
    );
    assert!(cloned.status().unwrap().clean);
    fs::remove_dir_all(destination).unwrap();
    fs::remove_dir_all(source_root).unwrap();
}

/// A plain fast-forward push of `branch` to `refs/heads/<branch>`.
fn branch_push(branch: &str) -> BranchPush<'_> {
    BranchPush {
        branch,
        remote_branch: None,
        lease: None,
        dry_run: false,
    }
}

#[test]
fn pushing_a_branch_updates_the_origin_remote() {
    let (git, root) = repository();
    let bare =
        std::env::temp_dir().join(format!("loom-git-bare-{}", loom_core::RepositoryId::new()));
    Repository::init_bare(&bare).unwrap();
    run(&root, &["remote", "add", "origin", bare.to_str().unwrap()]);
    let branch = git.current_branch().unwrap().unwrap();
    let tip = git
        .repository()
        .unwrap()
        .head()
        .unwrap()
        .target()
        .unwrap()
        .to_string();
    let report = git
        .push_branch_authenticated(
            branch_push(&branch),
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap();
    let pushed = Repository::open_bare(&bare).unwrap();
    let remote_tip = pushed
        .find_reference(&format!("refs/heads/{branch}"))
        .unwrap()
        .target()
        .unwrap()
        .to_string();
    assert_eq!(remote_tip, tip);
    // The report states the update that reached the remote, and the ref it
    // replaced did not exist before it.
    assert_eq!(report.refname, format!("refs/heads/{branch}"));
    assert_eq!(report.revision.as_deref(), Some(tip.as_str()));
    assert_eq!(report.previous_revision, None);
    assert_eq!(report.commits, None);
    assert_eq!(report.fast_forward, None);
    assert!(!report.deleted);
    assert!(!report.dry_run);
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn pushing_rejects_invalid_or_missing_branches() {
    let (git, root) = repository();
    let bare =
        std::env::temp_dir().join(format!("loom-git-bare-{}", loom_core::RepositoryId::new()));
    Repository::init_bare(&bare).unwrap();
    run(&root, &["remote", "add", "origin", bare.to_str().unwrap()]);
    assert!(
        git.push_branch_authenticated(
            branch_push("bad name"),
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE
        )
        .is_err()
    );
    assert!(
        git.push_branch_authenticated(
            branch_push("does-not-exist"),
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE
        )
        .is_err()
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

/// Amends the checkout's tip, so the branch no longer descends from the
/// revision the origin already has: the shape a linearised branch has.
fn amend_branch_tip(git: &GitService, root: &Path) -> Oid {
    fs::write(root.join("README.md"), "rewritten\n").unwrap();
    run(root, &["add", "--", "README.md"]);
    run(root, &["commit", "-q", "--amend", "-m", "rewritten"]);
    git.repository().unwrap().head().unwrap().target().unwrap()
}

/// The revision a bare origin holds for `branch`.
fn remote_tip(bare: &Path, branch: &str) -> Oid {
    Repository::open_bare(bare)
        .unwrap()
        .find_reference(&format!("refs/heads/{branch}"))
        .unwrap()
        .target()
        .unwrap()
}

#[test]
fn force_pushing_with_a_matching_lease_rewrites_the_remote_ref() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let bare = origin_remote(&git, &root, &branch);
    let previous = remote_tip(&bare, &branch).to_string();
    let rewritten = amend_branch_tip(&git, &root);

    // Without a lease the update stays fast-forward-only.
    let refused = git
        .push_branch_authenticated(
            branch_push(&branch),
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap_err();
    assert!(
        refused.message.contains("cannot push non-fastforwardable"),
        "{}",
        refused.message
    );
    assert_eq!(remote_tip(&bare, &branch).to_string(), previous);

    let report = git
        .push_branch_authenticated(
            BranchPush {
                lease: Some(&previous),
                ..branch_push(&branch)
            },
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap();
    assert_eq!(report.refname, format!("refs/heads/{branch}"));
    assert_eq!(report.previous_revision.as_deref(), Some(previous.as_str()));
    assert_eq!(
        report.revision.as_deref(),
        Some(rewritten.to_string().as_str())
    );
    assert_eq!(report.commits, Some(1));
    assert_eq!(report.fast_forward, Some(false));
    assert_eq!(remote_tip(&bare, &branch), rewritten);
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn force_pushing_with_a_mismatched_lease_is_refused() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let bare = origin_remote(&git, &root, &branch);
    let previous = remote_tip(&bare, &branch).to_string();
    let rewritten = amend_branch_tip(&git, &root).to_string();

    // The lease names the rewritten tip, while the remote still holds the
    // revision it replaced.
    let refused = git
        .push_branch_authenticated(
            BranchPush {
                lease: Some(&rewritten),
                ..branch_push(&branch)
            },
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Conflict);
    assert!(
        refused
            .message
            .contains(&format!("is at {previous}, not at the lease {rewritten}")),
        "{}",
        refused.message
    );
    assert_eq!(remote_tip(&bare, &branch).to_string(), previous);
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn force_pushing_a_branch_the_remote_does_not_have_is_refused() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let bare = origin_remote(&git, &root, &branch);
    let tip = git
        .repository()
        .unwrap()
        .head()
        .unwrap()
        .target()
        .unwrap()
        .to_string();
    run(&root, &["checkout", "-qb", "loom/new"]);

    let refused = git
        .push_branch_authenticated(
            BranchPush {
                lease: Some(&tip),
                ..branch_push("loom/new")
            },
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Conflict);
    assert!(
        refused.message.contains("does not exist, so the lease"),
        "{}",
        refused.message
    );
    assert!(
        Repository::open_bare(&bare)
            .unwrap()
            .find_reference("refs/heads/loom/new")
            .is_err()
    );
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn force_pushing_counts_against_a_previous_revision_the_checkout_lacks() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let bare = origin_remote(&git, &root, &branch);
    // The remote moves on in another clone, so the revision the lease names is
    // not in this checkout and has to be fetched to measure the range.
    advance_origin(&bare, &branch, 1);
    let moved = remote_tip(&bare, &branch);
    let rewritten = amend_branch_tip(&git, &root);
    assert!(
        !git.repository().unwrap().odb().unwrap().exists(moved),
        "the checkout unexpectedly holds {moved}"
    );

    let report = git
        .push_branch_authenticated(
            BranchPush {
                lease: Some(&moved.to_string()),
                ..branch_push(&branch)
            },
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap();
    assert_eq!(
        report.previous_revision.as_deref(),
        Some(moved.to_string().as_str())
    );
    assert_eq!(
        report.revision.as_deref(),
        Some(rewritten.to_string().as_str())
    );
    assert_eq!(report.commits, Some(1));
    assert_eq!(remote_tip(&bare, &branch), rewritten);
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

/// The revision a repository (bare or not) holds for the full ref name
/// `refname`.
fn remote_ref(repository: &Path, refname: &str) -> String {
    Repository::open(repository)
        .unwrap()
        .find_reference(refname)
        .unwrap()
        .target()
        .unwrap()
        .to_string()
}

#[test]
fn pushing_to_a_remote_branch_name_updates_that_ref() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let bare = origin_remote(&git, &root, &branch);
    let previous = remote_tip(&bare, &branch);
    write_commit(&root, "remote-name.txt", "remote name\n", "remote name");
    let first = head_revision(&git);

    let report = git
        .push_branch_authenticated(
            BranchPush {
                branch: &branch,
                remote_branch: Some("loom/remote"),
                lease: None,
                dry_run: false,
            },
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap();
    // The report names the target ref, and the local branch's own remote ref
    // was not touched by this push.
    assert_eq!(report.refname, "refs/heads/loom/remote");
    assert_eq!(report.previous_revision, None);
    assert_eq!(report.revision.as_deref(), Some(first.as_str()));
    assert_eq!(report.commits, None);
    assert_eq!(report.fast_forward, None);
    assert_eq!(remote_tip(&bare, "loom/remote").to_string(), first);
    assert_eq!(remote_tip(&bare, &branch), previous);

    // A second push to the same target ref is a fast-forward.
    write_commit(&root, "remote-name.txt", "second\n", "second remote name");
    let second = head_revision(&git);
    let report = git
        .push_branch_authenticated(
            BranchPush {
                branch: &branch,
                remote_branch: Some("loom/remote"),
                lease: None,
                dry_run: false,
            },
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap();
    assert_eq!(report.previous_revision.as_deref(), Some(first.as_str()));
    assert_eq!(report.revision.as_deref(), Some(second.as_str()));
    assert_eq!(report.commits, Some(1));
    assert_eq!(report.fast_forward, Some(true));
    assert_eq!(remote_tip(&bare, "loom/remote").to_string(), second);

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn a_dry_run_push_reports_the_update_without_touching_the_remote() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let bare = origin_remote(&git, &root, &branch);
    let previous = remote_tip(&bare, &branch).to_string();
    write_commit(&root, "dry-run.txt", "dry run\n", "dry run change");
    let revision = head_revision(&git);

    let report = git
        .push_branch_authenticated(
            BranchPush {
                branch: &branch,
                remote_branch: None,
                lease: None,
                dry_run: true,
            },
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap();
    assert!(report.dry_run);
    assert!(!report.deleted);
    assert_eq!(report.previous_revision.as_deref(), Some(previous.as_str()));
    assert_eq!(report.revision.as_deref(), Some(revision.as_str()));
    assert_eq!(report.commits, Some(1));
    assert_eq!(report.fast_forward, Some(true));
    // The same report a push would produce, with the remote left as it was.
    assert_eq!(remote_tip(&bare, &branch).to_string(), previous);

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn deleting_a_remote_ref_removes_it_and_reports_the_previous_revision() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let bare = origin_remote(&git, &root, &branch);
    let previous = remote_tip(&bare, &branch).to_string();
    let refname = format!("refs/heads/{branch}");

    let dry_run = git
        .delete_remote_ref_authenticated(
            &refname,
            true,
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap();
    assert!(dry_run.deleted);
    assert!(dry_run.dry_run);
    assert_eq!(dry_run.revision, None);
    assert_eq!(remote_tip(&bare, &branch).to_string(), previous);

    let report = git
        .delete_remote_ref_authenticated(
            &refname,
            false,
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap();
    assert_eq!(report.refname, refname);
    assert!(report.deleted);
    assert!(!report.dry_run);
    assert_eq!(report.previous_revision.as_deref(), Some(previous.as_str()));
    assert_eq!(report.revision, None);
    assert_eq!(report.commits, None);
    assert_eq!(report.fast_forward, None);
    assert!(
        Repository::open_bare(&bare)
            .unwrap()
            .find_reference(&refname)
            .is_err()
    );

    // The ref is gone, so there is nothing left to delete.
    let absent = git
        .delete_remote_ref_authenticated(
            &refname,
            false,
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap_err();
    assert_eq!(absent.code, ErrorCode::NotFound);
    assert!(absent.message.contains(&refname), "{}", absent.message);

    let invalid = git
        .delete_remote_ref_authenticated(
            "not a ref name",
            false,
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap_err();
    assert_eq!(invalid.code, ErrorCode::InvalidRequest);

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn pushing_a_tag_creates_the_remote_tag() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let bare = origin_remote(&git, &root, &branch);
    run(&root, &["tag", "-a", "v1", "-m", "release v1"]);
    let tag_object = remote_ref(&root, "refs/tags/v1");

    let report = git
        .push_tag_authenticated("v1", false, "test-token", DEFAULT_REMOTE_REFRESH_DEADLINE)
        .unwrap();
    assert_eq!(report.refname, "refs/tags/v1");
    assert_eq!(report.previous_revision, None);
    // The tag object itself is pushed, not the commit it peels to.
    assert_eq!(report.revision.as_deref(), Some(tag_object.as_str()));
    assert_eq!(report.commits, None);
    assert_eq!(report.fast_forward, None);
    assert!(!report.deleted);
    assert_eq!(remote_ref(&bare, "refs/tags/v1"), tag_object);

    // Recreating the tag locally and asking for a dry run measures the peeled
    // commit range and leaves the remote tag where it was.
    write_commit(&root, "tagged.txt", "tagged\n", "tagged change");
    run(&root, &["tag", "-f", "-a", "v1", "-m", "release v1 moved"]);
    let moved = remote_ref(&root, "refs/tags/v1");
    let dry_run = git
        .push_tag_authenticated("v1", true, "test-token", DEFAULT_REMOTE_REFRESH_DEADLINE)
        .unwrap();
    assert!(dry_run.dry_run);
    assert_eq!(
        dry_run.previous_revision.as_deref(),
        Some(tag_object.as_str())
    );
    assert_eq!(dry_run.revision.as_deref(), Some(moved.as_str()));
    assert_eq!(dry_run.commits, Some(1));
    assert_eq!(remote_ref(&bare, "refs/tags/v1"), tag_object);

    assert!(
        git.push_tag_authenticated(
            "absent",
            false,
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE
        )
        .is_err()
    );
    assert!(
        git.push_tag_authenticated(
            "bad tag",
            false,
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE
        )
        .is_err()
    );

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn remote_refs_lists_heads_and_tags_with_branch_tracking() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let bare = origin_remote(&git, &root, &branch);
    run(&root, &["tag", "-a", "v1", "-m", "release v1"]);
    git.push_tag_authenticated("v1", false, "test-token", DEFAULT_REMOTE_REFRESH_DEADLINE)
        .unwrap();
    advance_origin(&bare, &branch, 2);

    let report = git
        .remote_refs_authenticated(Some(&branch), "test-token", DEFAULT_REMOTE_REFRESH_DEADLINE)
        .unwrap();
    assert_eq!(report.remote, "origin");
    assert_eq!(
        report.heads,
        vec![RemoteRef {
            refname: format!("refs/heads/{branch}"),
            revision: remote_tip(&bare, &branch).to_string(),
        }]
    );
    // Only the tag itself is listed; its peeled `^{}` entry is not a ref.
    assert_eq!(report.tags.len(), 1);
    assert_eq!(report.tags[0].refname, "refs/tags/v1");
    let tracking = report.tracking.expect("tracking for the local branch");
    assert_eq!(tracking.branch, branch);
    assert_eq!(tracking.local_revision, head_revision(&git));
    assert_eq!(
        tracking.remote_revision,
        remote_tip(&bare, &branch).to_string()
    );
    assert_eq!((tracking.ahead, tracking.behind), (0, 2));

    // Without a branch name nothing is tracked, and a branch name the remote
    // does not advertise has no remote head to track against.
    assert!(
        git.remote_refs_authenticated(None, "test-token", DEFAULT_REMOTE_REFRESH_DEADLINE)
            .unwrap()
            .tracking
            .is_none()
    );
    assert!(
        git.remote_refs_authenticated(
            Some("loom/absent"),
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE
        )
        .unwrap()
        .tracking
        .is_none()
    );

    // A remote head with no local branch of that name has nothing to compare.
    git.push_branch_authenticated(
        BranchPush {
            branch: &branch,
            remote_branch: Some("loom/only-remote"),
            lease: None,
            dry_run: false,
        },
        "test-token",
        DEFAULT_REMOTE_REFRESH_DEADLINE,
    )
    .unwrap();
    let report = git
        .remote_refs_authenticated(
            Some("loom/only-remote"),
            "test-token",
            DEFAULT_REMOTE_REFRESH_DEADLINE,
        )
        .unwrap();
    assert!(report.tracking.is_none());
    assert!(
        report
            .heads
            .iter()
            .any(|head| head.refname == "refs/heads/loom/only-remote")
    );

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn remote_refresh_reports_drift_from_the_fetched_default_branch() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let base = git
        .repository()
        .unwrap()
        .head()
        .unwrap()
        .target()
        .unwrap()
        .to_string();
    let bare = origin_remote(&git, &root, &branch);

    let report = git
        .refresh_origin_default_branch(Some(&base), None, DEFAULT_REMOTE_REFRESH_DEADLINE)
        .unwrap();
    assert_eq!(report.remote, "origin");
    assert_eq!(report.default_branch, branch);
    assert_eq!(report.default_branch_revision, base);
    assert_eq!(report.local_revision, base);
    assert_eq!((report.ahead, report.behind), (0, 0));

    advance_origin(&bare, &branch, 3);
    // The cached remote ref still points at the tip the checkout started
    // from until a fetch updates it, which is the trap this API closes.
    assert_eq!(
        git.repository()
            .unwrap()
            .find_reference(&format!("refs/remotes/origin/{branch}"))
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .id()
            .to_string(),
        base
    );

    let report = git
        .refresh_origin_default_branch(Some(&base), None, DEFAULT_REMOTE_REFRESH_DEADLINE)
        .unwrap();
    assert_eq!((report.ahead, report.behind), (0, 3));
    assert_ne!(report.default_branch_revision, base);

    write_commit(&root, "local.txt", "local change\n", "local change");
    let report = git
        .refresh_origin_default_branch(None, None, DEFAULT_REMOTE_REFRESH_DEADLINE)
        .unwrap();
    assert_eq!((report.ahead, report.behind), (1, 3));
    assert_eq!(
        report.local_revision,
        git.repository()
            .unwrap()
            .head()
            .unwrap()
            .target()
            .unwrap()
            .to_string()
    );

    fs::remove_dir_all(bare).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn remote_refresh_reports_a_deadline_and_never_a_cached_ref() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let bare = origin_remote(&git, &root, &branch);
    git.refresh_origin_default_branch(None, None, DEFAULT_REMOTE_REFRESH_DEADLINE)
        .unwrap();

    // A worker that only reports after the deadline is surfaced as a
    // deadline instead of as an answer.
    let (_sender, receiver) = mpsc::channel();
    assert_eq!(
        await_remote_refresh(&receiver, Duration::from_millis(5))
            .unwrap_err()
            .code,
        ErrorCode::DeadlineExceeded
    );
    // A worker that stops without reporting is an internal failure rather
    // than an empty report.
    let (sender, receiver) = mpsc::channel();
    drop(sender);
    assert_eq!(
        await_remote_refresh(&receiver, Duration::from_millis(5))
            .unwrap_err()
            .code,
        ErrorCode::Internal
    );

    // The public refresh degrades on a deadline instead of waiting for the
    // remote indefinitely.
    assert_eq!(
        git.refresh_origin_default_branch(None, None, Duration::ZERO)
            .unwrap_err()
            .code,
        ErrorCode::DeadlineExceeded
    );

    fs::remove_dir_all(bare).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn remote_refresh_fails_instead_of_reporting_a_cached_remote_ref() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let bare = origin_remote(&git, &root, &branch);
    git.refresh_origin_default_branch(None, None, DEFAULT_REMOTE_REFRESH_DEADLINE)
        .unwrap();

    // With an unusable remote the refresh fails even though
    // origin/<branch> is cached locally and looks current.
    run(
        &root,
        &["remote", "set-url", "origin", "/nonexistent/loom-origin"],
    );
    assert_eq!(
        git.refresh_origin_default_branch(None, None, DEFAULT_REMOTE_REFRESH_DEADLINE)
            .unwrap_err()
            .code,
        ErrorCode::Vcs
    );

    run(&root, &["remote", "remove", "origin"]);
    assert_eq!(
        git.refresh_origin_default_branch(None, None, DEFAULT_REMOTE_REFRESH_DEADLINE)
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );

    fs::remove_dir_all(bare).unwrap();
    fs::remove_dir_all(root).unwrap();
}

/// Revision the repository's `HEAD` resolves to.
fn head_revision(git: &GitService) -> String {
    git.repository()
        .unwrap()
        .head()
        .unwrap()
        .target()
        .unwrap()
        .to_string()
}

fn mirror_root() -> PathBuf {
    std::env::temp_dir().join(format!(
        "loom-git-mirror-{}",
        loom_core::RepositoryId::new()
    ))
}

#[test]
fn create_mirror_reports_whether_it_cloned_the_mirror() {
    let (_git, root) = repository();
    let bare = std::env::temp_dir().join(format!(
        "loom-git-mirror-origin-{}",
        loom_core::RepositoryId::new()
    ));
    Repository::init_bare(&bare).unwrap();
    let mirror = mirror_root();

    assert_eq!(
        GitService::create_mirror(&root, &mirror, bare.to_str().unwrap()).unwrap(),
        MirrorCreation::Created
    );
    // A mirror that already exists is not cloned again, so the caller learns
    // that this call knows nothing new about the mirror's contents.
    assert_eq!(
        GitService::create_mirror(&root, &mirror, bare.to_str().unwrap()).unwrap(),
        MirrorCreation::Existing
    );

    fs::remove_dir_all(&mirror).unwrap();
    fs::remove_dir_all(&bare).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn refreshing_a_mirror_moves_its_heads_to_the_fetched_tips() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let bare = origin_remote(&git, &root, &branch);
    let mirror = mirror_root();
    assert_eq!(
        GitService::create_mirror(&root, &mirror, bare.to_str().unwrap()).unwrap(),
        MirrorCreation::Created
    );
    let frozen = head_revision(&GitService::open(&mirror).unwrap());

    advance_origin(&bare, &branch, 2);
    let mirror_git = GitService::open(&mirror).unwrap();
    // A clone reads the mirror's heads, so before the refresh the mirror still
    // hands out the tip it was created from.
    assert_eq!(head_revision(&mirror_git), frozen);
    mirror_git
        .repository()
        .unwrap()
        .reference_symbolic(
            "refs/remotes/origin/HEAD",
            &format!("refs/remotes/origin/{branch}"),
            true,
            "loom test: record the remote default branch",
        )
        .unwrap();

    let report = mirror_git
        .refresh_mirror_heads(None, DEFAULT_REMOTE_REFRESH_DEADLINE)
        .unwrap();
    assert_eq!(report.default_branch, branch);
    assert_ne!(report.default_branch_revision, frozen);
    // The fetched tip is now both the mirror's own head and what a checkout
    // cloned from the mirror starts at.
    assert_eq!(head_revision(&mirror_git), report.default_branch_revision);
    assert!(
        mirror_git
            .repository()
            .unwrap()
            .find_reference("refs/heads/HEAD")
            .is_err(),
        "a symbolic remote ref holds no tip to advance"
    );

    let destination = std::env::temp_dir().join(format!(
        "loom-git-mirror-clone-{}",
        loom_core::RepositoryId::new()
    ));
    let cloned = GitService::clone_from_local(
        &mirror,
        &destination,
        None,
        "https://example.test/owner/name.git",
    )
    .unwrap();
    assert_eq!(head_revision(&cloned), report.default_branch_revision);

    fs::remove_dir_all(destination).unwrap();
    fs::remove_dir_all(&mirror).unwrap();
    fs::remove_dir_all(&bare).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn refreshing_mirror_heads_rejects_a_working_checkout() {
    let (git, root) = repository();
    assert_eq!(
        git.refresh_mirror_heads(None, DEFAULT_REMOTE_REFRESH_DEADLINE)
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn resolving_a_revision_accepts_a_local_tip_or_a_remote_tip() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap().unwrap();
    let bare = origin_remote(&git, &root, &branch);
    let revision = head_revision(&git);
    assert!(git.resolves_revision(&branch));
    assert!(git.resolves_revision(&revision));
    assert!(!git.resolves_revision("loom-unknown-revision"));

    // A remote tip resolves once a fetch has written it, which is the ref a
    // requested revision falls back to.
    let remote_tip = format!("refs/remotes/origin/{branch}");
    git.refresh_origin_default_branch(None, None, DEFAULT_REMOTE_REFRESH_DEADLINE)
        .unwrap();
    assert!(git.resolves_revision(&remote_tip));

    fs::remove_dir_all(bare).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn credential_requests_are_answered_by_their_type() {
    // HTTPS remotes ask for user/password, so the token is the password.
    let userpass = credential_for(
        "https://example.test/owner/repo.git",
        Some("x-access-token"),
        git2::CredentialType::USER_PASS_PLAINTEXT | git2::CredentialType::DEFAULT,
        "test-token",
    )
    .unwrap();
    assert_eq!(
        i64::from(userpass.credtype()),
        i64::from(git2::CredentialType::USER_PASS_PLAINTEXT.bits())
    );

    // SSH remotes ask for a key, which the agent supplies instead of the
    // token. `credtype()` is `i32` on Windows and `u32` elsewhere.
    let ssh = credential_for(
        "ssh://git@example.test/owner/repo.git",
        Some("git"),
        git2::CredentialType::SSH_KEY | git2::CredentialType::SSH_CUSTOM,
        "test-token",
    )
    .unwrap();
    assert_eq!(
        i64::from(ssh.credtype()),
        i64::from(git2::CredentialType::SSH_KEY.bits())
    );

    // Any other request fails with the remote in the message instead of
    // replaying the callback, and never repeats the token.
    let error = match credential_for(
        "ssh://example.test/owner/repo.git",
        None,
        git2::CredentialType::USERNAME,
        "test-token",
    ) {
        Ok(_) => panic!("expected an unsupported credential type failure"),
        Err(error) => error,
    };
    assert!(error.message().contains("unsupported credential type"));
    assert!(
        error
            .message()
            .contains("ssh://example.test/owner/repo.git")
    );
    assert!(!error.message().contains("test-token"));
}

/// The startup hook writes libgit2's two process-global socket timeouts.
///
/// This asserts that the values a binary applies are the documented ones and
/// that applying them again changes nothing. The test reads them back through
/// git2's getters, which are the only observable effect: there is no way to
/// inspect a live connection's timeout without a network, and the ordering
/// the safety contract requires (before any thread is spawned) cannot be
/// reproduced inside a test binary that already runs tests in parallel. The
/// write is therefore the same benign, identical-value write the binaries
/// perform at startup.
#[test]
fn remote_timeout_configuration_applies_and_repeats_its_documented_values() {
    // SAFETY: no test in this crate opens a network connection, and every
    // write below stores the same values, so no concurrent socket stream can
    // observe an inconsistent pair.
    unsafe {
        configure_remote_timeouts();
        assert_eq!(
            git2::opts::get_server_connect_timeout_in_milliseconds().unwrap(),
            REMOTE_CONNECT_TIMEOUT_MS
        );
        assert_eq!(
            git2::opts::get_server_timeout_in_milliseconds().unwrap(),
            REMOTE_TRANSFER_TIMEOUT_MS
        );
    }

    // Applying it a second time is idempotent.
    // SAFETY: as above; the second call stores the same two values.
    unsafe {
        configure_remote_timeouts();
        assert_eq!(
            git2::opts::get_server_connect_timeout_in_milliseconds().unwrap(),
            REMOTE_CONNECT_TIMEOUT_MS
        );
        assert_eq!(
            git2::opts::get_server_timeout_in_milliseconds().unwrap(),
            REMOTE_TRANSFER_TIMEOUT_MS
        );
    }

    // Both bounds are non-zero: libgit2 treats 0 as "no timeout", which is
    // exactly the behaviour this hook replaces. These two relations are
    // properties of the constants, so they are checked when the test is
    // compiled.
    const { assert!(REMOTE_CONNECT_TIMEOUT_MS > 0) };
    const { assert!(REMOTE_TRANSFER_TIMEOUT_MS > 0) };
    const { assert!(REMOTE_CONNECT_TIMEOUT_MS < REMOTE_TRANSFER_TIMEOUT_MS) };
}

#[test]
fn status_and_diff_are_structured() {
    let (git, root) = repository();
    fs::write(root.join("README.md"), "after\n").unwrap();
    fs::write(root.join("new.txt"), "new\n").unwrap();
    let status = git.status().unwrap();
    assert!(!status.clean);
    assert!(status.files.iter().any(|file| file.path == "README.md"));
    let changed = status
        .files
        .iter()
        .find(|file| file.path == "README.md")
        .unwrap();
    assert_eq!(
        (changed.worktree_additions, changed.worktree_deletions),
        (1, 1)
    );
    let diff = git.diff(Some("README.md"), false).unwrap();
    assert!(diff.patch.contains("-before"));
    assert!(diff.patch.contains("+after"));
    assert_eq!(diff.hunks.len(), 1);
    assert_eq!(diff.hunks[0].lines[0].old_line, Some(1));
    assert_eq!(diff.hunks[0].lines[0].new_line, None);
    assert_eq!(diff.hunks[0].lines[1].kind, GitDiffLineKind::Added);
    let untracked = git.diff(Some("new.txt"), false).unwrap();
    assert_eq!(untracked.hunks[0].lines[0].content, "new");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_bounded_diff_keeps_whole_lines_under_counts_that_match_them() {
    let (git, root) = repository();
    let before = (1..=40)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    fs::write(root.join("README.md"), &before).unwrap();
    run(&root, &["add", "--", "README.md"]);
    run(&root, &["commit", "-qm", "many lines"]);
    let after = before
        .replace("line 1\n", "first\n")
        .replace("line 40\n", "last\n");
    fs::write(root.join("README.md"), &after).unwrap();

    let full = git.diff(Some("README.md"), false).unwrap();
    assert_eq!(full.hunks.len(), 2, "patch: {}", full.patch);
    // A budget that lets the last hunk's header and part of its body in.
    let budget = full.patch.rfind("@@ ").unwrap() + 40;
    let limited = git.diff_limited(Some("README.md"), false, budget).unwrap();
    assert!(limited.truncated);
    assert!(full.patch.starts_with(&limited.patch));
    assert_eq!(limited.hunks.len(), 2);
    assert_eq!(
        limited.hunks[0].lines.len(),
        full.hunks[0].lines.len(),
        "a hunk that arrived whole is kept whole"
    );
    assert!(limited.hunks[1].lines.len() < full.hunks[1].lines.len());

    let hunk = limited.hunks.last().unwrap();
    let mut counted = (0u32, 0u32);
    let mut body = String::new();
    for line in &hunk.lines {
        let marker = match line.kind {
            GitDiffLineKind::Added => {
                counted.1 += 1;
                '+'
            }
            GitDiffLineKind::Removed => {
                counted.0 += 1;
                '-'
            }
            GitDiffLineKind::Context => {
                counted.0 += 1;
                counted.1 += 1;
                ' '
            }
        };
        body.push(marker);
        body.push_str(&line.content);
        body.push('\n');
    }
    // The cut hunk declares exactly the lines its patch carries, and those
    // lines end the patch, so the bounded render is a patch a client can
    // display as sent.
    assert_eq!((hunk.old_lines, hunk.new_lines), counted);
    assert!(limited.patch.ends_with(&body));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn revision_diff_includes_commits_and_unstaged_files_with_a_limit() {
    let (git, root) = repository();
    let base = git.repository().unwrap().head().unwrap().target().unwrap();
    fs::write(root.join("committed.txt"), "committed content\n").unwrap();
    run(&root, &["add", "--", "committed.txt"]);
    run(&root, &["commit", "-qm", "commit after base"]);
    fs::write(root.join("unstaged.txt"), "unstaged content\n").unwrap();

    let diff = git.diff_from_revision(&base.to_string(), 4096).unwrap();
    assert!(diff.patch.contains("committed.txt"));
    assert!(diff.patch.contains("+committed content"));
    assert!(diff.patch.contains("unstaged.txt"));
    assert!(diff.patch.contains("+unstaged content"));
    assert!(!diff.truncated);

    let limited = git.diff_from_revision(&base.to_string(), 24).unwrap();
    assert!(limited.truncated);
    assert!(limited.patch.len() <= 24);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn review_stat_names_every_change_without_patch_bodies() {
    let (git, root) = repository();
    fs::write(root.join("removed.txt"), "gone\n").unwrap();
    run(&root, &["add", "--", "removed.txt"]);
    run(&root, &["commit", "-qm", "file to remove later"]);
    let base = git.status().unwrap().head.unwrap();

    fs::remove_file(root.join("removed.txt")).unwrap();
    fs::write(root.join("added.txt"), "one\ntwo\nthree\n").unwrap();
    fs::create_dir(root.join("moved")).unwrap();
    run(&root, &["mv", "README.md", "moved/README.md"]);
    fs::write(root.join("untracked.txt"), "untracked\n").unwrap();
    run(
        &root,
        &["add", "--", "removed.txt", "added.txt", "moved/README.md"],
    );
    run(&root, &["commit", "-qm", "remove, add, and move"]);
    // The review covers the working tree, so an uncommitted line counts.
    fs::write(root.join("added.txt"), "one\ntwo\nthree\nfour\n").unwrap();

    let stats = git.review_stat_from_revision(&base).unwrap();
    let find = |path: &str| {
        stats
            .iter()
            .find(|stat| stat.path == path)
            .unwrap_or_else(|| panic!("review stat should name {path}: {stats:?}"))
    };
    let added = find("added.txt");
    assert_eq!(added.change, GitRevisionChangeKind::New);
    assert_eq!((added.additions, added.deletions), (4, 0));
    let removed = find("removed.txt");
    assert_eq!(removed.change, GitRevisionChangeKind::Deleted);
    assert_eq!(removed.deletions, 1);
    let moved = find("moved/README.md");
    assert_eq!(moved.change, GitRevisionChangeKind::Renamed);
    assert_eq!(moved.original_path.as_deref(), Some("README.md"));
    assert_eq!(find("untracked.txt").change, GitRevisionChangeKind::New);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn review_diff_honours_paths_context_and_byte_budgets() {
    let (git, root) = repository();
    let lines = (1..=10)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    fs::write(root.join("lines.txt"), &lines).unwrap();
    run(&root, &["add", "--", "lines.txt"]);
    run(&root, &["commit", "-qm", "lines to change"]);
    let base = git.status().unwrap().head.unwrap();
    fs::write(
        root.join("lines.txt"),
        lines.replace("line 5\n", "changed line 5\n"),
    )
    .unwrap();
    fs::write(root.join("other.txt"), "other\n").unwrap();
    fs::write(root.join("untracked.txt"), "untracked\n").unwrap();

    let only_lines = vec!["lines.txt".to_owned()];
    let filtered = git
        .review_diff_from_revision(
            &base,
            &GitReviewDiffRequest {
                paths: &only_lines,
                context: 0,
                max_bytes_per_file: 4096,
                max_total_bytes: 64 * 1024,
            },
        )
        .unwrap();
    assert_eq!(filtered.files.len(), 1);
    assert_eq!(filtered.files[0].path, "lines.txt");
    assert_eq!(
        (filtered.files[0].additions, filtered.files[0].deletions),
        (1, 1)
    );
    assert!(filtered.files[0].patch.contains("+changed line 5"));
    assert!(
        !filtered.files[0].patch.contains("\n line 4"),
        "zero context lines carry no unchanged neighbour: {}",
        filtered.files[0].patch
    );
    assert!(!filtered.files[0].patch.contains("untracked"));
    assert!(filtered.truncated_paths.is_empty());
    assert!(filtered.omitted_paths.is_empty());

    // Context lines around the change are what the caller asks for.
    let with_context = git
        .review_diff_from_revision(
            &base,
            &GitReviewDiffRequest {
                paths: &only_lines,
                context: 2,
                max_bytes_per_file: 4096,
                max_total_bytes: 64 * 1024,
            },
        )
        .unwrap();
    assert!(with_context.files[0].patch.contains("\n line 4"));
    assert!(with_context.files[0].patch.contains("\n line 6"));

    // A per-file budget cuts at a line boundary and names the cut.
    let everything = Vec::new();
    let bounded = git
        .review_diff_from_revision(
            &base,
            &GitReviewDiffRequest {
                paths: &everything,
                context: 0,
                max_bytes_per_file: 120,
                max_total_bytes: 64 * 1024,
            },
        )
        .unwrap();
    let lines_file = bounded
        .files
        .iter()
        .find(|file| file.path == "lines.txt")
        .expect("a bounded render still names every path it visited");
    assert!(lines_file.truncated);
    assert!(
        lines_file
            .patch
            .ends_with("read_child_file(task_id, \"lines.txt\", line_start, line_end)]\n"),
        "the cut is named where it happened: {}",
        lines_file.patch
    );
    assert!(bounded.truncated_paths.contains(&"lines.txt".to_owned()));

    // A spent total budget omits the files it never reached, and every
    // path is accounted for either way.
    let omitted = git
        .review_diff_from_revision(
            &base,
            &GitReviewDiffRequest {
                paths: &everything,
                context: 0,
                max_bytes_per_file: 64,
                max_total_bytes: 32,
            },
        )
        .unwrap();
    assert!(!omitted.omitted_paths.is_empty());
    assert_eq!(omitted.files.len() + omitted.omitted_paths.len(), 3);

    // A path outside the checkout is refused instead of read.
    let escaping = vec!["../secret".to_owned()];
    assert_eq!(
        git.review_diff_from_revision(
            &base,
            &GitReviewDiffRequest {
                paths: &escaping,
                context: 0,
                max_bytes_per_file: 4096,
                max_total_bytes: 64 * 1024,
            },
        )
        .unwrap_err()
        .code,
        ErrorCode::WorkspaceAccessDenied
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn separate_changes_produce_navigable_hunks() {
    let (git, root) = repository();
    let before = (1..=30)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    fs::write(root.join("README.md"), &before).unwrap();
    run(&root, &["add", "--", "README.md"]);
    run(&root, &["commit", "-qm", "long file"]);
    let after = before
        .replace("line 1\n", "first\n")
        .replace("line 30\n", "last\n");
    fs::write(root.join("README.md"), after).unwrap();

    let diff = git.diff(Some("README.md"), false).unwrap();
    assert_eq!(diff.hunks.len(), 2);
    assert_eq!(diff.hunks[0].new_start, 1);
    assert!(diff.hunks[1].new_start > 20);
    assert_eq!(diff.hunks[1].lines.last().unwrap().new_line, Some(30));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn binary_changes_have_an_explicit_state() {
    let (git, root) = repository();
    fs::write(root.join("image.bin"), b"\0\x01\x02").unwrap();
    let diff = git.diff(Some("image.bin"), false).unwrap();
    assert!(diff.binary);
    assert!(diff.hunks.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rejects_out_of_scope_diff_paths() {
    let (git, root) = repository();
    assert_eq!(
        git.diff(Some("../secret"), false).unwrap_err().code,
        ErrorCode::WorkspaceAccessDenied
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn branch_awareness_is_available() {
    let (git, root) = repository();
    let branch = git.current_branch().unwrap();
    assert!(branch.is_some());
    assert!(git.branches().unwrap().iter().any(|branch| branch.current));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn clean_head_fast_forward_checks_out_and_advances_branch() {
    let (git, root) = repository();
    let expected = git.repository().unwrap().head().unwrap().target().unwrap();
    let (target, _child_branch, parent_branch) = descendant_commit(&git, &root);

    assert_eq!(git.advance_clean_head(expected, target).unwrap(), target);
    let repository = git.repository().unwrap();
    assert_eq!(repository.head().unwrap().target(), Some(target));
    assert_eq!(
        git.current_branch().unwrap().as_deref(),
        Some(parent_branch.as_str())
    );
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "after\n"
    );
    assert!(git.status().unwrap().clean);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn clean_head_fast_forward_accepts_persisted_revision_strings() {
    let (git, root) = repository();
    let expected = git.repository().unwrap().head().unwrap().target().unwrap();
    let (target, _, _) = descendant_commit(&git, &root);

    assert_eq!(
        git.advance_clean_head_revisions(&expected.to_string(), &target.to_string())
            .unwrap(),
        target.to_string()
    );
    assert_eq!(
        git.repository().unwrap().head().unwrap().target(),
        Some(target)
    );
    assert!(git.status().unwrap().clean);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn clean_head_fast_forward_rejects_stale_expected_head() {
    let (git, root) = repository();
    let expected = git.repository().unwrap().head().unwrap().target().unwrap();
    let (target, child_branch, _) = descendant_commit(&git, &root);
    run(&root, &["checkout", "-q", &child_branch]);

    assert_eq!(
        git.advance_clean_head(expected, target).unwrap_err().code,
        ErrorCode::Conflict
    );
    assert_eq!(
        git.repository().unwrap().head().unwrap().target(),
        Some(target)
    );
    assert!(git.status().unwrap().clean);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn clean_head_fast_forward_rejects_non_descendant_target() {
    let (git, root) = repository();
    let expected = git.repository().unwrap().head().unwrap().target().unwrap();
    let parent_branch = git.current_branch().unwrap().unwrap();
    let unrelated_branch = format!("codex/unrelated-{}", loom_core::RepositoryId::new());
    run(&root, &["checkout", "-q", "--orphan", &unrelated_branch]);
    fs::write(root.join("README.md"), "unrelated\n").unwrap();
    run(&root, &["add", "--", "README.md"]);
    run(&root, &["commit", "-qm", "unrelated change"]);
    let unrelated = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &parent_branch]);

    assert_eq!(
        git.advance_clean_head(expected, unrelated)
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert_eq!(
        git.repository().unwrap().head().unwrap().target(),
        Some(expected)
    );
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "before\n"
    );
    assert!(git.status().unwrap().clean);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn clean_head_fast_forward_rejects_detached_head() {
    let (git, root) = repository();
    let expected = git.repository().unwrap().head().unwrap().target().unwrap();
    git.repository()
        .unwrap()
        .set_head_detached(expected)
        .unwrap();

    assert_eq!(
        git.advance_clean_head(expected, expected).unwrap_err().code,
        ErrorCode::InvalidState
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn clean_head_fast_forward_rejects_dirty_parent_checkout() {
    let (git, root) = repository();
    let expected = git.repository().unwrap().head().unwrap().target().unwrap();
    let (target, _, _) = descendant_commit(&git, &root);
    fs::write(root.join("README.md"), "local change\n").unwrap();

    assert_eq!(
        git.advance_clean_head(expected, target).unwrap_err().code,
        ErrorCode::Conflict
    );
    assert_eq!(
        git.repository().unwrap().head().unwrap().target(),
        Some(expected)
    );
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "local change\n"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn clean_head_fast_forward_ignores_ignored_build_output() {
    let (git, root) = repository();
    fs::write(root.join(".gitignore"), "target/\n").unwrap();
    run(&root, &["add", "--", ".gitignore"]);
    run(&root, &["commit", "-qm", "ignore build output"]);
    let expected = git.repository().unwrap().head().unwrap().target().unwrap();
    let (target, _, _) = descendant_commit(&git, &root);
    fs::create_dir_all(root.join("target")).unwrap();
    fs::write(root.join("target/artifact"), "build output\n").unwrap();

    // Ignored build output is in neither revision, so it must not block a
    // fast-forward and must be left untouched.
    assert_eq!(git.advance_clean_head(expected, target).unwrap(), target);
    assert_eq!(
        git.repository().unwrap().head().unwrap().target(),
        Some(target)
    );
    assert_eq!(
        fs::read_to_string(root.join("target/artifact")).unwrap(),
        "build output\n"
    );
    fs::remove_dir_all(root).unwrap();
}

fn write_commit(root: &Path, file: &str, content: &str, message: &str) {
    fs::write(root.join(file), content).unwrap();
    run(root, &["add", "--", file]);
    run(root, &["commit", "-qm", message]);
}

/// Points the checkout's `origin` at a fresh bare repository that already
/// holds `branch` at the checkout's current revision, and records the
/// remote's default branch the way a clone would.
fn origin_remote(git: &GitService, root: &Path, branch: &str) -> PathBuf {
    let bare = std::env::temp_dir().join(format!(
        "loom-git-origin-{}",
        loom_core::RepositoryId::new()
    ));
    let repository = Repository::init_bare(&bare).unwrap();
    repository
        .set_head(&format!("refs/heads/{branch}"))
        .unwrap();
    drop(repository);
    run(root, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git.push_branch_authenticated(
        BranchPush {
            branch,
            remote_branch: None,
            lease: None,
            dry_run: false,
        },
        "test-token",
        DEFAULT_REMOTE_REFRESH_DEADLINE,
    )
    .unwrap();
    git.repository()
        .unwrap()
        .reference_symbolic(
            "refs/remotes/origin/HEAD",
            &format!("refs/remotes/origin/{branch}"),
            true,
            "loom test: record the remote default branch",
        )
        .unwrap();
    bare
}

/// Adds `count` commits to `branch` on the origin through a second clone,
/// so a checkout that does not fetch falls behind by exactly that many
/// commits without any network access.
fn advance_origin(bare: &Path, branch: &str, count: usize) {
    let work = std::env::temp_dir().join(format!(
        "loom-git-origin-work-{}",
        loom_core::RepositoryId::new()
    ));
    GitService::clone_from(bare.to_str().unwrap(), &work, None).unwrap();
    run(&work, &["config", "user.email", "loom@example.test"]);
    run(&work, &["config", "user.name", "Loom Test"]);
    for index in 0..count {
        write_commit(
            &work,
            &format!("upstream-{index}.txt"),
            "upstream change\n",
            &format!("upstream change {index}"),
        );
    }
    run(&work, &["push", "-q", "origin", branch]);
    fs::remove_dir_all(work).unwrap();
}

#[test]
fn merge_integration_fast_forwards_a_descendant_child() {
    let (git, root) = repository();
    let expected = git.repository().unwrap().head().unwrap().target().unwrap();
    let (target, _, _) = descendant_commit(&git, &root);

    assert_eq!(
        git.integrate_merge(expected, target, "integrate child")
            .unwrap(),
        MergeIntegrationOutcome::FastForward(target)
    );
    assert_eq!(
        git.repository().unwrap().head().unwrap().target(),
        Some(target)
    );
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "after\n"
    );
    assert!(git.status().unwrap().clean);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn merge_integration_merges_an_advanced_parent_without_conflict() {
    let (git, root) = repository();
    let parent_branch = git.current_branch().unwrap().unwrap();
    let child_branch = format!("codex/child-{}", loom_core::RepositoryId::new());
    run(&root, &["checkout", "-qb", &child_branch]);
    write_commit(&root, "child.txt", "child\n", "child change");
    let child = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &parent_branch]);
    write_commit(&root, "README.md", "parent advanced\n", "parent change");
    let parent_advanced = git.repository().unwrap().head().unwrap().target().unwrap();

    let MergeIntegrationOutcome::Merged(merge) = git
        .integrate_merge(parent_advanced, child, "integrate child")
        .unwrap()
    else {
        panic!("expected a clean merge commit");
    };
    let repository = git.repository().unwrap();
    assert_eq!(repository.head().unwrap().target(), Some(merge));
    let commit = repository.find_commit(merge).unwrap();
    assert_eq!(commit.parent_count(), 2);
    assert_eq!(commit.parent_id(0).unwrap(), parent_advanced);
    assert_eq!(commit.parent_id(1).unwrap(), child);
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "parent advanced\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("child.txt")).unwrap(),
        "child\n"
    );
    assert!(git.status().unwrap().clean);
    assert_eq!(
        git.integrate_merge(merge, child, "integrate child")
            .unwrap(),
        MergeIntegrationOutcome::AlreadyPresent
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn merge_integration_reports_conflicts_without_touching_the_checkout() {
    let (git, root) = repository();
    let parent_branch = git.current_branch().unwrap().unwrap();
    let child_branch = format!("codex/child-{}", loom_core::RepositoryId::new());
    let base = git.repository().unwrap().head().unwrap().target().unwrap();
    assert!(
        git.is_ancestor_revision(&base.to_string(), &base.to_string())
            .unwrap()
    );
    run(&root, &["checkout", "-qb", &child_branch]);
    write_commit(&root, "README.md", "child version\n", "child change");
    let child = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &parent_branch]);
    write_commit(&root, "README.md", "parent version\n", "parent change");
    let parent_advanced = git.repository().unwrap().head().unwrap().target().unwrap();

    assert_eq!(
        git.integrate_merge(parent_advanced, child, "integrate child")
            .unwrap(),
        MergeIntegrationOutcome::Conflicted(vec!["README.md".to_owned()])
    );
    let repository = git.repository().unwrap();
    assert_eq!(repository.head().unwrap().target(), Some(parent_advanced));
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "parent version\n"
    );
    let status = git.status().unwrap();
    assert!(status.clean);
    assert!(status.conflicts.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rebase_replays_a_child_branch_onto_the_target_and_keeps_its_message() {
    let (git, root) = repository();
    let parent_branch = git.current_branch().unwrap().unwrap();
    let child_branch = format!("codex/replay-{}", loom_core::RepositoryId::new());
    run(&root, &["checkout", "-qb", &child_branch]);
    write_commit(
        &root,
        "child.txt",
        "child\n",
        "feat: child change\n\nwhy the child changed",
    );
    let child = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &parent_branch]);
    write_commit(&root, "parent.txt", "parent\n", "parent change");
    let parent_advanced = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &child_branch]);

    let RebaseIntegrationOutcome::Rebased(tip) = git
        .rebase_onto_revision(&parent_advanced.to_string())
        .unwrap()
    else {
        panic!("expected the child branch to be replayed");
    };
    assert_ne!(tip, child, "the replayed revision is a new commit");
    let repository = git.repository().unwrap();
    assert_eq!(repository.head().unwrap().target(), Some(tip));
    assert_eq!(
        git.current_branch().unwrap().as_deref(),
        Some(child_branch.as_str())
    );
    let commit = repository.find_commit(tip).unwrap();
    assert_eq!(commit.parent_count(), 1);
    assert_eq!(commit.parent_id(0).unwrap(), parent_advanced);
    assert_eq!(commit.author().name().unwrap(), "Loom Test");
    assert_eq!(
        git.commit_message(&tip.to_string()).unwrap(),
        "feat: child change\n\nwhy the child changed\n"
    );
    assert!(
        git.is_ancestor_revision(&parent_advanced.to_string(), &tip.to_string())
            .unwrap()
    );
    assert_eq!(
        fs::read_to_string(root.join("child.txt")).unwrap(),
        "child\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("parent.txt")).unwrap(),
        "parent\n"
    );
    let status = git.status().unwrap();
    assert!(status.clean);
    assert!(status.conflicts.is_empty());
    assert!(!git.operation_in_progress().unwrap());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rebase_reports_conflicts_without_touching_the_checkout() {
    let (git, root) = repository();
    let parent_branch = git.current_branch().unwrap().unwrap();
    let child_branch = format!("codex/replay-conflict-{}", loom_core::RepositoryId::new());
    run(&root, &["checkout", "-qb", &child_branch]);
    write_commit(&root, "README.md", "child version\n", "child change");
    let child = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &parent_branch]);
    write_commit(&root, "README.md", "parent version\n", "parent change");
    let parent_advanced = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &child_branch]);

    assert_eq!(
        git.rebase_onto_revision(&parent_advanced.to_string())
            .unwrap(),
        RebaseIntegrationOutcome::Conflicted(vec!["README.md".to_owned()])
    );
    let repository = git.repository().unwrap();
    assert_eq!(repository.head().unwrap().target(), Some(child));
    assert_eq!(repository.state(), RepositoryState::Clean);
    assert!(!root.join(".git").join("rebase-merge").exists());
    assert!(!root.join(".git").join("REBASE_HEAD").exists());
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "child version\n"
    );
    let status = git.status().unwrap();
    assert!(status.clean);
    assert!(status.conflicts.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rebase_leaves_a_branch_that_merges_its_own_history_to_the_caller() {
    let (git, root) = repository();
    let parent_branch = git.current_branch().unwrap().unwrap();
    let child_branch = format!("codex/replay-merge-{}", loom_core::RepositoryId::new());
    let side_branch = format!("codex/replay-side-{}", loom_core::RepositoryId::new());
    run(&root, &["checkout", "-qb", &child_branch]);
    write_commit(&root, "child.txt", "child\n", "child change");
    run(&root, &["checkout", "-qb", &side_branch]);
    write_commit(&root, "side.txt", "side\n", "side change");
    run(&root, &["checkout", "-q", &child_branch]);
    run(
        &root,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge side work",
            &side_branch,
        ],
    );
    let child = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &parent_branch]);
    write_commit(&root, "parent.txt", "parent\n", "parent change");
    let parent_advanced = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &child_branch]);

    assert_eq!(
        git.rebase_onto_revision(&parent_advanced.to_string())
            .unwrap(),
        RebaseIntegrationOutcome::MergeRequired
    );
    assert_eq!(
        git.repository().unwrap().head().unwrap().target(),
        Some(child)
    );
    let status = git.status().unwrap();
    assert!(status.clean);
    assert!(status.conflicts.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rebase_drops_a_change_the_target_already_has() {
    let (git, root) = repository();
    let parent_branch = git.current_branch().unwrap().unwrap();
    let child_branch = format!("codex/replay-empty-{}", loom_core::RepositoryId::new());
    run(&root, &["checkout", "-qb", &child_branch]);
    write_commit(&root, "README.md", "child version\n", "child change");
    let child = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &parent_branch]);
    // The parent reaches the same content through its own commit.
    write_commit(&root, "README.md", "child version\n", "parent change");
    let parent_advanced = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &child_branch]);

    let RebaseIntegrationOutcome::Rebased(tip) = git
        .rebase_onto_revision(&parent_advanced.to_string())
        .unwrap()
    else {
        panic!("expected the already-applied change to be dropped");
    };
    assert_ne!(tip, child);
    assert_eq!(tip, parent_advanced);
    assert_eq!(
        git.repository().unwrap().head().unwrap().target(),
        Some(parent_advanced)
    );
    assert!(git.status().unwrap().clean);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rebase_leaves_a_branch_the_target_already_contains_alone() {
    let (git, root) = repository();
    let parent_branch = git.current_branch().unwrap().unwrap();
    let base = git.repository().unwrap().head().unwrap().target().unwrap();
    let child_branch = format!("codex/replay-contained-{}", loom_core::RepositoryId::new());
    run(
        &root,
        &["checkout", "-qb", &child_branch, &base.to_string()],
    );
    run(&root, &["checkout", "-q", &parent_branch]);
    write_commit(&root, "parent.txt", "parent\n", "parent change");
    let parent_advanced = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &child_branch]);

    assert_eq!(
        git.rebase_onto_revision(&parent_advanced.to_string())
            .unwrap(),
        RebaseIntegrationOutcome::Rebased(base)
    );
    assert_eq!(
        git.repository().unwrap().head().unwrap().target(),
        Some(base)
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rebase_refuses_an_unrelated_history() {
    let (git, root) = repository();
    let base = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", "--orphan", "unrelated"]);
    write_commit(&root, "orphan.txt", "orphan\n", "orphan change");

    assert_eq!(
        git.rebase_onto_revision(&base.to_string()).unwrap(),
        RebaseIntegrationOutcome::MergeRequired
    );
    assert_ne!(
        git.repository().unwrap().head().unwrap().target(),
        Some(base)
    );
    assert!(git.status().unwrap().clean);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_replayed_branch_can_be_restored_to_the_revision_it_held() {
    let (git, root) = repository();
    let parent_branch = git.current_branch().unwrap().unwrap();
    let child_branch = format!("codex/restore-{}", loom_core::RepositoryId::new());
    run(&root, &["checkout", "-qb", &child_branch]);
    write_commit(&root, "child.txt", "child\n", "child change");
    let child = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &parent_branch]);
    write_commit(&root, "parent.txt", "parent\n", "parent change");
    let parent_advanced = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &child_branch]);

    // A revision is resolved to the commit it names, and an unknown one is
    // refused before anything moves.
    assert_eq!(
        git.resolve_revision(&parent_advanced.to_string()).unwrap(),
        parent_advanced.to_string()
    );
    assert_eq!(
        git.resolve_revision("not-a-revision").unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        git.resolve_revision(&"0".repeat(40)).unwrap_err().code,
        ErrorCode::Vcs
    );

    let RebaseIntegrationOutcome::Rebased(replayed) = git
        .rebase_onto_revision(&parent_advanced.to_string())
        .unwrap()
    else {
        panic!("expected the child commit to be replayed");
    };
    assert_ne!(replayed, child);

    git.restore_branch_to_revision(&child.to_string()).unwrap();
    assert_eq!(
        git.repository().unwrap().head().unwrap().target(),
        Some(child)
    );
    assert_eq!(
        fs::read_to_string(root.join("child.txt")).unwrap(),
        "child\n"
    );
    assert!(!root.join("parent.txt").exists());
    assert!(git.status().unwrap().clean);

    // A dirty checkout keeps its changes instead of being restored over.
    fs::write(root.join("README.md"), "local change\n").unwrap();
    assert_eq!(
        git.restore_branch_to_revision(&parent_advanced.to_string())
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "local change\n"
    );
    assert!(root.join("child.txt").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn merge_integration_locks_the_parent_branch_before_checkout() {
    let (git, root) = repository();
    let parent_branch = git.current_branch().unwrap().unwrap();
    let child_branch = format!("codex/child-{}", loom_core::RepositoryId::new());
    run(&root, &["checkout", "-qb", &child_branch]);
    write_commit(&root, "child.txt", "child\n", "child change");
    let child = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &parent_branch]);
    write_commit(&root, "README.md", "parent advanced\n", "parent change");
    let parent_advanced = git.repository().unwrap().head().unwrap().target().unwrap();

    // Another writer holds the parent branch lock, mirroring the race the
    // locked-branch re-check guards against: the merge result must not
    // reach the working tree because the branch cannot move.
    let holder = git.repository().unwrap();
    let mut held = holder.transaction().unwrap();
    held.lock_ref(&format!("refs/heads/{parent_branch}"))
        .unwrap();

    assert_eq!(
        git.integrate_merge(parent_advanced, child, "integrate child")
            .unwrap_err()
            .code,
        ErrorCode::Vcs
    );
    assert_eq!(
        git.repository().unwrap().head().unwrap().target(),
        Some(parent_advanced)
    );
    assert!(!root.join("child.txt").exists());
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "parent advanced\n"
    );
    assert!(git.status().unwrap().clean);

    drop(held);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn merge_integration_rejects_a_dirty_parent_checkout() {
    let (git, root) = repository();
    let expected = git.repository().unwrap().head().unwrap().target().unwrap();
    let (child, _, _) = descendant_commit(&git, &root);
    fs::write(root.join("README.md"), "local change\n").unwrap();

    assert_eq!(
        git.integrate_merge(expected, child, "integrate child")
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert_eq!(
        git.repository().unwrap().head().unwrap().target(),
        Some(expected)
    );
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "local change\n"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn merge_integration_ignores_ignored_build_output() {
    let (git, root) = repository();
    fs::write(root.join(".gitignore"), "target/\n").unwrap();
    run(&root, &["add", "--", ".gitignore"]);
    run(&root, &["commit", "-qm", "ignore build output"]);
    let parent_branch = git.current_branch().unwrap().unwrap();
    let child_branch = format!("codex/child-{}", loom_core::RepositoryId::new());
    run(&root, &["checkout", "-qb", &child_branch]);
    write_commit(&root, "child.txt", "child\n", "child change");
    let child = git.repository().unwrap().head().unwrap().target().unwrap();
    run(&root, &["checkout", "-q", &parent_branch]);
    write_commit(&root, "README.md", "parent advanced\n", "parent change");
    let parent_advanced = git.repository().unwrap().head().unwrap().target().unwrap();
    fs::create_dir_all(root.join("target")).unwrap();
    fs::write(root.join("target/artifact"), "build output\n").unwrap();

    // Ignored build output cannot conflict with the merge and must not
    // block it; the file is left in place for the next build.
    let MergeIntegrationOutcome::Merged(merge) = git
        .integrate_merge(parent_advanced, child, "integrate child")
        .unwrap()
    else {
        panic!("expected a clean merge commit");
    };
    assert_eq!(
        git.repository().unwrap().head().unwrap().target(),
        Some(merge)
    );
    assert_eq!(
        fs::read_to_string(root.join("target/artifact")).unwrap(),
        "build output\n"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn patch_identities_recognise_a_cherry_picked_change() {
    let (git, root) = repository();
    let base = git.status().unwrap().head.unwrap();
    let parent_branch = git.current_branch().unwrap().unwrap();
    let child_branch = format!("codex/patch-{}", loom_core::RepositoryId::new());
    run(&root, &["checkout", "-qb", &child_branch]);
    write_commit(&root, "child.txt", "child\n", "child change");
    write_commit(&root, "child2.txt", "second\n", "child follow-up");
    let reviewed_tip = git.status().unwrap().head.unwrap();
    run(&root, &["checkout", "-q", &parent_branch]);

    let reviewed = git.patch_commits_since(&base, &reviewed_tip).unwrap();
    assert_eq!(reviewed.len(), 2);
    assert_eq!(reviewed[0].revision, reviewed_tip, "walks newest first");
    assert_eq!(
        reviewed[0].summary, "child follow-up",
        "a review can name the work without its patch"
    );
    assert_ne!(
        reviewed[0].patch_id, reviewed[1].patch_id,
        "separate changes have separate identities"
    );

    // The same change applied as another commit with another message and
    // author keeps its identity. The follow-up commit is replayed first
    // because replaying a commit onto its own parent produces the very same
    // commit.
    run(&root, &["cherry-pick", &reviewed[0].revision]);
    let picked = git.status().unwrap().head.unwrap();
    assert_ne!(picked, reviewed[0].revision);
    let landed = git.patch_commits_since(&base, &picked).unwrap();
    assert_eq!(landed[0].revision, picked);
    assert_eq!(landed[0].patch_id, reviewed[0].patch_id);

    // Only one of the two reviewed changes is present, so the reviewed set
    // is only partly carried.
    let carry = git.change_carry(&base, &reviewed_tip, &picked).unwrap();
    assert_eq!(
        carry.changed_paths,
        vec!["child.txt".to_owned(), "child2.txt".to_owned()]
    );
    assert_eq!(carry.mismatched_paths, vec!["child.txt".to_owned()]);
    assert!(!carry.is_carried());

    run(&root, &["cherry-pick", &reviewed[1].revision]);
    let landed_both = git.status().unwrap().head.unwrap();
    assert!(
        git.change_carry(&base, &reviewed_tip, &landed_both)
            .unwrap()
            .is_carried()
    );
    let landed = git.patch_commits_since(&base, &landed_both).unwrap();
    let landed_ids = landed
        .iter()
        .map(|commit| commit.patch_id)
        .collect::<Vec<_>>();
    assert!(
        reviewed
            .iter()
            .all(|commit| landed_ids.contains(&commit.patch_id)),
        "every reviewed patch is now part of the parent history"
    );

    // A range with no commits and a change that touches no path are both
    // reported as carrying nothing.
    assert!(git.patch_commits_since(&base, &base).unwrap().is_empty());
    assert!(
        !git.change_carry(&base, &base, &landed_both)
            .unwrap()
            .is_carried()
    );
    assert_eq!(
        git.patch_commits_since("not-a-revision", &reviewed_tip)
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        git.change_carry(&base, &reviewed_tip, &"0".repeat(40))
            .unwrap_err()
            .code,
        ErrorCode::Vcs
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn linked_worktree_uses_the_requested_commit_and_new_branch() {
    let (git, root) = repository();
    let base_commit = git.repository().unwrap().head().unwrap().target().unwrap();
    let id = loom_core::RepositoryId::new();
    let worktree_name = format!("child-{id}");
    let branch_name = format!("codex/child-{id}");
    let path = std::env::temp_dir().join(format!("loom-linked-{id}"));
    let parent_branch = git.current_branch().unwrap();
    let expected_commit = base_commit.to_string();

    let child = git
        .create_linked_worktree(&worktree_name, &branch_name, &path, base_commit)
        .unwrap();

    assert_eq!(
        child.current_branch().unwrap().as_deref(),
        Some(branch_name.as_str())
    );
    assert_eq!(
        child.status().unwrap().head.as_deref(),
        Some(expected_commit.as_str())
    );
    assert!(child.status().unwrap().clean);
    assert_eq!(git.current_branch().unwrap(), parent_branch);
    assert!(
        git.branches()
            .unwrap()
            .iter()
            .any(|branch| branch.name == branch_name)
    );

    let colliding_path = std::env::temp_dir().join(format!("loom-linked-{id}-duplicate"));
    let duplicate_branch = format!("codex/duplicate-{id}");
    assert_eq!(
        git.create_linked_worktree(
            &worktree_name,
            &duplicate_branch,
            &colliding_path,
            base_commit
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );
    assert!(path.exists());
    assert!(!colliding_path.exists());
    assert!(
        git.repository()
            .unwrap()
            .find_reference(&format!("refs/heads/{duplicate_branch}"))
            .is_err()
    );

    git.remove_linked_worktree(&worktree_name, false).unwrap();
    assert!(!path.exists());
    assert!(
        git.branches()
            .unwrap()
            .iter()
            .any(|branch| branch.name == branch_name)
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn linked_worktree_revision_wrapper_and_registered_open_are_validated() {
    let (git, root) = repository();
    let base_commit = git.repository().unwrap().head().unwrap().target().unwrap();
    let id = loom_core::RepositoryId::new();
    let worktree_name = format!("child-{id}");
    let branch_name = format!("codex/child-{id}");
    let path = std::env::temp_dir().join(format!("loom-linked-{id}"));

    assert_eq!(
        git.create_linked_worktree_at_revision(
            &format!("invalid-{id}"),
            &format!("codex/invalid-{id}"),
            std::env::temp_dir().join(format!("loom-invalid-{id}")),
            "not-an-oid"
        )
        .unwrap_err()
        .code,
        ErrorCode::InvalidRequest
    );
    git.create_linked_worktree_at_revision(
        &worktree_name,
        &branch_name,
        &path,
        &base_commit.to_string(),
    )
    .unwrap();

    let opened = git.open_linked_worktree(&worktree_name, &path).unwrap();
    assert_eq!(opened.root(), path.canonicalize().unwrap());
    assert_eq!(
        opened.current_branch().unwrap().as_deref(),
        Some(branch_name.as_str())
    );
    assert_eq!(
        git.open_linked_worktree(&worktree_name, &root)
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    git.remove_linked_worktree(&worktree_name, false).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn linked_worktree_creation_rejects_branch_and_path_collisions() {
    let (git, root) = repository();
    let base_commit = git.repository().unwrap().head().unwrap().target().unwrap();
    let id = loom_core::RepositoryId::new();
    let current_branch = git.current_branch().unwrap().unwrap();
    let branch_collision_path = std::env::temp_dir().join(format!("loom-linked-{id}-branch"));
    assert_eq!(
        git.create_linked_worktree(
            &format!("child-{id}-branch"),
            &current_branch,
            &branch_collision_path,
            base_commit
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );
    assert!(!branch_collision_path.exists());

    let path_collision = std::env::temp_dir().join(format!("loom-linked-{id}-existing"));
    fs::create_dir(&path_collision).unwrap();
    let branch_name = format!("codex/child-{id}-existing");
    assert_eq!(
        git.create_linked_worktree(
            &format!("child-{id}-existing"),
            &branch_name,
            &path_collision,
            base_commit
        )
        .unwrap_err()
        .code,
        ErrorCode::Conflict
    );
    assert!(
        git.repository()
            .unwrap()
            .find_reference(&format!("refs/heads/{branch_name}"))
            .is_err()
    );
    fs::remove_dir_all(path_collision).unwrap();

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn linked_worktree_removal_preserves_changes_without_force() {
    let (git, root) = repository();
    fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
    run(&root, &["add", "--", ".gitignore"]);
    run(&root, &["commit", "-qm", "ignore generated files"]);
    let base_commit = git.repository().unwrap().head().unwrap().target().unwrap();
    let id = loom_core::RepositoryId::new();
    let worktree_name = format!("child-{id}");
    let branch_name = format!("codex/child-{id}");
    let path = std::env::temp_dir().join(format!("loom-linked-{id}"));
    git.create_linked_worktree(&worktree_name, &branch_name, &path, base_commit)
        .unwrap();
    fs::write(path.join("ignored.txt"), "keep unless forced\n").unwrap();

    assert_eq!(
        git.remove_linked_worktree(&worktree_name, false)
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert_eq!(
        fs::read_to_string(path.join("ignored.txt")).unwrap(),
        "keep unless forced\n"
    );

    git.remove_linked_worktree(&worktree_name, true).unwrap();
    assert!(!path.exists());
    assert!(
        git.branches()
            .unwrap()
            .iter()
            .any(|branch| branch.name == branch_name)
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn linked_worktree_lock_state_gates_removal() {
    let (git, root) = repository();
    let base_commit = git.repository().unwrap().head().unwrap().target().unwrap();
    let id = loom_core::RepositoryId::new();
    let worktree_name = format!("child-{id}");
    let branch_name = format!("codex/child-{id}");
    let path = std::env::temp_dir().join(format!("loom-linked-{id}"));
    git.create_linked_worktree(&worktree_name, &branch_name, &path, base_commit)
        .unwrap();
    assert!(!git.linked_worktree_is_locked(&worktree_name).unwrap());
    assert!(
        !git.linked_worktree_is_locked(&format!("missing-{id}"))
            .unwrap()
    );

    git.repository()
        .unwrap()
        .find_worktree(&worktree_name)
        .unwrap()
        .lock(Some("loom test"))
        .unwrap();
    assert!(git.linked_worktree_is_locked(&worktree_name).unwrap());
    assert_eq!(
        git.remove_linked_worktree(&worktree_name, false)
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert!(path.exists());

    git.repository()
        .unwrap()
        .find_worktree(&worktree_name)
        .unwrap()
        .unlock()
        .unwrap();
    assert!(!git.linked_worktree_is_locked(&worktree_name).unwrap());
    git.remove_linked_worktree(&worktree_name, false).unwrap();
    assert!(!path.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn invalid_branch_does_not_leave_a_worktree_path() {
    let (git, root) = repository();
    let base_commit = git.repository().unwrap().head().unwrap().target().unwrap();
    let id = loom_core::RepositoryId::new();
    let path = std::env::temp_dir().join(format!("loom-linked-{id}"));
    assert_eq!(
        git.create_linked_worktree(
            &format!("child-{id}"),
            "invalid..branch",
            &path,
            base_commit
        )
        .unwrap_err()
        .code,
        ErrorCode::Vcs
    );
    assert!(!path.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn repository_open_init_and_clone_failures_are_structured() {
    let root = std::env::temp_dir().join(format!("loom-git-errors-{}", AgentSessionId::new()));
    fs::create_dir_all(&root).unwrap();
    let file = root.join("not-a-directory");
    fs::write(&file, "file").unwrap();
    assert_eq!(
        GitService::init(&file).unwrap_err().code,
        ErrorCode::WorkspaceAccessDenied
    );
    assert_eq!(
        GitService::open(&file).unwrap_err().code,
        ErrorCode::WorkspaceAccessDenied
    );
    assert_eq!(GitService::open(&root).unwrap_err().code, ErrorCode::Vcs);

    let destination = root.join("already-exists");
    fs::create_dir(&destination).unwrap();
    assert_eq!(
        GitService::clone_from("missing", &destination, None)
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    fs::remove_dir(&destination).unwrap();
    assert_eq!(
        GitService::clone_from("/path/that/does/not/exist", &destination, None)
            .unwrap_err()
            .code,
        ErrorCode::Vcs
    );
    let (source, source_root) = repository();
    assert_eq!(
        GitService::clone_from(
            source.root().to_string_lossy(),
            &destination,
            Some("missing-ref")
        )
        .unwrap_err()
        .code,
        ErrorCode::Vcs
    );
    fs::remove_dir_all(&destination).unwrap();
    fs::remove_dir_all(source_root).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn init_supports_an_empty_repository_and_staged_diffs() {
    let root = std::env::temp_dir().join(format!("loom-git-init-{}", AgentSessionId::new()));
    fs::create_dir_all(&root).unwrap();
    let git = GitService::init(&root).unwrap();
    assert_eq!(git.current_branch().unwrap(), None);
    assert!(git.branches().unwrap().is_empty());
    fs::write(root.join("new.txt"), "added\n").unwrap();
    run(&root, &["add", "--", "new.txt"]);
    let diff = git.diff(Some("new.txt"), true).unwrap();
    assert!(diff.staged);
    assert!(diff.patch.contains("+added"));
    assert_eq!(
        git.validate_path("nested\\file.txt").unwrap(),
        "nested/file.txt"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn set_identity_configures_the_repository_commit_author() {
    let root = std::env::temp_dir().join(format!("loom-git-identity-{}", AgentSessionId::new()));
    fs::create_dir_all(&root).unwrap();
    let git = GitService::init(&root).unwrap();

    git.set_identity("Loom Author", "author@example.test")
        .unwrap();
    assert_eq!(
        git.configured_identity().unwrap(),
        Some(("Loom Author".to_owned(), "author@example.test".to_owned()))
    );

    // The identity is written to the local config, so it survives reopen.
    let reopened = GitService::open(&root).unwrap();
    assert_eq!(
        reopened.configured_identity().unwrap(),
        Some(("Loom Author".to_owned(), "author@example.test".to_owned()))
    );

    // A blank half is not a usable identity.
    run(&root, &["config", "user.name", "   "]);
    assert_eq!(git.configured_identity().unwrap(), None);

    assert_eq!(
        git.set_identity("", "author@example.test")
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(
        git.set_identity("author", "  ").unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn status_kinds_cover_index_and_worktree_states() {
    assert_eq!(
        status_kind(Status::CONFLICTED, false),
        GitFileStatusKind::Conflicted
    );
    assert_eq!(
        status_kind(Status::IGNORED, false),
        GitFileStatusKind::Ignored
    );
    assert_eq!(
        status_kind(Status::INDEX_RENAMED, true),
        GitFileStatusKind::Renamed
    );
    assert_eq!(
        status_kind(Status::INDEX_NEW, true),
        GitFileStatusKind::Added
    );
    assert_eq!(
        status_kind(Status::INDEX_MODIFIED, true),
        GitFileStatusKind::Modified
    );
    assert_eq!(
        status_kind(Status::INDEX_DELETED, true),
        GitFileStatusKind::Deleted
    );
    assert_eq!(
        status_kind(Status::WT_RENAMED, false),
        GitFileStatusKind::Renamed
    );
    assert_eq!(
        status_kind(Status::WT_NEW, false),
        GitFileStatusKind::Untracked
    );
    assert_eq!(
        status_kind(Status::WT_MODIFIED, false),
        GitFileStatusKind::Modified
    );
    assert_eq!(
        status_kind(Status::WT_DELETED, false),
        GitFileStatusKind::Deleted
    );
    assert_eq!(
        status_kind(Status::CURRENT, true),
        GitFileStatusKind::Unknown
    );
    assert_eq!(
        status_kind(Status::CURRENT, false),
        GitFileStatusKind::Unknown
    );
}

#[test]
fn clone_can_check_out_a_requested_revision() {
    let (source, source_root) = repository();
    let destination = std::env::temp_dir().join(format!(
        "loom-git-revision-{}",
        loom_core::RepositoryId::new()
    ));
    let cloned =
        GitService::clone_from(source.root().to_string_lossy(), &destination, Some("HEAD"))
            .unwrap();
    assert_eq!(cloned.current_branch().unwrap(), None);
    assert!(cloned.status().unwrap().clean);
    fs::remove_dir_all(destination).unwrap();
    fs::remove_dir_all(source_root).unwrap();
}

#[test]
fn validates_empty_absolute_and_parent_paths() {
    let (git, root) = repository();
    for path in ["", "   ", "/etc/passwd", "../secret"] {
        assert_eq!(
            git.diff(Some(path), false).unwrap_err().code,
            ErrorCode::WorkspaceAccessDenied,
            "path should be rejected: {path:?}"
        );
    }
    fs::remove_dir_all(root).unwrap();
}
