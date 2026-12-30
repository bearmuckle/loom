use super::*;

/// Deadline for the remote reads a push performs before it updates anything: the
/// revision `origin` advertises for the pushed branch, which is what a
/// force-with-lease request is checked against, and the fetch of a previous
/// remote revision the checkout does not hold yet, which the reported commit
/// range is counted over. Both are load-bearing, so a read that does not finish
/// within this window refuses the push instead of reporting an unverified lease
/// or an unknown range.
pub(super) const GITHUB_PUSH_REMOTE_READ_DEADLINE: Duration = Duration::from_secs(10);

impl ToolExecutor {
    pub(super) fn github_list_pull_requests(&self, call: &ToolCall) -> ToolResult {
        let arguments: GitHubPullRequestListArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let state = arguments.state.as_deref().unwrap_or("open");
        if !matches!(state, "open" | "closed" | "all") {
            return ToolResult::failure(call, "state must be open, closed, or all");
        }
        match self.github_api(
            "GET",
            &arguments.repository,
            &format!("pulls?state={state}&per_page=30"),
            None,
        ) {
            Ok(value) => ToolResult::success(call, self.limit_output(value.to_string())),
            Err(error) => ToolResult::failure(call, error),
        }
    }

    pub(super) fn github_get_pull_request(&self, call: &ToolCall) -> ToolResult {
        let arguments: GitHubPullRequestArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let pull_request = match self.github_api(
            "GET",
            &arguments.repository,
            &format!("pulls/{}", arguments.number),
            None,
        ) {
            Ok(value) => value,
            Err(error) => return ToolResult::failure(call, error),
        };
        let Some(head_sha) = pull_request
            .pointer("/head/sha")
            .and_then(serde_json::Value::as_str)
        else {
            return ToolResult::failure(
                call,
                "GitHub pull request response did not include its head commit",
            );
        };
        let check_runs = match self.github_api(
            "GET",
            &arguments.repository,
            &format!("commits/{head_sha}/check-runs"),
            None,
        ) {
            Ok(value) => value,
            Err(error) => return ToolResult::failure(call, error),
        };
        let commit_status = match self.github_api(
            "GET",
            &arguments.repository,
            &format!("commits/{head_sha}/status"),
            None,
        ) {
            Ok(value) => value,
            Err(error) => return ToolResult::failure(call, error),
        };
        let comments = match self.github_api(
            "GET",
            &arguments.repository,
            &format!(
                "issues/{}/comments?per_page={GITHUB_PAGE_SIZE}",
                arguments.number
            ),
            None,
        ) {
            Ok(value) => value,
            Err(error) => return ToolResult::failure(call, error),
        };
        let review_comments = match self.github_api(
            "GET",
            &arguments.repository,
            &format!(
                "pulls/{}/comments?per_page={GITHUB_PAGE_SIZE}",
                arguments.number
            ),
            None,
        ) {
            Ok(value) => value,
            Err(error) => return ToolResult::failure(call, error),
        };
        let result = serde_json::json!({
            "pull_request": pull_request,
            "comments": comments,
            "review_comments": review_comments,
            "check_runs": check_runs,
            "commit_status": commit_status,
        });
        ToolResult::success(call, self.limit_output(result.to_string()))
    }

    /// Reports the CI check state of one revision: a branch name, tag, or
    /// commit SHA.
    ///
    /// The revision is resolved to its commit first, so the reported state is
    /// tied to one immutable SHA and an unknown ref fails with the request that
    /// failed. Workflow check runs and commit statuses are both read, and every
    /// entry carries its job or context name and a link, so a session can tell
    /// "no run started" from "run in progress" from "run failed or passed".
    pub(super) fn github_get_branch_checks(&self, call: &ToolCall) -> ToolResult {
        let arguments: GitHubBranchChecksArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let revision = arguments.revision.trim();
        if revision.is_empty() {
            return ToolResult::failure(call, "revision must not be empty");
        }
        let commit = match self.github_api(
            "GET",
            &arguments.repository,
            &format!("commits/{}", encode_github_revision(revision)),
            None,
        ) {
            Ok(commit) => commit,
            Err(error) => return ToolResult::failure(call, error),
        };
        let Some(sha) = commit.get("sha").and_then(serde_json::Value::as_str) else {
            return ToolResult::failure(call, "GitHub commit response did not include its sha");
        };
        let checks = match self.github_api(
            "GET",
            &arguments.repository,
            &format!("commits/{sha}/check-runs?per_page={GITHUB_PAGE_SIZE}"),
            None,
        ) {
            Ok(checks) => checks,
            Err(error) => return ToolResult::failure(call, error),
        };
        let statuses = match self.github_api(
            "GET",
            &arguments.repository,
            &format!("commits/{sha}/status?per_page={GITHUB_PAGE_SIZE}"),
            None,
        ) {
            Ok(statuses) => statuses,
            Err(error) => return ToolResult::failure(call, error),
        };
        let mut entries = Vec::new();
        for run in github_json_array(&checks, "check_runs") {
            entries.push(github_check_run_entry(run));
        }
        for status in github_json_array(&statuses, "statuses") {
            entries.push(github_commit_status_entry(status));
        }
        // Both endpoints page at `GITHUB_PAGE_SIZE`, but the combined list is
        // capped as well so the result stays bounded however many entries a
        // single source reports.
        let truncated = entries.len() > GITHUB_PAGE_SIZE;
        entries.truncate(GITHUB_PAGE_SIZE);
        let state = github_check_state(&entries);
        let result = serde_json::json!({
            "repository": arguments.repository,
            "revision": revision,
            "sha": sha,
            "state": state,
            "message": github_check_state_message(state),
            "entries": entries,
            "truncated": truncated,
        });
        ToolResult::success(call, self.limit_output(result.to_string()))
    }

    pub(super) fn github_create_pull_request(&self, call: &ToolCall) -> ToolResult {
        if !self.github_write_enabled {
            return ToolResult::failure(call, GITHUB_WRITE_DISABLED);
        }
        let arguments: GitHubCreatePullRequestArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        if arguments.title.trim().is_empty()
            || arguments.head.trim().is_empty()
            || arguments.base.trim().is_empty()
        {
            return ToolResult::failure(call, "title, head, and base must not be empty");
        }
        let body = serde_json::json!({
            "title": arguments.title,
            "body": arguments.body.unwrap_or_default(),
            "head": arguments.head,
            "base": arguments.base,
            "draft": arguments.draft.unwrap_or(false),
        });
        match self.github_api("POST", &arguments.repository, "pulls", Some(body)) {
            Ok(value) => {
                // A pull request opened from a checkout that is many commits
                // behind its base is stale before review starts, so the result
                // states the base drift the same way a push does. The refresh is
                // advisory: it can only change this note.
                let freshness = match GitService::open(self.default_directory()) {
                    Ok(service) => Some(checkout_base_freshness_note(
                        &service,
                        self.github_token.as_deref(),
                    )),
                    Err(error) => {
                        log::debug!(
                            "could not open the checkout at the workspace root for a base freshness note: {}",
                            error.message
                        );
                        None
                    }
                };
                let mut output = self.limit_output(value.to_string());
                if let Some(freshness) = freshness {
                    output = format!("{output}\nBase freshness: {freshness}");
                }
                ToolResult::success(call, output)
            }
            Err(error) => ToolResult::failure(call, error),
        }
    }

    pub(super) fn github_list_issues(&self, call: &ToolCall) -> ToolResult {
        let arguments: GitHubListIssuesArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let state = arguments.state.as_deref().unwrap_or("open");
        if !matches!(state, "open" | "closed" | "all") {
            return ToolResult::failure(call, "state must be open, closed, or all");
        }
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("state", state);
        query.append_pair("per_page", &GITHUB_PAGE_SIZE.to_string());
        if let Some(labels) = arguments
            .labels
            .as_ref()
            .filter(|labels| !labels.is_empty())
        {
            query.append_pair("labels", &labels.join(","));
        }
        let path = format!("issues?{}", query.finish());
        match self.github_api("GET", &arguments.repository, &path, None) {
            Ok(value) => {
                // The issues endpoint also returns pull requests; drop them so
                // the caller only sees issues.
                let issues = value
                    .as_array()
                    .map(|issues| {
                        issues
                            .iter()
                            .filter(|issue| issue.get("pull_request").is_none())
                            .cloned()
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                ToolResult::success(
                    call,
                    self.limit_output(serde_json::Value::Array(issues).to_string()),
                )
            }
            Err(error) => ToolResult::failure(call, error),
        }
    }

    /// Reads the issue types the organization defines, so a caller can pick a
    /// name before writing one. Each entry is reduced to the `id` and `name`
    /// that `github_create_issue` and `github_update_issue` accept; the rest of
    /// the payload is organization metadata a caller does not need.
    pub(super) fn github_list_issue_types(&self, call: &ToolCall) -> ToolResult {
        let arguments: GitHubListIssueTypesArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let owner = arguments.owner.trim();
        if owner.is_empty() {
            return ToolResult::failure(call, "owner must not be empty");
        }
        if !valid_github_owner(owner) {
            return ToolResult::failure(call, "owner must be a GitHub organization login");
        }
        let path = format!("issue-types?per_page={GITHUB_PAGE_SIZE}");
        match self.github_org_get(owner, &path) {
            Ok(value) => {
                let types = value.as_array().cloned().unwrap_or_default();
                if types.len() > GITHUB_PAGE_SIZE {
                    log::warn!(
                        "the issue types defined by {owner} exceeded {GITHUB_PAGE_SIZE} entries and were truncated"
                    );
                }
                let mapped = types
                    .iter()
                    .take(GITHUB_PAGE_SIZE)
                    .map(github_issue_type_entry)
                    .collect::<Vec<_>>();
                ToolResult::success(
                    call,
                    self.limit_output(serde_json::Value::Array(mapped).to_string()),
                )
            }
            Err(error) => ToolResult::failure(call, error),
        }
    }

    pub(super) fn github_get_issue(&self, call: &ToolCall) -> ToolResult {
        let arguments: GitHubIssueArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let issue = match self.github_api(
            "GET",
            &arguments.repository,
            &format!("issues/{}", arguments.number),
            None,
        ) {
            Ok(value) => value,
            Err(error) => return ToolResult::failure(call, error),
        };
        let comments = match self.github_api(
            "GET",
            &arguments.repository,
            &format!(
                "issues/{}/comments?per_page={GITHUB_PAGE_SIZE}",
                arguments.number
            ),
            None,
        ) {
            Ok(value) => value,
            Err(error) => return ToolResult::failure(call, error),
        };
        let result = serde_json::json!({ "issue": issue, "comments": comments });
        ToolResult::success(call, self.limit_output(result.to_string()))
    }

    pub(super) fn github_get_comments(&self, call: &ToolCall) -> ToolResult {
        let arguments: GitHubIssueArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        match self.github_api(
            "GET",
            &arguments.repository,
            &format!(
                "issues/{}/comments?per_page={GITHUB_PAGE_SIZE}",
                arguments.number
            ),
            None,
        ) {
            Ok(value) => ToolResult::success(call, self.limit_output(value.to_string())),
            Err(error) => ToolResult::failure(call, error),
        }
    }

    pub(super) fn github_create_issue(&self, call: &ToolCall) -> ToolResult {
        if !self.github_write_enabled {
            return ToolResult::failure(call, GITHUB_WRITE_DISABLED);
        }
        let arguments: GitHubCreateIssueArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        if arguments.title.trim().is_empty() {
            return ToolResult::failure(call, "title must not be empty");
        }
        let mut body = serde_json::Map::new();
        body.insert("title".to_owned(), serde_json::json!(arguments.title));
        if let Some(text) = non_blank_text(arguments.body) {
            body.insert("body".to_owned(), serde_json::json!(text));
        }
        if let Some(labels) = arguments.labels.filter(|labels| !labels.is_empty()) {
            body.insert("labels".to_owned(), serde_json::json!(labels));
        }
        let mut issue_type = None;
        if let Some(requested) = optional_text(arguments.issue_type) {
            body.insert("type".to_owned(), serde_json::json!(requested));
            issue_type = Some(requested);
        }
        match self.github_api(
            "POST",
            &arguments.repository,
            "issues",
            Some(serde_json::Value::Object(body)),
        ) {
            Ok(value) => ToolResult::success(
                call,
                self.limit_output(github_issue_result(&value, issue_type.as_deref())),
            ),
            Err(error) => {
                ToolResult::failure(call, github_issue_type_error(error, issue_type.as_deref()))
            }
        }
    }

    pub(super) fn github_update_issue(&self, call: &ToolCall) -> ToolResult {
        if !self.github_write_enabled {
            return ToolResult::failure(call, GITHUB_WRITE_DISABLED);
        }
        let arguments: GitHubUpdateIssueArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let mut body = serde_json::Map::new();
        if let Some(title) = arguments.title {
            if title.trim().is_empty() {
                return ToolResult::failure(call, "title must not be empty");
            }
            body.insert("title".to_owned(), serde_json::json!(title));
        }
        if let Some(text) = non_blank_text(arguments.body) {
            body.insert("body".to_owned(), serde_json::json!(text));
        }
        if let Some(state) = optional_text(arguments.state) {
            if !matches!(state.as_str(), "open" | "closed") {
                return ToolResult::failure(call, "state must be open or closed");
            }
            body.insert("state".to_owned(), serde_json::json!(state));
        }
        if let Some(labels) = arguments.labels {
            body.insert("labels".to_owned(), serde_json::json!(labels));
        }
        let mut issue_type = None;
        if let Some(requested) = optional_text(arguments.issue_type) {
            body.insert("type".to_owned(), serde_json::json!(requested));
            issue_type = Some(requested);
        }
        if body.is_empty() {
            return ToolResult::failure(
                call,
                "provide at least one of title, body, state, labels, or type",
            );
        }
        match self.github_api(
            "PATCH",
            &arguments.repository,
            &format!("issues/{}", arguments.number),
            Some(serde_json::Value::Object(body)),
        ) {
            Ok(value) => ToolResult::success(
                call,
                self.limit_output(github_issue_result(&value, issue_type.as_deref())),
            ),
            Err(error) => {
                ToolResult::failure(call, github_issue_type_error(error, issue_type.as_deref()))
            }
        }
    }

    pub(super) fn github_comment(&self, call: &ToolCall) -> ToolResult {
        if !self.github_write_enabled {
            return ToolResult::failure(call, GITHUB_WRITE_DISABLED);
        }
        let arguments: GitHubCommentArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        if arguments.body.trim().is_empty() {
            return ToolResult::failure(call, "body must not be empty");
        }
        let body = serde_json::json!({ "body": arguments.body });
        match self.github_api(
            "POST",
            &arguments.repository,
            &format!("issues/{}/comments", arguments.number),
            Some(body),
        ) {
            Ok(value) => ToolResult::success(call, self.limit_output(value.to_string())),
            Err(error) => ToolResult::failure(call, error),
        }
    }

    pub(super) fn github_update_pull_request(&self, call: &ToolCall) -> ToolResult {
        if !self.github_write_enabled {
            return ToolResult::failure(call, GITHUB_WRITE_DISABLED);
        }
        let arguments: GitHubUpdatePullRequestArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let mut body = serde_json::Map::new();
        if let Some(title) = arguments.title {
            if title.trim().is_empty() {
                return ToolResult::failure(call, "title must not be empty");
            }
            body.insert("title".to_owned(), serde_json::json!(title));
        }
        if let Some(text) = arguments.body {
            body.insert("body".to_owned(), serde_json::json!(text));
        }
        if let Some(base) = arguments.base {
            if base.trim().is_empty() {
                return ToolResult::failure(call, "base must not be empty");
            }
            body.insert("base".to_owned(), serde_json::json!(base));
        }
        if let Some(state) = arguments.state {
            if !matches!(state.as_str(), "open" | "closed") {
                return ToolResult::failure(call, "state must be open or closed");
            }
            body.insert("state".to_owned(), serde_json::json!(state));
        }
        if body.is_empty() {
            return ToolResult::failure(
                call,
                "provide at least one of title, body, base, or state",
            );
        }
        match self.github_api(
            "PATCH",
            &arguments.repository,
            &format!("pulls/{}", arguments.number),
            Some(serde_json::Value::Object(body)),
        ) {
            Ok(value) => ToolResult::success(call, self.limit_output(value.to_string())),
            Err(error) => ToolResult::failure(call, error),
        }
    }

    /// Marks a draft pull request ready for review (`draft = false`) or
    /// converts a pull request back to a draft (`draft = true`).
    ///
    /// GitHub models both directions with one `isDraft` flag and two GraphQL
    /// mutations, so the two tools share this implementation: look the pull
    /// request up, skip the mutation when it is already in the requested
    /// state, and otherwise issue the matching mutation.
    pub(super) fn github_set_pull_request_draft_state(
        &self,
        call: &ToolCall,
        draft: bool,
    ) -> ToolResult {
        if !self.github_write_enabled {
            return ToolResult::failure(call, GITHUB_WRITE_DISABLED);
        }
        let arguments: GitHubPullRequestArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let repository = arguments.repository.as_str();
        if !valid_github_repository(repository) {
            return ToolResult::failure(call, "repository must be in owner/name format");
        }
        let (owner, name) = repository
            .split_once('/')
            .unwrap_or((repository, repository));
        let number = arguments.number;
        let lookup = match self.github_graphql(
            GITHUB_DRAFT_STATE_OPERATION,
            GITHUB_DRAFT_STATE_QUERY,
            serde_json::json!({ "owner": owner, "name": name, "number": number }),
        ) {
            Ok(lookup) => lookup,
            Err(error) => return ToolResult::failure(call, error),
        };
        let Some(repository_node) = lookup
            .pointer("/data/repository")
            .filter(|node| !node.is_null())
        else {
            return ToolResult::failure(
                call,
                format!("GitHub repository {repository} was not found"),
            );
        };
        let Some(pull_request) = repository_node
            .get("pullRequest")
            .filter(|node| !node.is_null())
        else {
            return ToolResult::failure(
                call,
                format!("pull request {repository}#{number} was not found"),
            );
        };
        let Some(node_id) = pull_request.get("id").and_then(serde_json::Value::as_str) else {
            return ToolResult::failure(
                call,
                format!(
                    "GitHub pull request {repository}#{number} response did not include its node id"
                ),
            );
        };
        let Some(is_draft) = pull_request
            .get("isDraft")
            .and_then(serde_json::Value::as_bool)
        else {
            return ToolResult::failure(
                call,
                format!(
                    "GitHub pull request {repository}#{number} response did not include its draft state"
                ),
            );
        };
        let url = github_pull_request_url(pull_request);
        if is_draft == draft {
            let message = if draft {
                format!("Pull request {repository}#{number} is already a draft.")
            } else {
                format!("Pull request {repository}#{number} is already ready for review.")
            };
            let result =
                github_draft_state_result(repository, number, is_draft, &url, false, message);
            return ToolResult::success(call, self.limit_output(result.to_string()));
        }
        let (operation, mutation) = if draft {
            (
                GITHUB_CONVERT_TO_DRAFT_OPERATION,
                GITHUB_CONVERT_TO_DRAFT_MUTATION,
            )
        } else {
            (GITHUB_MARK_READY_OPERATION, GITHUB_MARK_READY_MUTATION)
        };
        let response = match self.github_graphql(
            operation,
            mutation,
            serde_json::json!({ "pullRequestId": node_id }),
        ) {
            Ok(response) => response,
            Err(error) => return ToolResult::failure(call, error),
        };
        // The mutation echoes the updated pull request; fall back to the
        // requested state when the payload does not carry it.
        let updated = response.pointer(&format!("/data/{operation}/pullRequest"));
        let is_draft = updated
            .and_then(|node| node.get("isDraft"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(draft);
        let url = updated.map_or(url, github_pull_request_url);
        let message = if draft {
            format!("Pull request {repository}#{number} was converted to a draft.")
        } else {
            format!("Pull request {repository}#{number} was marked ready for review.")
        };
        let result = github_draft_state_result(repository, number, is_draft, &url, true, message);
        ToolResult::success(call, self.limit_output(result.to_string()))
    }

    pub(super) fn github_add_labels(&self, call: &ToolCall) -> ToolResult {
        if !self.github_write_enabled {
            return ToolResult::failure(call, GITHUB_WRITE_DISABLED);
        }
        let arguments: GitHubLabelsArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let labels = match normalize_github_labels(&arguments.labels) {
            Ok(labels) => labels,
            Err(error) => return ToolResult::failure(call, error),
        };
        let body = serde_json::json!({ "labels": labels });
        match self.github_api(
            "POST",
            &arguments.repository,
            &format!("issues/{}/labels", arguments.number),
            Some(body),
        ) {
            Ok(value) => ToolResult::success(call, self.limit_output(value.to_string())),
            Err(error) => ToolResult::failure(call, error),
        }
    }

    pub(super) fn github_remove_labels(&self, call: &ToolCall) -> ToolResult {
        if !self.github_write_enabled {
            return ToolResult::failure(call, GITHUB_WRITE_DISABLED);
        }
        let arguments: GitHubLabelsArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let labels = match normalize_github_labels(&arguments.labels) {
            Ok(labels) => labels,
            Err(error) => return ToolResult::failure(call, error),
        };
        for label in &labels {
            let path = format!(
                "issues/{}/labels/{}",
                arguments.number,
                encode_github_path_segment(label)
            );
            if let Err(error) = self.github_api("DELETE", &arguments.repository, &path, None) {
                return ToolResult::failure(call, error);
            }
        }
        ToolResult::success(call, format!("Removed {} label(s).", labels.len()))
    }

    pub(super) fn github_push_branch(&self, call: &ToolCall) -> ToolResult {
        if !self.github_write_enabled {
            return ToolResult::failure(call, GITHUB_WRITE_DISABLED);
        }
        let arguments: GitHubPushBranchArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let delete = arguments.delete.unwrap_or(false);
        let tag = arguments.tag.unwrap_or(false);
        let dry_run = arguments.dry_run.unwrap_or(false);
        let branch = optional_text(arguments.branch);
        let remote_branch = optional_text(arguments.remote_branch);
        // A lease turns the push into a force-with-lease rewrite; without one the
        // push stays fast-forward-only, exactly as it was before a lease existed.
        let lease = optional_text(arguments.lease);
        if let Err(error) = validate_push_arguments(
            tag,
            delete,
            branch.as_deref(),
            remote_branch.as_deref(),
            lease.as_deref(),
        ) {
            return ToolResult::failure(call, error);
        }
        let token = match self.github_token.as_deref() {
            Some(token) => token,
            None => return ToolResult::failure(call, GITHUB_NOT_CONNECTED),
        };
        let path = optional_text(arguments.path);
        let (service, target) =
            match self.github_remote_target(&arguments.repository, path.as_deref()) {
                Ok(target) => target,
                Err(error) => return ToolResult::failure(call, error),
            };
        let deadline = GITHUB_PUSH_REMOTE_READ_DEADLINE;
        // The name a branch push reports: the requested branch, or the current
        // branch when the caller left it out.
        let mut pushed_branch = branch.clone().unwrap_or_default();
        // The base drift a branch push reports, measured before the push so it
        // describes the base the push was made from rather than the state the
        // push left behind.
        let mut freshness: Option<String> = None;
        let pushed = if delete {
            let refname = if tag {
                match branch.as_deref() {
                    Some(tag_name) => format!("refs/tags/{tag_name}"),
                    None => {
                        return ToolResult::failure(
                            call,
                            "deleting a tag needs branch naming the tag to delete",
                        );
                    }
                }
            } else {
                let name = match remote_branch.as_deref().or(branch.as_deref()) {
                    Some(name) => name.to_owned(),
                    None => match service.current_branch() {
                        Ok(Some(current)) => current,
                        Ok(None) => {
                            return ToolResult::failure(
                                call,
                                "the repository is not on a local branch; specify a branch or remote_branch to delete",
                            );
                        }
                        Err(error) => return ToolResult::failure(call, error.message),
                    },
                };
                format!("refs/heads/{name}")
            };
            service.delete_remote_ref_authenticated(&refname, dry_run, token, deadline)
        } else if tag {
            match branch.as_deref() {
                Some(tag_name) => {
                    service.push_tag_authenticated(tag_name, dry_run, token, deadline)
                }
                None => {
                    return ToolResult::failure(
                        call,
                        "pushing a tag needs branch naming the local tag to push",
                    );
                }
            }
        } else {
            let local = match branch.as_deref() {
                Some(branch) => branch.to_owned(),
                None => match service.current_branch() {
                    Ok(Some(branch)) => branch,
                    Ok(None) => {
                        return ToolResult::failure(
                            call,
                            "the repository is not on a local branch; specify a branch to push",
                        );
                    }
                    Err(error) => return ToolResult::failure(call, error.message),
                },
            };
            pushed_branch = local.clone();
            // The refresh is advisory, so a failed or expired fetch leaves the
            // drift unknown instead of failing the push, and an unknown drift is
            // never a reason to refuse the rewrite on a guess.
            let refresh = checkout_base_refresh(&service, Some(token));
            if let Some(refusal) = stale_base_lease_refusal(&local, lease.as_deref(), &refresh) {
                return ToolResult::failure(call, refusal);
            }
            freshness = Some(refresh.summary());
            service.push_branch_authenticated(
                BranchPush {
                    branch: &local,
                    remote_branch: remote_branch.as_deref(),
                    lease: lease.as_deref(),
                    dry_run,
                },
                token,
                deadline,
            )
        };
        match pushed {
            Ok(report) => {
                // A branch push measured its base drift before pushing, so the
                // result describes the base the push was made from. A tag or a
                // delete publishes no branch, so there is no base to report.
                let label = if pushed_branch.is_empty() {
                    report.refname.as_str()
                } else {
                    pushed_branch.as_str()
                };
                let result = github_push_result(
                    &target,
                    label,
                    lease.as_deref(),
                    &report,
                    freshness.as_deref(),
                );
                ToolResult::success(call, self.limit_output(result))
            }
            Err(error) => ToolResult::failure(call, error.message),
        }
    }

    /// Reads the refs the `origin` remote advertises, so a caller can use one as
    /// the lease of a force-with-lease push and see a branch's ahead/behind
    /// state without a checkpoint fetch.
    pub(super) fn github_list_remote_refs(&self, call: &ToolCall) -> ToolResult {
        let arguments: GitHubListRemoteRefsArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let branch = optional_text(arguments.branch);
        let refs = optional_text(arguments.refs);
        let refs = match normalize_ref_prefix(refs.as_deref()) {
            Ok(refs) => refs,
            Err(error) => return ToolResult::failure(call, error),
        };
        let token = match self.github_token.as_deref() {
            Some(token) => token,
            None => return ToolResult::failure(call, GITHUB_NOT_CONNECTED),
        };
        let path = optional_text(arguments.path);
        let (service, _target) =
            match self.github_remote_target(&arguments.repository, path.as_deref()) {
                Ok(target) => target,
                Err(error) => return ToolResult::failure(call, error),
            };
        match service.remote_refs_authenticated(
            branch.as_deref(),
            token,
            GITHUB_PUSH_REMOTE_READ_DEADLINE,
        ) {
            Ok(report) => ToolResult::success(
                call,
                self.limit_output(github_remote_refs_result(
                    &report,
                    branch.as_deref(),
                    refs.as_deref(),
                )),
            ),
            Err(error) => ToolResult::failure(call, error.message),
        }
    }

    /// Refreshes the checkout's remote-tracking refs with the connected account,
    /// so the agent's own git commands see the real remote state mid-session
    /// instead of a cached `origin/*` left behind by a credential-less fetch.
    ///
    /// This is the explicit refresh, so a failed or expired fetch is reported as
    /// a failed call rather than degraded to an advisory note: the caller asked
    /// for the refresh and must learn that `refs/remotes/origin/*` is unchanged.
    pub(super) fn github_fetch(&self, call: &ToolCall) -> ToolResult {
        let arguments: GitHubFetchArguments = match parse_arguments(call) {
            Ok(arguments) => arguments,
            Err(error) => return ToolResult::failure(call, error),
        };
        let token = match self.github_token.as_deref() {
            Some(token) => token,
            None => return ToolResult::failure(call, GITHUB_NOT_CONNECTED),
        };
        let path = optional_text(arguments.path);
        let (service, _target) =
            match self.github_remote_target(&arguments.repository, path.as_deref()) {
                Ok(target) => target,
                Err(error) => return ToolResult::failure(call, error),
            };
        let status = match service.status() {
            Ok(status) => status,
            Err(error) => return ToolResult::failure(call, error.message),
        };
        match service.refresh_origin_default_branch(
            status.head.as_deref(),
            Some(token),
            GITHUB_BASE_FRESHNESS_DEADLINE,
        ) {
            Ok(report) => ToolResult::success(
                call,
                self.limit_output(github_fetch_result(
                    &report,
                    &arguments.repository,
                    status.branch.as_deref(),
                )),
            ),
            // The caller asked for this refresh, so the VCS failure is the
            // answer rather than a note. Missing repository access is the one
            // cause the server observed, so only that case names it; otherwise
            // the wording stays generic and claims no cause.
            Err(error) => ToolResult::failure(
                call,
                format!(
                    "{}\nrefs/remotes/origin/* was left unchanged. {}",
                    error.message,
                    github_fetch_failure_guidance(self.github_repository_access)
                ),
            ),
        }
    }

    /// Resolves the checkout at `path` and its `origin` remote to the target a
    /// push or a remote read reports. A repository the caller did not name and an
    /// origin that is neither GitHub nor a local path are refused the same way for
    /// both tools.
    pub(super) fn github_remote_target(
        &self,
        repository: &str,
        path: Option<&str>,
    ) -> std::result::Result<(GitService, String), String> {
        if !valid_github_repository(repository) {
            return Err("repository must be in owner/name format".to_owned());
        }
        let cwd = match path {
            Some(path) => self.resolve_relative(path)?,
            None => self.default_directory(),
        };
        let service = GitService::open(&cwd).map_err(|error| error.message)?;
        let origin = match service
            .remote_url("origin")
            .map_err(|error| error.message)?
        {
            Some(origin) => origin,
            None => return Err("the repository has no 'origin' remote".to_owned()),
        };
        let target = match classify_push_remote(&origin) {
            Some(PushRemote::GitHub(remote_repository)) => {
                if !remote_repository.eq_ignore_ascii_case(repository) {
                    return Err(format!(
                        "the 'origin' remote points at {remote_repository}, not the requested repository {repository}"
                    ));
                }
                remote_repository
            }
            Some(PushRemote::Local) => origin.clone(),
            None => {
                return Err(format!(
                    "the 'origin' remote is not a GitHub repository URL: {origin}"
                ));
            }
        };
        Ok((service, target))
    }

    /// The connected account's token, or the shared "not connected" failure.
    pub(super) fn github_token(&self) -> std::result::Result<&str, String> {
        self.github_token
            .as_deref()
            .ok_or_else(|| GITHUB_NOT_CONNECTED.to_owned())
    }

    pub(super) fn github_api(
        &self,
        method: &str,
        repository: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> std::result::Result<serde_json::Value, String> {
        let token = self.github_token()?;
        if !valid_github_repository(repository) {
            return Err("repository must be in owner/name format".to_owned());
        }
        self.github_rest(token, method, &format!("repos/{repository}/{path}"), body)
    }

    /// Reads one organization-scoped path below `/orgs`. An organization has no
    /// `owner/name` repository, so those routes cannot go through
    /// [`Self::github_api`]; this shares the transport, the token check, the
    /// status handling, and the decoding with it.
    pub(super) fn github_org_get(
        &self,
        owner: &str,
        path: &str,
    ) -> std::result::Result<serde_json::Value, String> {
        let token = self.github_token()?;
        self.github_rest(token, "GET", &format!("orgs/{owner}/{path}"), None)
    }

    /// Performs one REST call below the API base. The request is named in every
    /// failure, which is what makes a rejected or invented route
    /// distinguishable from a genuinely missing resource.
    pub(super) fn github_rest(
        &self,
        token: &str,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> std::result::Result<serde_json::Value, String> {
        let url = format!("{}/{path}", self.github_api_base.trim_end_matches('/'));
        let request = format!("{method} /{path}");
        let (status, body) = github_request(&request, method, &url, token, body)?;
        if status >= 400 {
            return Err(format!(
                "GitHub API returned HTTP {status} for {request}: {}",
                truncate_text(&body, 1024)
            ));
        }
        // Some write endpoints (for example, removing a label) answer 204 with
        // an empty body, which is a success but not valid JSON.
        if body.trim().is_empty() {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_str(&body)
            .map_err(|error| format!("GitHub returned an invalid response: {error}"))
    }

    /// Runs one GitHub GraphQL operation and returns the parsed response
    /// envelope so callers can read `data`.
    ///
    /// Draft state is exposed only through the `markPullRequestReadyForReview`
    /// and `convertPullRequestToDraft` mutations, so this is the sibling
    /// transport for the REST `github_api` helper. GitHub reports
    /// GraphQL failures as HTTP 200 with an `errors` array, so those messages
    /// take precedence over the status code.
    pub(super) fn github_graphql(
        &self,
        operation: &str,
        query: &str,
        variables: serde_json::Value,
    ) -> std::result::Result<serde_json::Value, String> {
        let token = self
            .github_token
            .as_deref()
            .ok_or_else(|| GITHUB_NOT_CONNECTED.to_owned())?;
        let url = format!("{}/graphql", self.github_api_base.trim_end_matches('/'));
        let body = serde_json::json!({ "query": query, "variables": variables });
        let request = format!("POST /graphql (GraphQL {operation})");
        let (status, body) = github_request(&request, "POST", &url, token, Some(body))?;
        let parsed = serde_json::from_str::<serde_json::Value>(&body);
        if let Ok(value) = &parsed
            && let Some(messages) = github_graphql_errors(value)
        {
            return Err(format!(
                "GitHub GraphQL {operation} failed: {}",
                truncate_text(&messages, 1024)
            ));
        }
        if status >= 400 {
            return Err(format!(
                "GitHub GraphQL {operation} returned HTTP {status}: {}",
                truncate_text(&body, 1024)
            ));
        }
        parsed.map_err(|error| {
            format!("GitHub GraphQL {operation} returned an invalid response: {error}")
        })
    }
}

/// A single GitHub owner or repository name: non-empty and limited to the
/// characters a login or repository name may use, so it cannot change the shape
/// of a request path.
pub(super) fn valid_github_owner(owner: &str) -> bool {
    !owner.is_empty()
        && owner
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub(super) fn valid_github_repository(repository: &str) -> bool {
    let mut parts = repository.split('/');
    let (Some(owner), Some(name)) = (parts.next(), parts.next()) else {
        return false;
    };
    parts.next().is_none() && valid_github_owner(owner) && valid_github_owner(name)
}

/// Performs one GitHub HTTP request and returns its status and raw body.
///
/// The REST and GraphQL helpers share this transport so the client, the
/// authentication headers, and the timeout live in one place. `request` names
/// the call in every failure, which is what makes a rejected or invented route
/// distinguishable from a genuinely missing resource.
pub(super) fn github_request(
    request: &str,
    method: &str,
    url: &str,
    token: &str,
    body: Option<serde_json::Value>,
) -> std::result::Result<(u16, String), String> {
    if !matches!(method, "GET" | "POST" | "PATCH" | "DELETE") {
        return Err(format!(
            "unsupported GitHub API method {method} for {request}"
        ));
    }
    run_async(async {
        let client = shared_http_client()?;
        let payload = body.unwrap_or_else(|| serde_json::json!({}));
        let outgoing = match method {
            "GET" => client.get(url),
            "POST" => client.post(url).json(&payload),
            "PATCH" => client.patch(url).json(&payload),
            _ => client.delete(url),
        }
        .timeout(GITHUB_REQUEST_TIMEOUT);
        let response = outgoing
            .header("Accept", "application/vnd.github+json")
            .header("Authorization", format!("Bearer {token}"))
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("User-Agent", "Loom")
            .send()
            .await
            .map_err(|error| format!("GitHub request failed for {request}: {error}"))?;
        let status = response.status().as_u16();
        let text = response
            .text()
            .await
            .map_err(|error| format!("GitHub request failed for {request}: {error}"))?;
        Ok::<_, String>((status, text))
    })
}

/// Joins the `errors` array of a GraphQL response into one message. GitHub
/// answers a failed GraphQL operation with HTTP 200, so this array is the only
/// failure signal for those responses.
pub(super) fn github_graphql_errors(value: &serde_json::Value) -> Option<String> {
    let errors = value.get("errors")?.as_array()?;
    if errors.is_empty() {
        return None;
    }
    Some(
        errors
            .iter()
            .map(|error| {
                error
                    .get("message")
                    .and_then(serde_json::Value::as_str)
                    .map_or_else(|| error.to_string(), str::to_owned)
            })
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// Reads the `url` field of a pull request node, which is optional here.
pub(super) fn github_pull_request_url(node: &serde_json::Value) -> String {
    node.get("url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Bounded result payload shared by the two pull request draft-state tools.
pub(super) fn github_draft_state_result(
    repository: &str,
    number: u64,
    draft: bool,
    url: &str,
    changed: bool,
    message: String,
) -> serde_json::Value {
    serde_json::json!({
        "repository": repository,
        "number": number,
        "draft": draft,
        "url": url,
        "changed": changed,
        "message": message,
    })
}

/// Conclusions and commit-status states that mean a revision did not pass.
/// `action_required`, `cancelled`, `startup_failure`, `stale`, and `timed_out`
/// are all "not green" to a session waiting on the result, and a commit status
/// reports a broken service as `error` rather than `failure`.
pub(super) const GITHUB_FAILED_CHECK_CONCLUSIONS: [&str; 7] = [
    "action_required",
    "cancelled",
    "error",
    "failure",
    "stale",
    "startup_failure",
    "timed_out",
];

/// Percent-encodes a revision for use inside a request path while keeping `/`
/// literal: GitHub resolves multi-segment refs such as `loom/feature-branch` or
/// `heads/main` from the path itself, so encoding the slashes would break the
/// common case of a pushed feature branch.
pub(super) fn encode_github_revision(revision: &str) -> String {
    let mut encoded = String::with_capacity(revision.len());
    for byte in revision.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Borrows the array under `key`, treating a missing or malformed field as an
/// empty list so a partial response from one endpoint cannot hide the other
/// endpoint's entries.
pub(super) fn github_json_array<'a>(
    value: &'a serde_json::Value,
    key: &str,
) -> &'a [serde_json::Value] {
    value
        .get(key)
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// Reads a string field, defaulting to an empty string so a partial entry still
/// has the shape the caller expects.
pub(super) fn github_entry_text<'a>(value: &'a serde_json::Value, key: &str) -> &'a str {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
}

/// Shortens one organization issue type to the name a caller writes and the id
/// that identifies it.
pub(super) fn github_issue_type_entry(issue_type: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "id": issue_type.get("id").cloned().unwrap_or(serde_json::Value::Null),
        "name": github_entry_text(issue_type, "name"),
    })
}

/// The issue type a create or update response carries, flattened to its name.
/// GitHub reports the type either as the name itself or as the type object with
/// a `name`, and a caller needs one of them to confirm what is set.
pub(super) fn github_issue_type_name(value: &serde_json::Value) -> Option<String> {
    let issue_type = value.get("type")?;
    if let Some(name) = issue_type.as_str() {
        return (!name.is_empty()).then(|| name.to_owned());
    }
    issue_type
        .get("name")
        .and_then(serde_json::Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

/// Renders a created or updated issue for the tool result: the issue object the
/// API returned, unchanged, plus its `type` so a caller can confirm the type it
/// set without reading the issue again. `requested` covers a response that does
/// not carry a type at all, which would otherwise leave the caller unable to
/// tell whether the write took effect.
pub(super) fn github_issue_result(value: &serde_json::Value, requested: Option<&str>) -> String {
    let Some(fields) = value.as_object() else {
        return value.to_string();
    };
    let mut result = fields.clone();
    if let Some(name) = github_issue_type_name(value).or_else(|| requested.map(str::to_owned)) {
        result.insert("type".to_owned(), serde_json::json!(name));
    }
    serde_json::Value::Object(result).to_string()
}

/// Keeps the API's rejection verbatim and adds where a valid name comes from.
/// An issue type is the one rejected field whose accepted values belong to the
/// organization rather than to the API's own vocabulary, so a `422` on a write
/// that carried a type must also say how to find a name that works.
pub(super) fn github_issue_type_error(error: String, requested: Option<&str>) -> String {
    match requested {
        Some(name) if error.contains("HTTP 422") => format!(
            "{error}\nHint: the organization may not define the issue type '{name}'; github_list_issue_types lists the names it does define."
        ),
        _ => error,
    }
}

/// The link to a check entry's details: check runs expose `html_url` and
/// `details_url`, commit statuses expose `target_url`.
pub(super) fn github_entry_link(value: &serde_json::Value) -> &str {
    ["html_url", "details_url", "target_url"]
        .into_iter()
        .find_map(|key| value.get(key).and_then(serde_json::Value::as_str))
        .unwrap_or_default()
}

/// Shortens one workflow check run to what a session needs: the job name, its
/// progress, its conclusion, and the link to its details.
pub(super) fn github_check_run_entry(run: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "kind": "check_run",
        "name": github_entry_text(run, "name"),
        "status": github_entry_text(run, "status"),
        "conclusion": run.get("conclusion").and_then(serde_json::Value::as_str),
        "url": github_entry_link(run),
    })
}

/// Shortens one commit status the same way. GitHub reports a commit status'
/// result in `state`, and `pending` is the only state that means "still
/// running", so it is mapped onto the check-run vocabulary the summary uses.
/// A missing state is treated as unfinished, so a partial response is never
/// reported as a pass.
pub(super) fn github_commit_status_entry(status: &serde_json::Value) -> serde_json::Value {
    let state = github_entry_text(status, "state");
    let pending = matches!(state, "pending" | "");
    serde_json::json!({
        "kind": "status",
        "name": github_entry_text(status, "context"),
        "status": if pending { "in_progress" } else { "completed" },
        "conclusion": (!pending && !state.is_empty()).then(|| state.to_owned()),
        "url": github_entry_link(status),
    })
}

/// The overall state of one revision, derived from its entries: `none` when
/// nothing has reported yet, `pending` while any entry is unfinished,
/// `failure` when any finished entry did not pass, otherwise `success`.
///
/// A failure outranks a still-running entry: a session must not be told a
/// revision is merely pending when a finished job already failed.
pub(super) fn github_check_state(entries: &[serde_json::Value]) -> &'static str {
    if entries.is_empty() {
        return "none";
    }
    let mut pending = false;
    for entry in entries {
        if entry.get("status").and_then(serde_json::Value::as_str) != Some("completed") {
            pending = true;
            continue;
        }
        if GITHUB_FAILED_CHECK_CONCLUSIONS.contains(&github_entry_text(entry, "conclusion")) {
            return "failure";
        }
    }
    if pending { "pending" } else { "success" }
}

/// A one-line summary of [`github_check_state`] for the tool result.
pub(super) fn github_check_state_message(state: &str) -> &'static str {
    match state {
        "none" => "No check run or commit status has reported for this revision yet.",
        "pending" => "Checks are still running for this revision.",
        "failure" => "At least one check did not pass for this revision.",
        _ => "Every reported check passed for this revision.",
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubBranchChecksArguments {
    pub(super) repository: String,
    pub(super) revision: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubPullRequestListArguments {
    pub(super) repository: String,
    pub(super) state: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubPullRequestArguments {
    pub(super) repository: String,
    pub(super) number: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubCreatePullRequestArguments {
    pub(super) repository: String,
    pub(super) title: String,
    pub(super) head: String,
    pub(super) base: String,
    pub(super) body: Option<String>,
    pub(super) draft: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubPushBranchArguments {
    pub(super) repository: String,
    pub(super) branch: Option<String>,
    pub(super) path: Option<String>,
    /// Remote branch to update when it differs from the local branch name.
    pub(super) remote_branch: Option<String>,
    /// Delete the remote ref instead of pushing to it.
    pub(super) delete: Option<bool>,
    /// Push the local tag named by `branch` instead of a branch.
    pub(super) tag: Option<bool>,
    /// Report the update without sending it.
    pub(super) dry_run: Option<bool>,
    /// The revision the caller believes the remote branch is at. Supplying it asks
    /// for a force-with-lease rewrite instead of a fast-forward-only push.
    pub(super) lease: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubListRemoteRefsArguments {
    pub(super) repository: String,
    pub(super) path: Option<String>,
    /// Local branch to report ahead/behind for.
    pub(super) branch: Option<String>,
    /// Full ref-name prefix such as `refs/heads/` or `refs/tags/`; only the
    /// refs that start with it are listed.
    pub(super) refs: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubFetchArguments {
    pub(super) repository: String,
    pub(super) path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubListIssuesArguments {
    pub(super) repository: String,
    pub(super) state: Option<String>,
    pub(super) labels: Option<Vec<String>>,
}

/// Arguments of the organization-scoped issue-type read. Issue types are
/// defined by an organization, not by a repository, so this tool takes the
/// owner directly: that is the path segment `GET /orgs/{org}/issue-types`
/// needs, and it stays usable for an organization a session has no repository
/// in.
#[derive(Debug, Deserialize)]
pub(super) struct GitHubListIssueTypesArguments {
    pub(super) owner: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubIssueArguments {
    pub(super) repository: String,
    pub(super) number: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubCreateIssueArguments {
    pub(super) repository: String,
    pub(super) title: String,
    pub(super) body: Option<String>,
    pub(super) labels: Option<Vec<String>>,
    /// The organization-defined issue type name. GitHub writes and reports it
    /// as `type`, so the argument keeps that name.
    #[serde(rename = "type")]
    pub(super) issue_type: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubUpdateIssueArguments {
    pub(super) repository: String,
    pub(super) number: u64,
    pub(super) title: Option<String>,
    pub(super) body: Option<String>,
    pub(super) state: Option<String>,
    pub(super) labels: Option<Vec<String>>,
    /// The organization-defined issue type name. GitHub writes and reports it
    /// as `type`, so the argument keeps that name.
    #[serde(rename = "type")]
    pub(super) issue_type: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubCommentArguments {
    pub(super) repository: String,
    pub(super) number: u64,
    pub(super) body: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubUpdatePullRequestArguments {
    pub(super) repository: String,
    pub(super) number: u64,
    pub(super) title: Option<String>,
    pub(super) body: Option<String>,
    pub(super) base: Option<String>,
    pub(super) state: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitHubLabelsArguments {
    pub(super) repository: String,
    pub(super) number: u64,
    pub(super) labels: Vec<String>,
}

/// Trims and rejects empty labels so a blank name never reaches the API as a
/// silent no-op or a confusing 404.
pub(super) fn normalize_github_labels(
    labels: &[String],
) -> std::result::Result<Vec<String>, String> {
    if labels.is_empty() {
        return Err("labels must not be empty".to_owned());
    }
    let mut normalized = Vec::with_capacity(labels.len());
    for label in labels {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            return Err("labels must not contain empty names".to_owned());
        }
        normalized.push(trimmed.to_owned());
    }
    Ok(normalized)
}

/// Percent-encodes a value for use as a single URL path segment. Label names
/// may contain spaces or slashes, which must not split the path.
pub(super) fn encode_github_path_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Turns a blank or whitespace-only optional string into `None` and trims a
/// non-blank one, so a strict provider schema that forces a caller to send every
/// property does not turn an omitted argument into a blank value the tool would
/// otherwise refuse.
pub(super) fn optional_text(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Maps a blank or whitespace-only optional string to `None` and returns every
/// other value untouched. An issue body keeps its own indentation and trailing
/// blank lines, unlike an identifier-like argument, while a blank value a strict
/// provider schema forces the caller to send still means omitted.
pub(super) fn non_blank_text(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

/// Validates the optional ref-name prefix of `github_list_remote_refs`. Only a
/// full ref name is accepted, so a caller cannot ask for a short name such as
/// `heads` that matches no advertised ref and reads like an empty remote.
pub(super) fn normalize_ref_prefix(
    value: Option<&str>,
) -> std::result::Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    if !value.starts_with("refs/") {
        return Err(format!(
            "refs must be a full ref name such as 'refs/heads/' or 'refs/tags/', not '{value}'"
        ));
    }
    Ok(Some(value.to_owned()))
}

/// Refuses argument combinations that would have to guess what the caller meant,
/// before any remote is contacted.
pub(super) fn validate_push_arguments(
    tag: bool,
    delete: bool,
    branch: Option<&str>,
    remote_branch: Option<&str>,
    lease: Option<&str>,
) -> std::result::Result<(), String> {
    if tag && remote_branch.is_some() {
        return Err(
            "tag and remote_branch cannot be combined: a tag is pushed to refs/tags/<branch>"
                .to_owned(),
        );
    }
    if delete && lease.is_some() {
        return Err(
            "delete and lease cannot be combined: a lease rewrites a branch, while a delete removes the ref"
                .to_owned(),
        );
    }
    if tag && lease.is_some() {
        return Err(
            "tag and lease cannot be combined: a lease only applies to a branch push".to_owned(),
        );
    }
    if tag && branch.is_none() {
        return Err(if delete {
            "deleting a tag needs branch naming the tag to delete".to_owned()
        } else {
            "pushing a tag needs branch naming the local tag to push".to_owned()
        });
    }
    Ok(())
}

/// Renders what a push, a tag push, or a delete changed: the remote ref it
/// updated, the revision that ref held before the call, the revision it holds
/// now, and the commit range the update landed, followed by the base-freshness
/// note a branch push reports.
///
/// Every revision stated here comes from the call itself, so a caller can confirm
/// what reached the remote without fetching, and a ref the remote did not have is
/// stated as such instead of being left blank. A push that was asked to rewrite
/// the ref names the lease it verified, so the report says why rewriting was
/// allowed. A dry run renders the same facts with what would have happened
/// instead of what did.
pub(super) fn github_push_result(
    target: &str,
    branch: &str,
    lease: Option<&str>,
    report: &PushReport,
    freshness: Option<&str>,
) -> String {
    let previous = report
        .previous_revision
        .clone()
        .unwrap_or_else(|| "the ref did not exist".to_owned());
    if report.deleted {
        let headline = if report.dry_run {
            format!(
                "Dry run: would delete {} from {target}; nothing was written.",
                report.refname
            )
        } else {
            format!("Deleted {} from {target}.", report.refname)
        };
        return format!(
            "{headline}\nRemote ref: {}\nPrevious remote revision: {previous}",
            report.refname
        );
    }
    let is_tag = report.refname.starts_with("refs/tags/");
    let tag_name = report.refname.strip_prefix("refs/tags/").unwrap_or(branch);
    let headline = if is_tag {
        if report.dry_run {
            format!("Dry run: would push tag '{tag_name}' to {target}; nothing was written.")
        } else {
            format!("Pushed tag '{tag_name}' to {target}.")
        }
    } else {
        match (lease, report.dry_run) {
            (Some(lease), true) => format!(
                "Dry run: would force-push branch '{branch}' to {target} with force-with-lease: the remote {} still held {lease}; nothing was written.",
                report.refname
            ),
            (Some(lease), false) => format!(
                "Force-pushed branch '{branch}' to {target} with force-with-lease: the remote {} still held {lease}.",
                report.refname
            ),
            (None, true) => {
                format!("Dry run: would push branch '{branch}' to {target}; nothing was written.")
            }
            (None, false) => format!("Pushed branch '{branch}' to {target}."),
        }
    };
    let landed = match (
        report.previous_revision.as_deref(),
        report.commits,
        report.revision.as_deref(),
    ) {
        (Some(previous), Some(commits), Some(revision)) => {
            format!("{commits} commits from {previous}..{revision}")
        }
        (_, _, Some(revision)) => {
            format!("the remote ref did not exist, so the push created it at {revision}")
        }
        _ => "the update left no revision behind".to_owned(),
    };
    let mut result = format!(
        "{headline}\nRemote ref: {}\nPrevious remote revision: {previous}",
        report.refname
    );
    if let Some(revision) = report.revision.as_deref() {
        result.push_str(&format!("\nNew revision: {revision}"));
    }
    result.push_str(&format!(
        "\n{}: {landed}",
        if report.dry_run {
            "Would land"
        } else {
            "Landed"
        }
    ));
    if let Some(fast_forward) = report.fast_forward {
        result.push_str(&format!(
            "\nFast-forward: {}",
            if fast_forward { "yes" } else { "no" }
        ));
        if report.dry_run && !fast_forward {
            result.push_str(
                "\nThe update is not a fast-forward, so the remote would refuse it without a lease.",
            );
        }
    }
    if let Some(freshness) = freshness {
        result.push_str(&format!("\nBase freshness: {freshness}"));
    }
    result
}

/// Renders the refs the `origin` remote advertises: the remote, its heads and
/// tags one `refname revision` line each (limited to `refs` when the caller gave
/// a prefix), the tracking line of a local branch, and a note when a requested
/// branch is not advertised at all.
///
/// The tracking line and that note are decided from the unfiltered
/// advertisement, so a prefix narrows what is printed without changing what the
/// call reports about the branch it was asked about.
pub(super) fn github_remote_refs_result(
    report: &RemoteRefsReport,
    branch: Option<&str>,
    refs: Option<&str>,
) -> String {
    let mut lines = vec![format!("Remote: {}", report.remote), "Heads:".to_owned()];
    push_remote_ref_lines(&mut lines, &report.heads, refs);
    lines.push("Tags:".to_owned());
    push_remote_ref_lines(&mut lines, &report.tags, refs);
    if let Some(tracking) = &report.tracking {
        lines.push(format!(
            "Tracking '{}': local refs/heads/{} {} is {} ahead and {} behind origin/{} {}",
            tracking.branch,
            tracking.branch,
            tracking.local_revision,
            commit_count(tracking.ahead),
            commit_count(tracking.behind),
            tracking.branch,
            tracking.remote_revision
        ));
    }
    if let Some(branch) = branch
        && !report
            .heads
            .iter()
            .any(|head| head.refname == format!("refs/heads/{branch}"))
    {
        lines.push(format!(
            "The 'origin' remote does not advertise 'refs/heads/{branch}'; a push would create it."
        ));
    }
    lines.join("\n")
}

/// Appends one `refname revision` line per ref that starts with `prefix`, or
/// `none` for an empty selection.
pub(super) fn push_remote_ref_lines(
    lines: &mut Vec<String>,
    refs: &[RemoteRef],
    prefix: Option<&str>,
) {
    let matching = refs
        .iter()
        .filter(|reference| prefix.is_none_or(|prefix| reference.refname.starts_with(prefix)))
        .map(|reference| format!("{} {}", reference.refname, reference.revision))
        .collect::<Vec<_>>();
    if matching.is_empty() {
        lines.push("none".to_owned());
        return;
    }
    lines.extend(matching);
}

/// Renders the outcome of an explicit `origin` refresh: the remote-tracking
/// namespace it updated, the default branch the fetch resolved with its full
/// revision, the revision the checkout holds, and how far that revision is
/// behind the refreshed base. `repository` is the `owner/name` the caller asked
/// for, which is what it can recognize even when `origin` is a local path.
///
/// The refresh itself is the point of the call, so the numbers describe the
/// fetch performed here and never a cached `origin/*` ref, and a caller that is
/// behind is told what to do about it next.
pub(super) fn github_fetch_result(
    report: &RemoteRefreshReport,
    repository: &str,
    branch: Option<&str>,
) -> String {
    let checked_out = match branch {
        Some(branch) => format!("{} on branch {branch}", report.local_revision),
        None => format!("{} with a detached HEAD", report.local_revision),
    };
    let mut result = format!(
        "Refreshed refs/remotes/origin/* from 'origin' for {repository}; only local refs were written.\nDefault branch: {} {}\nChecked out: {checked_out}\nAgainst origin/{}: {} ahead and {} behind",
        report.default_branch,
        report.default_branch_revision,
        report.default_branch,
        report.ahead,
        report.behind
    );
    if report.behind > 0 {
        result.push_str(&format!(
            "\nThis checkout is behind origin/{}; rebase onto the refreshed base or branch from it before pushing.",
            report.default_branch
        ));
    }
    result
}

/// Explains what a failed explicit `origin` refresh leaves the caller with.
///
/// Only a missing repository grant is a cause the server observed, and only
/// that case names one: the generic sentence states what a private repository
/// needs without claiming it is what went wrong. The token is never part of
/// the answer.
pub(super) fn github_fetch_failure_guidance(repository_access: Option<bool>) -> &'static str {
    if repository_access == Some(false) {
        "The connected GitHub account is not authorized for repository access, which a private repository needs; authorize repository access in Loom settings and retry. The checkout itself carries no git credentials."
    } else {
        "A private repository needs a connected account with access to it, and the checkout itself carries no git credentials."
    }
}

/// `1 commit` or `N commits`, so a tracking line reads naturally.
pub(super) fn commit_count(count: usize) -> String {
    format!("{count} commit{}", if count == 1 { "" } else { "s" })
}

/// Resolves how far the checkout at `service` has drifted from the default
/// branch of its `origin`, as resolved by a bounded fetch performed now.
///
/// The record is advisory: a failed or expired fetch states the drift as unknown
/// instead of failing the caller, and a cached `origin/*` ref is never used as a
/// stand-in for the fetch that failed.
pub(super) fn checkout_base_refresh(
    service: &GitService,
    token: Option<&str>,
) -> ProjectWorktreeBaseRefresh {
    let head = service.status().ok().and_then(|status| status.head);
    match service.refresh_origin_default_branch(
        head.as_deref(),
        token,
        GITHUB_BASE_FRESHNESS_DEADLINE,
    ) {
        Ok(report) => ProjectWorktreeBaseRefresh::Fetched {
            remote: report.remote,
            base_revision: report.local_revision,
            default_branch: report.default_branch,
            default_branch_revision: report.default_branch_revision,
            ahead: u32::try_from(report.ahead).unwrap_or(u32::MAX),
            behind: u32::try_from(report.behind).unwrap_or(u32::MAX),
            fetched_at: report.fetched_at,
        },
        Err(error) => ProjectWorktreeBaseRefresh::Unavailable {
            remote: "origin".to_owned(),
            base_revision: head.unwrap_or_else(|| "HEAD".to_owned()),
            attempted_at: Timestamp::now(),
            warning: error.message,
        },
    }
}

/// Describes how far the checkout at `service` has drifted from the default
/// branch of its `origin`, as resolved by a bounded fetch performed now.
///
/// The note is advisory: a failed or expired fetch reports the drift as unknown
/// instead of failing the caller. The wording comes from
/// [`ProjectWorktreeBaseRefresh::summary`], so a pinned base reads the same
/// wherever it is reported.
pub(super) fn checkout_base_freshness_note(service: &GitService, token: Option<&str>) -> String {
    checkout_base_refresh(service, token).summary()
}

/// Refuses a force-with-lease rewrite of a branch whose base is known to be
/// behind the default branch it was pushed from.
///
/// A rewrite replaces the remote ref, so a base that is behind would publish a
/// branch without the commits the default branch gained after the checkout was
/// created. The refusal names the drift and the remedy, and it is decided before
/// the push is sent so the remote stays untouched. A fast-forward-only push is
/// never refused, and an unknown drift is never a reason to refuse on a guess.
/// A dry run is refused for the same reason, because the rewrite it reports is
/// the one a real push would perform.
pub(super) fn stale_base_lease_refusal(
    branch: &str,
    lease: Option<&str>,
    refresh: &ProjectWorktreeBaseRefresh,
) -> Option<String> {
    let ProjectWorktreeBaseRefresh::Fetched {
        remote,
        default_branch,
        behind,
        ..
    } = refresh
    else {
        return None;
    };
    if lease.is_none() || *behind == 0 {
        return None;
    }
    Some(format!(
        "Refused the force-with-lease rewrite of branch '{branch}' from a stale base: {}.\nThe force push was refused, so {remote}/{default_branch} was left untouched. Refresh the base with github_fetch, rebase onto the refreshed {remote}/{default_branch}, then retry the push.",
        refresh.summary()
    ))
}

pub(super) enum PushRemote {
    /// A GitHub remote whose `owner/name` must match the requested repository.
    GitHub(String),
    /// A local filesystem remote that never receives credentials.
    Local,
}

/// Classifies an origin URL as a GitHub remote, a local remote, or an
/// unsupported (potentially credential-receiving) network remote.
pub(super) fn classify_push_remote(origin: &str) -> Option<PushRemote> {
    if let Some(repository) = github_repository_from_remote(origin) {
        return Some(PushRemote::GitHub(repository));
    }
    let trimmed = origin.trim();
    let is_local = trimmed.starts_with("file://")
        || Path::new(trimmed).is_absolute()
        || trimmed.starts_with("./")
        || trimmed.starts_with("../");
    is_local.then_some(PushRemote::Local)
}

/// Extracts the `owner/name` repository from a GitHub HTTPS or SSH remote URL.
pub(super) fn github_repository_from_remote(remote: &str) -> Option<String> {
    let trimmed = remote.trim();
    let path = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
        .or_else(|| trimmed.strip_prefix("ssh://git@github.com/"))
        .or_else(|| trimmed.strip_prefix("git@github.com:"))?;
    let repository = path
        .trim_end_matches('/')
        .strip_suffix(".git")
        .unwrap_or_else(|| path.trim_end_matches('/'));
    valid_github_repository(repository).then(|| repository.to_owned())
}
