use std::{
    collections::VecDeque,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex},
    thread,
};

use loom_core::{AgentSessionId, ToolCallId};

use super::*;

fn workspace() -> PathBuf {
    let root = std::env::temp_dir().join(format!("loom-tools-{}", AgentSessionId::new()));
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("README.md"), "Loom workspace\n").unwrap();
    fs::write(root.join(".gitignore"), "ignored/\n").unwrap();
    fs::create_dir_all(root.join("ignored")).unwrap();
    fs::write(root.join("ignored/generated.txt"), "hidden\n").unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() { println!(\"hello\"); }\n",
    )
    .unwrap();
    root
}

fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        id: ToolCallId::new(),
        name: name.to_owned(),
        arguments,
    }
}

fn run_git(root: &Path, arguments: &[&str]) {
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

fn init_git_repository(root: &Path) -> String {
    fs::create_dir_all(root).unwrap();
    run_git(root, &["init", "-q"]);
    run_git(root, &["config", "user.email", "loom@example.test"]);
    run_git(root, &["config", "user.name", "Loom Test"]);
    fs::write(root.join("README.md"), "Loom workspace\n").unwrap();
    run_git(root, &["add", "--", "README.md"]);
    run_git(root, &["commit", "-qm", "initial"]);
    let output = Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(root)
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[derive(Clone)]
struct StaticSearchProvider {
    response: WebSearchResponse,
}

impl WebSearchProvider for StaticSearchProvider {
    fn search(&self, request: &WebSearchRequest) -> std::result::Result<WebSearchResponse, String> {
        assert_eq!(request.query, "Rust web search");
        assert_eq!(request.max_results, 2);
        assert_eq!(request.domains, ["rust-lang.org"]);
        Ok(self.response.clone())
    }
}

#[test]
fn executes_workspace_tools_with_scoped_paths() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();

    let files = executor.execute(&call("list_files", serde_json::json!({})));
    assert!(files.success);
    assert!(files.output.contains("README.md"));
    assert!(files.output.contains("src/main.rs"));
    assert!(!files.output.contains("ignored/generated.txt"));

    let read = executor.execute(&call("read_file", serde_json::json!({"path": "README.md"})));
    assert_eq!(read.output, "Loom workspace\n");

    let search = executor.execute(&call(
        "search_text",
        serde_json::json!({"query": "println"}),
    ));
    assert!(search.success);
    assert!(search.output.contains("src/main.rs:1"));

    let rust_search = executor.execute(&call(
        "search_text",
        serde_json::json!({"query": "println", "glob": "**/*.rs"}),
    ));
    assert!(rust_search.success);
    assert!(rust_search.output.contains("src/main.rs:1"));
    assert!(!rust_search.output.contains("README.md"));

    let patch = executor.execute(&call(
        "apply_patch",
        serde_json::json!({
            "path": "README.md",
            "old_text": "Loom workspace",
            "new_text": "Loom M1 workspace"
        }),
    ));
    assert!(patch.success);
    assert_eq!(
        fs::read_to_string(root.join("README.md")).unwrap(),
        "Loom M1 workspace\n"
    );
    fs::write(root.join("README.md"), "one\ntwo\nthree\n").unwrap();
    let ranged = executor.execute(&call(
        "read_file",
        serde_json::json!({"path": "README.md", "line_start": 2, "line_end": 3}),
    ));
    assert_eq!(ranged.output, "2:two\n3:three");

    let command = if cfg!(windows) {
        ("cmd", vec!["/C", "echo", "ok"])
    } else {
        ("printf", vec!["ok"])
    };
    let command_result = executor.execute(&call(
        "run_command",
        serde_json::json!({
            "command": command.0,
            "args": command.1,
            "cwd": root.display().to_string()
        }),
    ));
    assert!(command_result.success);
    assert!(command_result.output.contains("ok"));

    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn lists_and_reads_attached_directory_in_place() {
    let root = workspace();
    let source = std::env::temp_dir().join(format!("loom-tools-source-{}", AgentSessionId::new()));
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "attached content").unwrap();
    let workspace = Workspace::open(AgentSessionId::new(), &root).unwrap();
    workspace.mount_directory("sources/local", &source).unwrap();
    let executor = ToolExecutor::new_with_workspace(workspace);
    // Attached directories are opaque from the root, so the tool lists the
    // mount explicitly to see its contents.
    let listed = executor.execute(&call(
        "list_files",
        serde_json::json!({"path": "sources/local"}),
    ));
    assert!(listed.output.contains("sources/local/note.txt"));
    let read = executor.execute(&call(
        "read_file",
        serde_json::json!({"path": "sources/local/note.txt"}),
    ));
    assert_eq!(read.output, "attached content");
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(source).unwrap();
}

#[cfg(unix)]
#[test]
fn a_single_attached_directory_is_the_working_directory() {
    let root = workspace();
    let source = std::env::temp_dir().join(format!("loom-tools-dir-{}", AgentSessionId::new()));
    fs::create_dir(&source).unwrap();
    fs::write(source.join("notes.txt"), "user notes\n").unwrap();
    let workspace = Workspace::open(AgentSessionId::new(), &root).unwrap();
    workspace.mount_directory("demo", &source).unwrap();
    let executor = ToolExecutor::new_with_workspace(workspace);
    assert_eq!(executor.working_directory(), Some("demo"));

    // What the agent writes for the user lands in the user's folder, not in
    // Loom's own session storage at the root.
    let written = executor.execute(&call(
        "apply_patch",
        serde_json::json!({"path": "hello.py", "old_text": "", "new_text": "print(1)\n"}),
    ));
    assert!(written.success, "{}", written.output);
    assert!(
        written.output.contains("updated demo/hello.py"),
        "{}",
        written.output
    );
    assert_eq!(
        fs::read_to_string(source.join("hello.py")).unwrap(),
        "print(1)\n"
    );
    assert!(!root.join("hello.py").exists());

    // Reading, listing, and searching resolve there too.
    let read = executor.execute(&call("read_file", serde_json::json!({"path": "notes.txt"})));
    assert_eq!(read.output, "user notes\n");
    let listed = executor.execute(&call("list_files", serde_json::json!({})));
    assert!(
        listed.output.contains("demo/notes.txt"),
        "{}",
        listed.output
    );
    let found = executor.execute(&call("search_text", serde_json::json!({"query": "user"})));
    assert!(
        found.output.contains("demo/notes.txt:1"),
        "{}",
        found.output
    );

    // A command runs in the folder, so its own writes land there.
    let command = executor.execute(&call(
        "run_command",
        serde_json::json!({"command": "sh", "args": ["-c", "printf made > made.txt"]}),
    ));
    assert!(command.success, "{}", command.output);
    assert_eq!(fs::read_to_string(source.join("made.txt")).unwrap(), "made");
    assert!(!root.join("made.txt").exists());

    // Naming the mount explicitly is the same place, not a nested copy.
    let explicit = executor.execute(&call(
        "read_file",
        serde_json::json!({"path": "demo/hello.py"}),
    ));
    assert_eq!(explicit.output, "print(1)\n");

    // A path that leaves the root is still refused instead of being moved
    // under the working directory.
    let escape = executor.execute(&call(
        "read_file",
        serde_json::json!({"path": "../escape.txt"}),
    ));
    assert!(!escape.success, "{}", escape.output);
    assert!(
        escape.output.contains("inside the workspace root"),
        "{}",
        escape.output
    );

    // The run is told where its tools work.
    let instructions = session_directory_instructions(executor.workspace());
    assert!(
        instructions.starts_with("## Working directory\n"),
        "{instructions}"
    );
    assert!(instructions.contains("`demo/`"), "{instructions}");
    assert!(
        instructions.contains(&source.display().to_string()),
        "{instructions}"
    );

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(source).unwrap();
}

#[cfg(unix)]
#[test]
fn several_attached_directories_keep_the_workspace_root() {
    let root = workspace();
    let first = root.with_extension("first-mount");
    let second = root.with_extension("second-mount");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    let workspace = Workspace::open(AgentSessionId::new(), &root).unwrap();
    workspace.mount_directory("one", &first).unwrap();
    workspace.mount_directory("two", &second).unwrap();
    let executor = ToolExecutor::new_with_workspace(workspace);

    // There is no single input to choose, so the tools stay at the root and
    // the run is told to name the directory it means.
    assert_eq!(executor.working_directory(), None);
    let written = executor.execute(&call(
        "apply_patch",
        serde_json::json!({"path": "top.txt", "old_text": "", "new_text": "root\n"}),
    ));
    assert!(written.success, "{}", written.output);
    assert!(root.join("top.txt").is_file());
    assert!(!first.join("top.txt").exists());
    assert!(!second.join("top.txt").exists());
    let instructions = session_directory_instructions(executor.workspace());
    assert!(
        instructions.starts_with("## Session directories\n"),
        "{instructions}"
    );
    assert!(
        instructions.contains("Name the directory you mean"),
        "{instructions}"
    );
    assert!(instructions.contains("- `one/` -> "), "{instructions}");
    assert!(instructions.contains("- `two/` -> "), "{instructions}");

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(first).unwrap();
    fs::remove_dir_all(second).unwrap();
}

#[test]
fn a_session_without_an_attached_directory_has_no_working_directory() {
    let root = workspace();
    let workspace = Workspace::open(AgentSessionId::new(), &root).unwrap();
    assert_eq!(attached_working_directory(&workspace), None);
    assert_eq!(session_directory_instructions(&workspace), "");
    let executor = ToolExecutor::new_with_workspace(workspace);
    assert_eq!(executor.working_directory(), None);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rejects_paths_outside_workspace() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();

    let result = executor.execute(&call(
        "read_file",
        serde_json::json!({"path": "../secrets.txt"}),
    ));

    assert!(!result.success);
    assert!(result.output.contains("inside the workspace root"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn web_search_returns_structured_citations_and_uses_network_policy() {
    let root = workspace();
    let response = WebSearchResponse {
        query: "Rust web search".to_owned(),
        results: vec![WebSearchResult {
            title: "Rust".to_owned(),
            url: "https://www.rust-lang.org/".to_owned(),
            snippet: "A language empowering everyone.".to_owned(),
            source: Some("example".to_owned()),
        }],
    };
    let executor = ToolExecutor::new(&root)
        .unwrap()
        .with_web_search_provider(Arc::new(StaticSearchProvider { response }));

    let evaluation = executor
        .policy_evaluation(
            &call(
                "web_search",
                serde_json::json!({"query": "Rust web search"}),
            ),
            &ApprovalPolicy::default(),
        )
        .unwrap();
    assert_eq!(evaluation.action, ActionKind::Network);
    assert_eq!(
        evaluation.decision,
        loom_core::PolicyDecision::RequireApproval
    );

    let result = executor.execute(&call(
        "web_search",
        serde_json::json!({
            "query": "Rust web search",
            "max_results": 2,
            "domains": ["RUST-LANG.ORG."]
        }),
    ));
    assert!(result.success);
    assert!(result.output.contains("\"title\": \"Rust\""));
    assert!(
        result
            .output
            .contains("\"url\": \"https://www.rust-lang.org/\"")
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn web_search_rejects_invalid_limits_and_domains() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();

    let too_many = executor.execute(&call(
        "web_search",
        serde_json::json!({"query": "anything", "max_results": 11}),
    ));
    assert!(!too_many.success);
    assert!(too_many.output.contains("max_results"));

    let invalid_domain = executor.execute(&call(
        "web_search",
        serde_json::json!({"query": "anything", "domains": ["https://example.com"]}),
    ));
    assert!(!invalid_domain.success);
    assert!(invalid_domain.output.contains("invalid search domain"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn html_provider_parses_and_filters_results() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        let length = stream.read(&mut request).unwrap();
        let request = String::from_utf8_lossy(&request[..length]);
        assert!(request.starts_with("GET /search?"));
        assert!(request.contains("q=Rust+web+search"));
        let body = r#"
            <html><body>
              <div class="result">
                <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2F">Rust</a>
                <a class="result__snippet">A language empowering everyone.</a>
              </div>
              <div class="result">
                <a class="result__a" href="https://example.com/">Outside</a>
                <a class="result__snippet">Should be filtered.</a>
              </div>
            </body></html>
        "#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
    });

    let provider = HtmlSearchProvider::new(format!("http://{address}/search")).unwrap();
    let response = provider
        .search(&WebSearchRequest {
            query: "Rust web search".to_owned(),
            max_results: 2,
            domains: vec!["rust-lang.org".to_owned()],
        })
        .unwrap();
    server.join().unwrap();

    assert_eq!(response.results.len(), 1);
    assert_eq!(response.results[0].title, "Rust");
    assert_eq!(response.results[0].source.as_deref(), Some("html-search"));
}

#[test]
fn truncates_unicode_while_keeping_both_ends() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();
    let output = executor.limit_output(format!("head{}tail", "😀".repeat(20_000)));
    assert!(output.starts_with("head"));
    assert!(output.ends_with("tail"));
    assert!(output.contains("bytes omitted"));
    assert!(output.len() <= 64 * 1024);
    assert!(std::str::from_utf8(output.as_bytes()).is_ok());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn search_text_supports_literal_regex_context_and_limits() {
    let root = workspace();
    fs::write(
        root.join("src/main.rs"),
        "fn main() {}\nlet Needle = 1;\nlet other = 2;\n",
    )
    .unwrap();
    let executor = ToolExecutor::new(&root).unwrap();

    let literal = executor.execute(&call("search_text", serde_json::json!({"query": "Needle"})));
    assert!(literal.success);
    assert!(literal.output.contains("src/main.rs:2:let Needle = 1;"));

    let regex = executor.execute(&call(
        "search_text",
        serde_json::json!({
            "query": "needle = \\d+",
            "regex": true,
            "case_sensitive": false,
            "context": 1
        }),
    ));
    assert!(regex.success);
    assert!(regex.output.contains("src/main.rs:2:let Needle = 1;"));
    assert!(regex.output.contains("src/main.rs-1-fn main() {}"));
    assert!(regex.output.contains("src/main.rs-3-let other = 2;"));

    let invalid = executor.execute(&call(
        "search_text",
        serde_json::json!({"query": "(", "regex": true}),
    ));
    assert!(!invalid.success);
    assert!(invalid.output.contains("invalid regular expression"));

    let empty = executor.execute(&call(
        "search_text",
        serde_json::json!({"query": "", "regex": true}),
    ));
    assert!(!empty.success);

    let capped = executor.execute(&call(
        "search_text",
        serde_json::json!({"query": "let", "max_results": 1}),
    ));
    assert!(capped.success);
    assert!(capped.output.contains("stopped at 1 matches"));
    assert_eq!(capped.output.matches("src/main.rs").count(), 1);

    let zero = executor.execute(&call(
        "search_text",
        serde_json::json!({"query": "let", "max_results": 0}),
    ));
    assert!(!zero.success);
    assert!(zero.output.contains("max_results must be between"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn read_file_reports_line_ranges_and_file_size() {
    let root = workspace();
    fs::write(
        root.join("src/main.rs"),
        (1..=100)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let executor = ToolExecutor::new(&root).unwrap();

    let whole = executor.execute(&call(
        "read_file",
        serde_json::json!({"path": "src/main.rs"}),
    ));
    assert!(whole.success);
    assert!(whole.output.starts_with("line 1\n"));
    assert!(whole.output.ends_with("line 100"));

    let ranged = executor.execute(&call(
        "read_file",
        serde_json::json!({"path": "src/main.rs", "line_start": 10, "line_end": 20}),
    ));
    assert!(ranged.success);
    assert!(ranged.output.starts_with("10:line 10\n"));
    assert!(
        ranged
            .output
            .contains("showing lines 10-20 of 100; continue with line_start=21")
    );

    let past_end = executor.execute(&call(
        "read_file",
        serde_json::json!({"path": "src/main.rs", "line_start": 2, "line_end": 3}),
    ));
    assert!(past_end.output.starts_with("2:line 2\n3:line 3\n"));
    assert!(
        past_end
            .output
            .contains("of 100; continue with line_start=4")
    );

    let large = executor.execute(&call("read_file", serde_json::json!({"path": "README.md"})));
    assert_eq!(large.output, "Loom workspace\n");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn list_files_supports_depth_glob_and_entry_limits() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();

    let shallow = executor.execute(&call("list_files", serde_json::json!({"depth": 1})));
    assert!(shallow.success);
    assert!(shallow.output.contains("README.md"));
    assert!(!shallow.output.contains("src/main.rs"));

    let globbed = executor.execute(&call("list_files", serde_json::json!({"glob": "**/*.rs"})));
    assert!(globbed.success);
    assert!(globbed.output.contains("src/main.rs"));
    assert!(!globbed.output.contains("README.md"));

    let capped = executor.execute(&call("list_files", serde_json::json!({"max_entries": 1})));
    assert!(capped.success);
    assert!(capped.output.contains("showing first 1 entries"));

    let invalid_depth = executor.execute(&call("list_files", serde_json::json!({"depth": 0})));
    assert!(!invalid_depth.success);
    assert!(invalid_depth.output.contains("depth must be between"));

    let invalid_glob = executor.execute(&call("list_files", serde_json::json!({"glob": "["})));
    assert!(!invalid_glob.success);
    assert!(invalid_glob.output.contains("invalid glob"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn glob_returns_bounded_matching_paths() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();

    let result = executor.execute(&call(
        "glob",
        serde_json::json!({"pattern": "**/*.rs", "max_entries": 5}),
    ));
    assert!(result.success);
    assert!(result.output.contains("src/main.rs"));
    assert!(!result.output.contains("README.md"));

    let empty = executor.execute(&call("glob", serde_json::json!({"pattern": ""})));
    assert!(!empty.success);

    let capped = executor.execute(&call(
        "glob",
        serde_json::json!({"pattern": "**/*", "max_entries": 1}),
    ));
    assert!(capped.success);
    assert!(capped.output.contains("showing first 1 entries"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn apply_patch_supports_multiple_edits_and_rejects_conflicting_forms() {
    let root = workspace();
    fs::write(root.join("src/main.rs"), "alpha\nbeta\ngamma\n").unwrap();
    let executor = ToolExecutor::new(&root).unwrap();

    let applied = executor.execute(&call(
        "apply_patch",
        serde_json::json!({
            "path": "src/main.rs",
            "edits": [
                {"old_text": "alpha", "new_text": "ALPHA"},
                {"old_text": "gamma", "new_text": "GAMMA"}
            ]
        }),
    ));
    assert!(applied.success);
    assert_eq!(
        fs::read_to_string(root.join("src/main.rs")).unwrap(),
        "ALPHA\nbeta\nGAMMA\n"
    );

    let mixed = executor.execute(&call(
        "apply_patch",
        serde_json::json!({
            "path": "src/main.rs",
            "old_text": "ALPHA",
            "new_text": "x",
            "edits": [{"old_text": "beta", "new_text": "y"}]
        }),
    ));
    assert!(!mixed.success);
    assert!(
        mixed.output.contains("send only one form"),
        "{}",
        mixed.output
    );
    assert!(
        mixed.output.contains("duplicates none of the edits"),
        "{}",
        mixed.output
    );

    let missing = executor.execute(&call(
        "apply_patch",
        serde_json::json!({"path": "src/main.rs"}),
    ));
    assert!(!missing.success);
    assert!(missing.output.contains("requires edits"));
    fs::remove_dir_all(root).unwrap();
}

/// Half a legacy pair is not a duplicate of any edit, so it is reported as
/// an incomplete single-pair form instead.
#[test]
fn apply_patch_reports_a_partial_legacy_pair_as_incomplete() {
    let root = workspace();
    fs::write(root.join("src/main.rs"), "alpha\nbeta\n").unwrap();
    let executor = ToolExecutor::new(&root).unwrap();

    for arguments in [
        serde_json::json!({
            "path": "src/main.rs",
            "old_text": "beta",
            "edits": [{"old_text": "alpha", "new_text": "ALPHA"}]
        }),
        serde_json::json!({
            "path": "src/main.rs",
            "new_text": "BETA",
            "edits": [{"old_text": "alpha", "new_text": "ALPHA"}]
        }),
    ] {
        let result = executor.execute(&call("apply_patch", arguments));
        assert!(!result.success, "{}", result.output);
        assert!(
            result.output.contains("send only one form"),
            "{}",
            result.output
        );
        assert!(
            result.output.contains("needs both old_text and new_text"),
            "{}",
            result.output
        );
        assert!(
            !result.output.contains("duplicates none of the edits"),
            "{}",
            result.output
        );
    }
    assert_eq!(
        fs::read_to_string(root.join("src/main.rs")).unwrap(),
        "alpha\nbeta\n"
    );
    fs::remove_dir_all(root).unwrap();
}

/// Callers repeat the same replacement in both forms often enough that the
/// duplicate is the reported failure, so a legacy pair equal to an edit is
/// accepted and applied once instead of treated as a conflict.
#[test]
fn apply_patch_accepts_a_legacy_pair_duplicating_the_only_edit() {
    let root = workspace();
    fs::write(root.join("src/main.rs"), "alpha\nbeta\n").unwrap();
    let executor = ToolExecutor::new(&root).unwrap();

    let applied = executor.execute(&call(
        "apply_patch",
        serde_json::json!({
            "path": "src/main.rs",
            "old_text": "alpha",
            "new_text": "ALPHA",
            "edits": [{"old_text": "alpha", "new_text": "ALPHA"}]
        }),
    ));

    assert!(applied.success, "{}", applied.output);
    // A second application of the same replacement would no longer match,
    // so the file changing once is what shows the duplicate was ignored.
    assert_eq!(
        fs::read_to_string(root.join("src/main.rs")).unwrap(),
        "ALPHA\nbeta\n"
    );
    assert!(
        applied.output.contains("updated src/main.rs"),
        "{}",
        applied.output
    );
    assert!(!applied.output.contains("(2 edits)"), "{}", applied.output);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn apply_patch_accepts_a_legacy_pair_duplicating_one_of_several_edits() {
    let root = workspace();
    fs::write(root.join("src/main.rs"), "alpha\nbeta\ngamma\n").unwrap();
    let executor = ToolExecutor::new(&root).unwrap();

    let applied = executor.execute(&call(
        "apply_patch",
        serde_json::json!({
            "path": "src/main.rs",
            "old_text": "gamma",
            "new_text": "GAMMA",
            "edits": [
                {"old_text": "alpha", "new_text": "ALPHA"},
                {"old_text": "gamma", "new_text": "GAMMA"}
            ]
        }),
    ));

    assert!(applied.success, "{}", applied.output);
    assert_eq!(
        fs::read_to_string(root.join("src/main.rs")).unwrap(),
        "ALPHA\nbeta\nGAMMA\n"
    );
    assert!(applied.output.contains("(2 edits)"), "{}", applied.output);
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn run_command_separates_streams_and_enforces_timeout() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();

    let streams = executor.execute(&call(
        "run_command",
        serde_json::json!({
            "command": "sh",
            "args": ["-c", "echo out; echo err 1>&2"]
        }),
    ));
    assert!(streams.success);
    assert!(streams.output.contains("stdout:\nout"));
    assert!(streams.output.contains("stderr:\nerr"));
    assert!(streams.output.contains("exit status:"));

    let timed_out = executor.execute(&call(
        "run_command",
        serde_json::json!({"command": "sleep", "args": ["5"], "timeout_ms": 200}),
    ));
    assert!(!timed_out.success);
    assert!(timed_out.output.contains("timed out"));

    // A background grandchild must not survive the timeout and keep the
    // command's pipes open, which would block the output readers forever.
    let grouped = executor.execute(&call(
        "run_command",
        serde_json::json!({
            "command": "sh",
            "args": ["-c", "sleep 30 & wait"],
            "timeout_ms": 200
        }),
    ));
    assert!(!grouped.success);
    assert!(grouped.output.contains("timed out"));

    // stdin is closed so a command cannot block waiting for terminal input.
    let no_stdin = executor.execute(&call(
        "run_command",
        serde_json::json!({
            "command": "sh",
            "args": ["-c", "read line; echo done"]
        }),
    ));
    assert!(no_stdin.success);
    assert!(no_stdin.output.contains("done"));

    let invalid = executor.execute(&call(
        "run_command",
        serde_json::json!({"command": "true", "timeout_ms": 50}),
    ));
    assert!(!invalid.success);
    assert!(invalid.output.contains("timeout_ms must be between"));
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn run_command_always_runs_with_a_path_covering_the_baseline() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();
    let printed = executor.execute(&call(
        "run_command",
        serde_json::json!({
            "command": "sh",
            "args": ["-c", "printf '%s\\n' \"$PATH\" | tr ':' '\\n'"]
        }),
    ));
    assert!(printed.success, "{}", printed.output);
    for directory in ["/usr/local/bin", "/usr/bin", "/bin"] {
        assert!(
            printed.output.lines().any(|line| line == directory),
            "'{}' must carry the baseline directory {directory}",
            printed.output
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn run_command_uses_the_session_build_cache() {
    let root = workspace();
    let cache_root = root.join("build-cache");
    let session_id = AgentSessionId::new();
    let workspace = Workspace::open(session_id, &root).unwrap();
    let executor =
        ToolExecutor::new_with_workspace(workspace).with_build_cache_root(Some(cache_root.clone()));
    let printed = executor.execute(&call(
        "run_command",
        serde_json::json!({
            "command": "sh",
            "args": ["-c", "printf '%s|%s|%s' \"$CARGO_TARGET_DIR\" \"$CARGO_INCREMENTAL\" \"$CARGO_PROFILE_DEV_DEBUG\""]
        }),
    ));
    assert!(printed.success, "{}", printed.output);
    let expected = cache_root.join(session_id.to_string());
    assert!(
        printed
            .output
            .contains(&expected.to_string_lossy().to_string()),
        "the command must build into '{}': {}",
        expected.display(),
        printed.output
    );
    // A build's size is bounded whether or not the cache is configured:
    // no incremental state and no debug info.
    assert!(
        printed.output.contains("|0|0"),
        "the build must be bounded: {}",
        printed.output
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn run_command_observes_cancellation() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();
    let token = CancellationToken::new();
    let canceller = token.clone();
    let worker = thread::spawn(move || {
        thread::sleep(Duration::from_millis(150));
        canceller.cancel();
    });
    let started = Instant::now();
    let result = executor.execute_with_cancel(
        &call(
            "run_command",
            serde_json::json!({"command": "sleep", "args": ["30"], "timeout_ms": 30_000}),
        ),
        &token,
    );
    worker.join().unwrap();
    assert!(!result.success);
    assert!(result.output.contains("cancelled"));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a cancelled command must terminate promptly instead of running to its timeout"
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn run_command_does_not_wait_on_a_backgrounded_writer() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();
    // The backgrounded `sleep` inherits the command's stdout/stderr and
    // holds them open after the shell exits. Waiting for that writer to
    // close the pipes is what used to hang a call for the writer's whole
    // lifetime.
    let started = Instant::now();
    let result = executor.execute(&call(
        "run_command",
        serde_json::json!({
            "command": "sh",
            "args": ["-c", "sleep 30 & echo started"],
            "timeout_ms": 30_000
        }),
    ));
    assert!(result.success, "{}", result.output);
    assert!(result.output.contains("started"), "{}", result.output);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a backgrounded process holding the output pipes must not be waited on; the call took {}ms",
        started.elapsed().as_millis()
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn run_command_reads_oversized_output_without_stalling() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();
    // Far more output than the cap, so the reader has to keep draining a
    // stream whose bytes are discarded instead of stalling on a full pipe.
    let result = executor.execute(&call(
        "run_command",
        serde_json::json!({
            "command": "sh",
            "args": [
                "-c",
                "i=0; while [ $i -lt 5000 ]; do echo aaaaaaaaaaaaaaaaaaaa; i=$((i+1)); done"
            ],
            "timeout_ms": 30_000
        }),
    ));
    assert!(result.success, "{}", result.output);
    assert!(
        result.output.contains("bytes omitted"),
        "oversized output must stay bounded: {} bytes",
        result.output.len()
    );
    assert!(
        result.output.len() < 2 * DEFAULT_MAX_OUTPUT_BYTES,
        "the result must stay within the output budget: {} bytes",
        result.output.len()
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn run_command_returns_when_a_detached_writer_keeps_the_pipes_open() {
    // A process that detached with `setsid` leaves the command's process
    // group, so killing the group cannot reach it and the pipes stay open.
    // The call must still return, with the output it already collected.
    if std::process::Command::new("setsid")
        .arg("true")
        .stdout(Stdio::null())
        .status()
        .is_err()
    {
        return;
    }
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();
    let started = Instant::now();
    let result = executor.execute(&call(
        "run_command",
        serde_json::json!({
            "command": "sh",
            "args": ["-c", "setsid sleep 5 & echo started"],
            "timeout_ms": 30_000
        }),
    ));
    assert!(result.success, "{}", result.output);
    assert!(result.output.contains("started"), "{}", result.output);
    assert!(
        result.output.contains("output may be incomplete"),
        "{}",
        result.output
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a detached writer must not pin the call; it took {}ms",
        started.elapsed().as_millis()
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn run_command_timeout_returns_partial_output_and_kills_the_group() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();
    let started = Instant::now();
    let result = executor.execute(&call(
        "run_command",
        serde_json::json!({
            "command": "sh",
            "args": [
                "-c",
                "echo before; echo oops 1>&2; sleep 30 & echo $! > child.pid; wait"
            ],
            "timeout_ms": 1_000
        }),
    ));
    assert!(!result.success, "{}", result.output);
    assert!(
        result.output.contains("stdout:\nbefore"),
        "the output produced before the timeout must come back: {}",
        result.output
    );
    assert!(result.output.contains("oops"), "{}", result.output);
    assert!(
        result
            .output
            .contains("command timed out after 1000ms and was killed"),
        "{}",
        result.output
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a timed-out command must return promptly; it took {}ms",
        started.elapsed().as_millis()
    );

    // The grandchild belongs to the command's process group, so the timeout
    // must take it down with the command instead of leaving it behind.
    let pid: i32 = fs::read_to_string(root.join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while process_is_running(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !process_is_running(pid),
        "process {pid} survived the timeout"
    );
    fs::remove_dir_all(root).unwrap();
}

/// Reports whether `pid` still exists, so a test can tell that a timeout
/// really killed a descendant.
#[cfg(unix)]
fn process_is_running(pid: i32) -> bool {
    // Safety: signal 0 only performs the existence and permission check.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    // A permission error still means the process exists.
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[test]
fn tool_definitions_include_context_controls() {
    let definitions = tool_definitions();
    let glob = definitions
        .iter()
        .find(|definition| definition.name == "glob")
        .expect("glob tool definition");
    assert!(glob.input_schema["required"][0] == "pattern");
    let search = definitions
        .iter()
        .find(|definition| definition.name == "search_text")
        .expect("search tool definition");
    assert!(search.input_schema["properties"].get("regex").is_some());
    assert!(
        search.input_schema["properties"]
            .get("max_results")
            .is_some()
    );
}

/// An optional tool argument stays optional in the exported schema: a strict
/// provider that reads `required` must not force a caller to send a value the
/// tool treats as omitted.
#[test]
fn optional_tool_arguments_stay_optional_in_their_schema() {
    let definitions = tool_definitions();
    let definition = |name: &str| {
        definitions
            .iter()
            .find(|definition| definition.name == name)
            .expect("advertised tool")
    };
    assert_eq!(
        definition("github_push_branch").input_schema["required"],
        serde_json::json!(["repository"])
    );
    assert_eq!(
        definition("github_create_issue").input_schema["required"],
        serde_json::json!(["repository", "title"])
    );
    let optional_fields: [(&str, &[&str]); 5] = [
        (
            "github_push_branch",
            &[
                "branch",
                "remote_branch",
                "delete",
                "tag",
                "dry_run",
                "path",
                "lease",
            ],
        ),
        ("github_list_remote_refs", &["path", "branch", "refs"]),
        ("github_fetch", &["path"]),
        ("github_create_issue", &["body", "labels", "type"]),
        (
            "github_update_issue",
            &["title", "body", "state", "labels", "type"],
        ),
    ];
    for (name, optional) in optional_fields {
        let schema = &definition(name).input_schema;
        let required = schema["required"].as_array().expect("a required list");
        for field in optional {
            assert!(
                schema["properties"].get(*field).is_some(),
                "{name} declares {field}"
            );
            assert!(
                !required.iter().any(|required| required == field),
                "{name} does not require {field}"
            );
        }
    }
}

#[test]
fn github_tools_are_advertised_only_when_usable() {
    let root = workspace();
    let names = |executor: &ToolExecutor| {
        executor
            .definitions()
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>()
    };
    let disconnected = ToolExecutor::new(&root).unwrap();
    assert!(
        !names(&disconnected)
            .iter()
            .any(|name| name.starts_with("github_"))
    );

    let read_only = ToolExecutor::new(&root)
        .unwrap()
        .with_github_token(Some("test-token".to_owned()));
    let advertised = names(&read_only);
    for name in [
        "github_list_pull_requests",
        "github_get_pull_request",
        "github_get_branch_checks",
        "github_list_remote_refs",
        "github_fetch",
        "github_create_pull_request",
        "github_list_issues",
        "github_list_issue_types",
        "github_get_issue",
        "github_get_comments",
        "github_create_issue",
        "github_update_issue",
        "github_comment",
        "github_update_pull_request",
        "github_mark_pull_request_ready_for_review",
        "github_convert_pull_request_to_draft",
        "github_add_labels",
        "github_remove_labels",
    ] {
        assert!(
            advertised.iter().any(|candidate| candidate == name),
            "{name}"
        );
    }
    assert!(!advertised.iter().any(|name| name == "github_push_branch"));

    let read_write = read_only.with_github_write_access(true);
    assert!(
        names(&read_write)
            .iter()
            .any(|name| name == "github_push_branch")
    );
    fs::remove_dir_all(root).unwrap();
}

/// A fake decision model that records every request and answers its first
/// option, so the mapping into the contract can be read back.
struct FakeDecisionProvider {
    seen: Mutex<Vec<DecisionRequest>>,
    failure: Option<String>,
}

impl FakeDecisionProvider {
    fn new(failure: Option<&str>) -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
            failure: failure.map(str::to_owned),
        }
    }

    fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

impl DecisionProvider for FakeDecisionProvider {
    fn descriptor(&self) -> loom_model::DecisionDescriptor {
        loom_model::DecisionDescriptor {
            provider: loom_model::ProviderId::new("fixture"),
            model: loom_model::ModelId::new("fixture/decision"),
        }
    }

    fn decide(
        &self,
        request: &DecisionRequest,
        _cancel: &CancellationToken,
    ) -> Result<loom_model::DecisionResponse> {
        self.seen.lock().unwrap().push(request.clone());
        if let Some(failure) = &self.failure {
            return Err(loom_core::LoomError::invalid_request(failure.clone()));
        }
        let answers = request
            .questions
            .iter()
            .map(|question| {
                let choice = question.options[0].label.clone();
                let probabilities = question
                    .options
                    .iter()
                    .map(|option| {
                        let probability = if option.label == choice { 1.0 } else { 0.0 };
                        (option.label.clone(), probability)
                    })
                    .collect();
                (
                    question.id.clone(),
                    loom_model::DecisionAnswer {
                        choice,
                        confidence: 1.0,
                        probabilities,
                    },
                )
            })
            .collect();
        Ok(loom_model::DecisionResponse {
            answers,
            model: "fixture/decision".to_owned(),
            usage: loom_model::TokenUsage {
                input_tokens: 12,
                output_tokens: 3,
                cached_input_tokens: 1,
            },
        })
    }
}

fn decision_arguments() -> serde_json::Value {
    serde_json::json!({
        "state": "the diff touches two test files and the suite passes",
        "questions": [
            {
                "id": "risk",
                "instructions": "Pick the risk level the state supports.",
                "options": [
                    {"label": "low", "when": "only test files changed"},
                    {"label": "high", "when": "runtime code changed"}
                ]
            }
        ]
    })
}

/// A run without a decision model must not see the tool at all: it is
/// absent from the definitions rather than advertised and disabled.
#[test]
fn decide_is_advertised_only_when_a_decision_model_is_available() {
    let root = workspace();
    let names = |executor: &ToolExecutor| {
        executor
            .definitions()
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>()
    };
    let without = ToolExecutor::new(&root).unwrap();
    assert!(!names(&without).iter().any(|name| name == "decide"));

    let with = without.with_decision_provider(Arc::new(FakeDecisionProvider::new(None)));
    assert!(names(&with).iter().any(|name| name == "decide"));
    fs::remove_dir_all(root).unwrap();
}

/// The decision tool reads a model answer and changes nothing, so the
/// default policy runs it without a prompt and it can never approve or
/// execute anything.
#[test]
fn decide_is_a_read_that_needs_no_approval() {
    assert_eq!(ToolKind::Decide.name(), "decide");
    assert_eq!(ToolKind::from_name("decide"), Some(ToolKind::Decide));
    assert_eq!(ToolKind::Decide.action_kind(), ActionKind::Read);
    assert!(!ToolKind::Decide.requires_approval());
    assert_eq!(
        ApprovalPolicy::default().decision(ToolKind::Decide.action_kind()),
        loom_core::PolicyDecision::Allow
    );
}

#[test]
fn decide_advertises_the_closed_questions_it_accepts() {
    let definition = tool_definitions()
        .into_iter()
        .find(|definition| definition.name == "decide")
        .expect("the decide tool is defined");
    let schema = &definition.input_schema;
    assert_eq!(
        schema["required"],
        serde_json::json!(["state", "questions"])
    );
    assert_eq!(schema["additionalProperties"], false);
    let question = &schema["properties"]["questions"];
    assert_eq!(question["type"], "array");
    assert_eq!(question["minItems"], 1);
    assert_eq!(question["maxItems"], 6);
    assert_eq!(
        question["items"]["required"],
        serde_json::json!(["id", "options"])
    );
    assert_eq!(question["items"]["additionalProperties"], false);
    let options = &question["items"]["properties"]["options"];
    assert_eq!(options["minItems"], 2);
    assert_eq!(options["maxItems"], 255);
    assert_eq!(options["items"]["required"], serde_json::json!(["label"]));
    assert_eq!(options["items"]["additionalProperties"], false);
    // A `when` criterion is optional, so an option can carry only a label.
    assert!(options["items"]["properties"].get("when").is_some());
    // The description must state that the answer is advisory, so the model
    // cannot read it as permission, as success, or as a fact.
    assert!(definition.description.contains("advisory only"));
    assert!(
        definition
            .description
            .contains("cannot approve, execute, or write")
    );
    assert!(definition.description.contains("a decision is not a fact"));
}

#[test]
fn decide_maps_the_arguments_into_the_request_and_returns_the_answers() {
    let root = workspace();
    let provider = Arc::new(FakeDecisionProvider::new(None));
    let executor = ToolExecutor::new(&root)
        .unwrap()
        .with_decision_provider(provider.clone());
    let result = executor.execute(&call("decide", decision_arguments()));
    assert!(result.success, "{}", result.output);

    let seen = provider.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let request = &seen[0];
    assert_eq!(
        request.state,
        "the diff touches two test files and the suite passes"
    );
    assert_eq!(request.questions.len(), 1);
    let question = &request.questions[0];
    assert_eq!(question.id, "risk");
    assert_eq!(
        question.instructions.as_deref(),
        Some("Pick the risk level the state supports.")
    );
    assert_eq!(
        question.options,
        vec![
            DecisionOption {
                label: "low".to_owned(),
                when: Some("only test files changed".to_owned()),
            },
            DecisionOption {
                label: "high".to_owned(),
                when: Some("runtime code changed".to_owned()),
            },
        ]
    );
    drop(seen);

    let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(output["answers"]["risk"]["choice"], "low");
    assert_eq!(output["answers"]["risk"]["confidence"], 1.0);
    assert_eq!(output["answers"]["risk"]["probabilities"]["low"], 1.0);
    assert_eq!(output["answers"]["risk"]["probabilities"]["high"], 0.0);
    // The model and the tokens it reported are part of the durable result,
    // so the transcript can still say what the call cost after a reload.
    assert_eq!(output["model"], "fixture/decision");
    assert_eq!(output["usage"]["input_tokens"], 12);
    assert_eq!(output["usage"]["output_tokens"], 3);
    fs::remove_dir_all(root).unwrap();
}

/// The run that pays for a decision call reads the usage from the result
/// itself, so an answered call's result carries it and a failed one does
/// not count.
#[test]
fn an_answered_decision_call_carries_its_usage_for_the_run() {
    let root = workspace();
    let executor = ToolExecutor::new(&root)
        .unwrap()
        .with_decision_provider(Arc::new(FakeDecisionProvider::new(None)));

    let result = executor.execute(&call("decide", decision_arguments()));

    let usage = loom_model::decision_result_usage(&result).expect("an answered call");
    assert_eq!(usage.model, "fixture/decision");
    assert_eq!(usage.usage.input_tokens, 12);
    assert_eq!(usage.usage.output_tokens, 3);
    assert_eq!(usage.usage.cached_input_tokens, 1);

    // A failed call reports no usage, so it must not add a counted call the
    // run would then show as a Jev call it never got an answer from.
    let failing = ToolExecutor::new(&root)
        .unwrap()
        .with_decision_provider(Arc::new(FakeDecisionProvider::new(Some("no answer"))));
    let result = failing.execute(&call("decide", decision_arguments()));
    assert!(!result.success);
    assert!(loom_model::decision_result_usage(&result).is_none());
    fs::remove_dir_all(root).unwrap();
}

/// A malformed request is refused in the caller's own words and never
/// reaches the model.
#[test]
fn decide_refuses_a_malformed_request_before_it_reaches_the_provider() {
    let root = workspace();
    let provider = Arc::new(FakeDecisionProvider::new(None));
    let executor = ToolExecutor::new(&root)
        .unwrap()
        .with_decision_provider(provider.clone());
    for (arguments, expected) in [
        (
            serde_json::json!({
                "state": "a state",
                "questions": [{"id": "risk", "options": [{"label": "only"}]}]
            }),
            "at least 2 options",
        ),
        (
            serde_json::json!({
                "state": "  ",
                "questions": [{
                    "id": "risk",
                    "options": [{"label": "low"}, {"label": "high"}]
                }]
            }),
            "state must not be empty",
        ),
        (
            serde_json::json!({"state": "a state"}),
            "questions must not be empty",
        ),
    ] {
        let result = executor.execute(&call("decide", arguments));
        assert!(!result.success, "{}", result.output);
        assert!(
            result.output.contains("invalid arguments for 'decide'"),
            "{}",
            result.output
        );
        assert!(result.output.contains(expected), "{}", result.output);
    }
    assert_eq!(provider.requests(), 0, "a malformed request is never sent");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_decision_failure_is_a_failed_tool_result() {
    let root = workspace();
    let executor = ToolExecutor::new(&root)
        .unwrap()
        .with_decision_provider(Arc::new(FakeDecisionProvider::new(Some(
            "Jev is unavailable",
        ))));
    let result = executor.execute(&call("decide", decision_arguments()));
    assert!(!result.success);
    assert_eq!(result.output, "Jev is unavailable");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn decide_without_a_provider_fails_instead_of_being_unknown() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();
    let result = executor.execute(&call("decide", decision_arguments()));
    assert!(!result.success);
    assert!(
        result.output.contains("not enabled for this run"),
        "{}",
        result.output
    );
    assert!(!result.output.contains("unknown tool"), "{}", result.output);
    fs::remove_dir_all(root).unwrap();
}

/// The question tool offers the answers a user can pick from, so a client
/// presents them as choices instead of only a free-text prompt.
#[test]
fn ask_user_advertises_the_answers_it_can_offer() {
    let definition = tool_definitions()
        .into_iter()
        .find(|definition| definition.name == "ask_user")
        .expect("the question tool is advertised");
    let properties = &definition.input_schema["properties"];
    assert_eq!(properties["prompt"]["type"], "string");
    let options = &properties["options"];
    assert_eq!(options["type"], "array");
    assert_eq!(options["items"]["type"], "string");
    // One answer is not a choice, and a handful is all a reader can weigh.
    assert_eq!(options["minItems"], 2);
    assert_eq!(options["maxItems"], 6);
    // The question itself stays required; the choices are optional.
    assert_eq!(
        definition.input_schema["required"],
        serde_json::json!(["prompt"])
    );
}

#[test]
fn tool_guidance_tracks_the_advertised_tools() {
    assert!(tool_guidance(&[]).is_none());

    let workspace_only = tool_definitions()
        .into_iter()
        .filter(|definition| definition.name == "list_files")
        .collect::<Vec<_>>();
    let guidance = tool_guidance(&workspace_only).expect("file tool guidance");
    assert!(guidance.contains("Explore the workspace"));
    assert!(!guidance.contains("run_command"));
    assert!(!guidance.contains("approval"));
    // The decide tool is advertised only when the workspace switch is on and
    // a decider key resolves, so a run that cannot call it is not told about
    // it.
    assert!(!guidance.contains("decide"), "{guidance}");

    let with_command = tool_definitions()
        .into_iter()
        .filter(|definition| matches!(definition.name.as_str(), "read_file" | "run_command"))
        .collect::<Vec<_>>();
    let guidance = tool_guidance(&with_command).expect("command guidance");
    assert!(guidance.contains("without a shell"));
    assert!(guidance.contains("approval"));
    assert!(guidance.contains("truncated"));

    // A checkout carries no git credentials, so the fetch tool is what keeps
    // the agent from following `git fetch`/`git push` instructions into an
    // authentication failure on a private repository.
    let with_fetch = tool_definitions()
        .into_iter()
        .filter(|definition| definition.name == "github_fetch")
        .collect::<Vec<_>>();
    let guidance = tool_guidance(&with_fetch).expect("fetch guidance");
    assert!(
        guidance.contains("carries no git credentials"),
        "{guidance}"
    );
    assert!(guidance.contains("github_fetch"), "{guidance}");
    assert!(guidance.contains("github_push_branch"), "{guidance}");
    let without_fetch = tool_definitions()
        .into_iter()
        .filter(|definition| definition.name == "read_file")
        .collect::<Vec<_>>();
    let guidance = tool_guidance(&without_fetch).expect("file guidance");
    assert!(!guidance.contains("git credentials"), "{guidance}");
}

/// The decide tool's own description is deliberately discouraging, so a run
/// that can call it is told when the closed question is worth asking while
/// keeping the advisory-only limit intact.
#[test]
fn decide_guidance_names_when_to_ask_without_weakening_the_limit() {
    let with_decide = tool_definitions()
        .into_iter()
        .filter(|definition| matches!(definition.name.as_str(), "read_file" | "decide"))
        .collect::<Vec<_>>();
    let guidance = tool_guidance(&with_decide).expect("decide guidance");
    assert!(guidance.contains("Call decide when"), "{guidance}");
    // When to call it: a closed choice between concrete options that a
    // calibrated second opinion can settle.
    assert!(guidance.contains("closed choice"), "{guidance}");
    assert!(guidance.contains("fixes or approaches"), "{guidance}");
    assert!(guidance.contains("done-check"), "{guidance}");
    assert!(guidance.contains("classify or triage"), "{guidance}");
    // The advisory-only contract is repeated and never relaxed.
    assert!(
        guidance.contains("advisory only: it never approves, executes, or writes"),
        "{guidance}"
    );
    assert!(
        guidance.contains("must not be used to decide a tool approval"),
        "{guidance}"
    );

    let definition = tool_definitions()
        .into_iter()
        .find(|definition| definition.name == "decide")
        .expect("the decide tool is defined");
    assert!(definition.description.contains("advisory only"));
    assert!(
        definition
            .description
            .contains("cannot approve, execute, or write")
    );
}

#[test]
fn set_github_access_refreshes_an_existing_executor() {
    let root = workspace();
    let mut executor = ToolExecutor::new(&root).unwrap();
    let advertised = |executor: &ToolExecutor| {
        executor
            .definitions()
            .iter()
            .any(|definition| definition.name == "github_push_branch")
    };
    assert!(!advertised(&executor));
    let refused = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name"}),
    ));
    assert!(!refused.success);
    assert!(refused.output.contains("write access is disabled"));

    executor.set_github_access(Some("test-token".to_owned()), true, true);
    assert!(advertised(&executor));
    let refreshed = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name"}),
    ));
    assert!(!refreshed.output.contains("write access is disabled"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_write_tools_are_refused_without_the_grant() {
    let root = workspace();
    let executor = ToolExecutor::new(&root).unwrap();
    for (name, arguments) in [
        (
            "github_push_branch",
            serde_json::json!({"repository": "owner/name"}),
        ),
        (
            "github_create_pull_request",
            serde_json::json!({
                "repository": "owner/name",
                "title": "title",
                "head": "head",
                "base": "base"
            }),
        ),
        (
            "github_create_issue",
            serde_json::json!({"repository": "owner/name", "title": "title"}),
        ),
        (
            "github_update_issue",
            serde_json::json!({"repository": "owner/name", "number": 1, "state": "closed"}),
        ),
        (
            "github_comment",
            serde_json::json!({"repository": "owner/name", "number": 1, "body": "note"}),
        ),
        (
            "github_update_pull_request",
            serde_json::json!({"repository": "owner/name", "number": 1, "body": "note"}),
        ),
        (
            "github_mark_pull_request_ready_for_review",
            serde_json::json!({"repository": "owner/name", "number": 1}),
        ),
        (
            "github_convert_pull_request_to_draft",
            serde_json::json!({"repository": "owner/name", "number": 1}),
        ),
        (
            "github_add_labels",
            serde_json::json!({"repository": "owner/name", "number": 1, "labels": ["bug"]}),
        ),
        (
            "github_remove_labels",
            serde_json::json!({"repository": "owner/name", "number": 1, "labels": ["bug"]}),
        ),
    ] {
        let result = executor.execute(&call(name, arguments));
        assert!(!result.success);
        assert!(result.output.contains("write access is disabled"));
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_push_branch_pushes_the_current_branch() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = std::env::temp_dir().join(format!("loom-push-bare-{}", AgentSessionId::new()));
    run_git(
        &std::env::temp_dir(),
        &["init", "--bare", "-q", bare.to_str().unwrap()],
    );
    run_git(&root, &["remote", "add", "origin", bare.to_str().unwrap()]);

    let workspace = Workspace::open(AgentSessionId::new(), &root).unwrap();
    let executor = ToolExecutor::new_with_workspace(workspace)
        .with_github_token(Some("test-token".to_owned()))
        .with_github_write_access(true);
    let pushed = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name"}),
    ));
    assert!(pushed.success, "{}", pushed.output);
    assert!(pushed.output.contains(&format!("Pushed branch '{branch}'")));
    assert_eq!(
        remote_revision(&bare, &branch),
        revision(&root, "HEAD"),
        "{}",
        pushed.output
    );
    let output = Command::new("git")
        .args(["branch", "--list", &branch])
        .current_dir(&bare)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains(&branch));

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

/// The revision a bare origin holds for the full ref name `refname`, or an
/// empty string when it holds no such ref.
fn remote_ref_revision(bare: &Path, refname: &str) -> String {
    let output = Command::new("git")
        .args(["rev-parse", "--verify", "-q", refname])
        .current_dir(bare)
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn github_push_branch_targets_a_remote_branch_name() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    let previous = remote_revision(&bare, &branch);
    fs::write(root.join("README.md"), "second\n").unwrap();
    run_git(&root, &["add", "--", "README.md"]);
    run_git(&root, &["commit", "-qm", "second"]);
    let landed = revision(&root, "HEAD");

    let executor = github_executor(&root, &MockGitHub::start(Vec::new()));
    let pushed = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "remote_branch": "loom/target"}),
    ));

    assert!(pushed.success, "{}", pushed.output);
    assert!(
        pushed.output.contains("Remote ref: refs/heads/loom/target"),
        "{}",
        pushed.output
    );
    assert!(
        pushed.output.contains(&format!("New revision: {landed}")),
        "{}",
        pushed.output
    );
    assert_eq!(remote_ref_revision(&bare, "refs/heads/loom/target"), landed);
    // The local branch's own remote ref keeps the revision it had.
    assert_eq!(remote_revision(&bare, &branch), previous);

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn github_push_branch_dry_run_reports_without_writing() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    let previous = remote_revision(&bare, &branch);
    fs::write(root.join("README.md"), "second\n").unwrap();
    run_git(&root, &["add", "--", "README.md"]);
    run_git(&root, &["commit", "-qm", "second"]);
    let landed = revision(&root, "HEAD");

    let executor = github_executor(&root, &MockGitHub::start(Vec::new()));
    let pushed = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "dry_run": true}),
    ));

    assert!(pushed.success, "{}", pushed.output);
    assert!(
        pushed.output.contains("Dry run: would push branch"),
        "{}",
        pushed.output
    );
    assert!(
        pushed
            .output
            .contains(&format!("Previous remote revision: {previous}")),
        "{}",
        pushed.output
    );
    assert!(
        pushed.output.contains(&format!("New revision: {landed}")),
        "{}",
        pushed.output
    );
    assert!(
        pushed
            .output
            .contains(&format!("Would land: 1 commits from {previous}..{landed}")),
        "{}",
        pushed.output
    );
    assert!(
        pushed.output.contains("Fast-forward: yes"),
        "{}",
        pushed.output
    );
    assert_eq!(remote_revision(&bare, &branch), previous);

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn github_push_branch_delete_removes_a_remote_ref() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    let previous = remote_revision(&bare, &branch);

    let executor = github_executor(&root, &MockGitHub::start(Vec::new()));
    let dry_run = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "delete": true, "dry_run": true}),
    ));
    assert!(dry_run.success, "{}", dry_run.output);
    assert!(
        dry_run
            .output
            .contains(&format!("Dry run: would delete refs/heads/{branch}")),
        "{}",
        dry_run.output
    );
    assert_eq!(remote_revision(&bare, &branch), previous);

    let deleted = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "delete": true}),
    ));
    assert!(deleted.success, "{}", deleted.output);
    assert!(
        deleted
            .output
            .contains(&format!("Deleted refs/heads/{branch} from")),
        "{}",
        deleted.output
    );
    assert!(
        deleted
            .output
            .contains(&format!("Previous remote revision: {previous}")),
        "{}",
        deleted.output
    );
    assert!(!deleted.output.contains("New revision:"));
    assert!(remote_revision(&bare, &branch).is_empty());

    // A ref the remote no longer advertises cannot be deleted again.
    let absent = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "delete": true}),
    ));
    assert!(!absent.success, "{}", absent.output);
    assert!(
        absent.output.contains("nothing to delete"),
        "{}",
        absent.output
    );

    // A ref named by remote_branch is deleted without a local branch of that
    // name existing.
    let pushed = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "remote_branch": "loom/gone"}),
    ));
    assert!(pushed.success, "{}", pushed.output);
    let deleted = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "delete": true, "remote_branch": "loom/gone"}),
    ));
    assert!(deleted.success, "{}", deleted.output);
    assert!(
        deleted.output.contains("Deleted refs/heads/loom/gone"),
        "{}",
        deleted.output
    );
    assert!(remote_ref_revision(&bare, "refs/heads/loom/gone").is_empty());

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn github_push_branch_pushes_a_tag() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    run_git(&root, &["tag", "v1"]);
    let tag_revision = revision(&root, "refs/tags/v1");

    let executor = github_executor(&root, &MockGitHub::start(Vec::new()));
    let pushed = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "tag": true, "branch": "v1"}),
    ));

    assert!(pushed.success, "{}", pushed.output);
    assert!(
        pushed.output.contains("Pushed tag 'v1' to"),
        "{}",
        pushed.output
    );
    assert!(
        pushed.output.contains("Remote ref: refs/tags/v1"),
        "{}",
        pushed.output
    );
    assert_eq!(remote_ref_revision(&bare, "refs/tags/v1"), tag_revision);

    // A tag the remote does not have is reported by a dry run and not pushed.
    run_git(&root, &["tag", "v2"]);
    let dry_run = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "tag": true, "branch": "v2", "dry_run": true}),
    ));
    assert!(dry_run.success, "{}", dry_run.output);
    assert!(
        dry_run.output.contains("Dry run: would push tag 'v2'"),
        "{}",
        dry_run.output
    );
    assert!(remote_ref_revision(&bare, "refs/tags/v2").is_empty());

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn github_push_branch_refuses_conflicting_arguments() {
    let root = workspace();
    let executor = ToolExecutor::new(&root)
        .unwrap()
        .with_github_token(Some("test-token".to_owned()))
        .with_github_write_access(true);
    for (arguments, expected) in [
        (
            serde_json::json!({"repository": "owner/name", "tag": true, "branch": "v1", "remote_branch": "main"}),
            "tag and remote_branch cannot be combined",
        ),
        (
            serde_json::json!({"repository": "owner/name", "delete": true, "lease": "abc"}),
            "delete and lease cannot be combined",
        ),
        (
            serde_json::json!({"repository": "owner/name", "tag": true, "branch": "v1", "lease": "abc"}),
            "tag and lease cannot be combined",
        ),
        (
            serde_json::json!({"repository": "owner/name", "tag": true}),
            "pushing a tag needs branch",
        ),
        (
            serde_json::json!({"repository": "owner/name", "tag": true, "delete": true}),
            "deleting a tag needs branch",
        ),
        (
            // A tag request whose branch is blank has named no tag to push.
            serde_json::json!({"repository": "owner/name", "tag": true, "branch": "  "}),
            "pushing a tag needs branch",
        ),
    ] {
        let refused = executor.execute(&call("github_push_branch", arguments));
        assert!(!refused.success, "{}", refused.output);
        assert!(refused.output.contains(expected), "{}", refused.output);
    }
    fs::remove_dir_all(root).unwrap();
}

/// A strict provider schema can force a caller to send every property, so an
/// optional string it means to omit arrives blank; a blank optional value is
/// the omitted argument rather than a refusal.
#[test]
fn github_push_branch_treats_blank_optional_arguments_as_omitted() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    run_git(&root, &["tag", "v1"]);
    let tag_revision = revision(&root, "refs/tags/v1");
    let executor = github_executor(&root, &MockGitHub::start(Vec::new()));

    let tagged = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({
            "repository": "owner/name",
            "tag": true,
            "branch": "v1",
            "lease": "",
            "remote_branch": "  "
        }),
    ));
    assert!(tagged.success, "{}", tagged.output);
    assert!(
        tagged.output.contains("Pushed tag 'v1' to"),
        "{}",
        tagged.output
    );
    assert_eq!(remote_ref_revision(&bare, "refs/tags/v1"), tag_revision);

    fs::write(root.join("README.md"), "second\n").unwrap();
    run_git(&root, &["add", "--", "README.md"]);
    run_git(&root, &["commit", "-qm", "second"]);
    let landed = revision(&root, "HEAD");
    // A blank branch falls back to the current branch, a blank lease keeps
    // the push fast-forward-only, and a blank path names the workspace root.
    let pushed = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "branch": " ", "lease": "", "path": ""}),
    ));
    assert!(pushed.success, "{}", pushed.output);
    assert!(
        pushed.output.contains(&format!("Pushed branch '{branch}'")),
        "{}",
        pushed.output
    );
    assert_eq!(remote_revision(&bare, &branch), landed);

    // A blank remote_branch names no distinct remote branch, and a delete may
    // carry a blank lease without being refused as a conflict.
    let deleted = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "delete": true, "remote_branch": "", "lease": ""}),
    ));
    assert!(deleted.success, "{}", deleted.output);
    assert!(
        deleted
            .output
            .contains(&format!("Deleted refs/heads/{branch} from")),
        "{}",
        deleted.output
    );
    assert!(remote_revision(&bare, &branch).is_empty());

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

/// The refs read exists so the lease a force push needs can be read from the
/// remote instead of being guessed from a cached ref.
#[test]
fn github_list_remote_refs_reads_the_head_used_as_a_lease() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    // The rewrite belongs to a topic branch, so the default-branch tip stays
    // in its history and only the topic ref needs rewriting.
    run_git(&root, &["checkout", "-q", "-b", "loom/topic"]);
    fs::write(root.join("topic.txt"), "topic\n").unwrap();
    run_git(&root, &["add", "--", "topic.txt"]);
    run_git(&root, &["commit", "-qm", "topic"]);
    run_git(&root, &["push", "-q", "origin", "loom/topic"]);
    let previous = remote_revision(&bare, "loom/topic");
    // Rewrite the tip, so only a lease can update the remote ref.
    fs::write(root.join("topic.txt"), "rewritten\n").unwrap();
    run_git(&root, &["commit", "-q", "--amend", "-m", "rewritten"]);
    let rewritten = revision(&root, "HEAD");

    let executor = github_executor(&root, &MockGitHub::start(Vec::new()));
    let refused = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name"}),
    ));
    assert!(!refused.success, "{}", refused.output);

    let listed = executor.execute(&call(
        "github_list_remote_refs",
        serde_json::json!({"repository": "owner/name", "branch": "loom/topic"}),
    ));
    assert!(listed.success, "{}", listed.output);
    assert!(
        listed
            .output
            .contains(&format!("refs/heads/loom/topic {previous}")),
        "{}",
        listed.output
    );
    assert!(listed.output.contains("Tracking"), "{}", listed.output);
    assert!(
        listed.output.contains("1 commit ahead"),
        "{}",
        listed.output
    );
    assert!(listed.output.contains("Tags:\nnone"), "{}", listed.output);

    // The revision the read reported is what the force-with-lease push accepts.
    let pushed = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "lease": previous}),
    ));
    assert!(pushed.success, "{}", pushed.output);
    assert_eq!(remote_revision(&bare, "loom/topic"), rewritten);

    // A branch the remote does not advertise is reported as creatable.
    let absent = executor.execute(&call(
        "github_list_remote_refs",
        serde_json::json!({"repository": "owner/name", "branch": "loom/absent"}),
    ));
    assert!(absent.success, "{}", absent.output);
    assert!(
        absent
            .output
            .contains("does not advertise 'refs/heads/loom/absent'"),
        "{}",
        absent.output
    );
    assert!(
        absent.output.contains("a push would create it"),
        "{}",
        absent.output
    );

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

/// A private repository's checkout has no git credentials, so `git fetch`
/// through `run_command` fails there and `origin/*` stays stale for the rest
/// of the session. The explicit tool is how the agent refreshes it.
#[test]
fn github_fetch_refreshes_a_stale_checkout() {
    let root = std::env::temp_dir().join(format!("loom-fetch-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    let checked_out = revision(&root, "HEAD");
    advance_origin(&bare, &branch);
    let moved = remote_revision(&bare, &branch);
    assert_ne!(checked_out, moved);
    // Nothing fetched since the remote moved on, so the remote-tracking ref
    // still names the revision the checkout was cloned at.
    assert_eq!(
        revision(&root, &format!("refs/remotes/origin/{branch}")),
        checked_out
    );

    let executor = github_executor(&root, &MockGitHub::start(Vec::new()));
    let fetched = executor.execute(&call(
        "github_fetch",
        serde_json::json!({"repository": "owner/name"}),
    ));

    assert!(fetched.success, "{}", fetched.output);
    assert_eq!(
        revision(&root, &format!("refs/remotes/origin/{branch}")),
        moved
    );
    assert!(
        fetched
            .output
            .contains("Refreshed refs/remotes/origin/* from 'origin' for owner/name"),
        "{}",
        fetched.output
    );
    assert!(
        fetched
            .output
            .contains(&format!("Default branch: {branch} {moved}")),
        "{}",
        fetched.output
    );
    assert!(
        fetched
            .output
            .contains(&format!("Checked out: {checked_out} on branch {branch}")),
        "{}",
        fetched.output
    );
    assert!(
        fetched
            .output
            .contains(&format!("Against origin/{branch}: 0 ahead and 1 behind")),
        "{}",
        fetched.output
    );
    assert!(
        fetched.output.contains("rebase onto the refreshed base"),
        "{}",
        fetched.output
    );

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

/// The refresh needs the connected account's credentials, so a session
/// without one is refused the same way as the other GitHub tools.
#[test]
fn github_fetch_requires_a_connected_account() {
    let root = std::env::temp_dir().join(format!("loom-fetch-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    let executor = ToolExecutor::new(&root).unwrap();

    let refused = executor.execute(&call(
        "github_fetch",
        serde_json::json!({"repository": "owner/name"}),
    ));
    assert!(!refused.success, "{}", refused.output);
    assert!(
        refused.output.contains(GITHUB_NOT_CONNECTED),
        "{}",
        refused.output
    );

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

/// The server knows the connected account has no repository-scoped
/// credential, which is what a private repository needs, so the failure
/// names that fix instead of leaving the raw VCS error as the only answer.
#[test]
fn github_fetch_names_missing_repository_access() {
    let root = std::env::temp_dir().join(format!("loom-fetch-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    // Without the bare origin the fetch cannot resolve, which fails the call
    // without touching the network.
    fs::remove_dir_all(&bare).unwrap();
    let executor = ToolExecutor::new(&root)
        .unwrap()
        .with_github_token(Some("test-token".to_owned()))
        .with_github_repository_access(false);

    let failed = executor.execute(&call(
        "github_fetch",
        serde_json::json!({"repository": "owner/name"}),
    ));

    assert!(!failed.success, "{}", failed.output);
    // The VCS error and the state the caller is left with are kept.
    assert!(
        failed
            .output
            .contains("could not fetch the 'origin' remote"),
        "{}",
        failed.output
    );
    assert!(
        failed
            .output
            .contains("refs/remotes/origin/* was left unchanged."),
        "{}",
        failed.output
    );
    assert!(
        failed
            .output
            .contains("not authorized for repository access"),
        "{}",
        failed.output
    );
    assert!(
        failed.output.contains("which a private repository needs"),
        "{}",
        failed.output
    );
    assert!(
        failed
            .output
            .contains("authorize repository access in Loom settings and retry"),
        "{}",
        failed.output
    );
    assert!(!failed.output.contains("test-token"), "{}", failed.output);

    fs::remove_dir_all(root).unwrap();
}

/// An authorized account leaves the generic sentence in place: the failure
/// must not claim a cause the server did not observe.
#[test]
fn github_fetch_does_not_name_repository_access_when_authorized() {
    let root = std::env::temp_dir().join(format!("loom-fetch-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    fs::remove_dir_all(&bare).unwrap();
    let executor = ToolExecutor::new(&root)
        .unwrap()
        .with_github_token(Some("test-token".to_owned()))
        .with_github_repository_access(true);

    let failed = executor.execute(&call(
        "github_fetch",
        serde_json::json!({"repository": "owner/name"}),
    ));

    assert!(!failed.success, "{}", failed.output);
    assert!(
        failed
            .output
            .contains("refs/remotes/origin/* was left unchanged."),
        "{}",
        failed.output
    );
    assert!(
        !failed
            .output
            .contains("not authorized for repository access"),
        "{}",
        failed.output
    );
    assert!(
        !failed
            .output
            .contains("authorize repository access in Loom settings"),
        "{}",
        failed.output
    );
    assert!(
        failed.output.contains(
            "A private repository needs a connected account with access to it, and the checkout itself carries no git credentials."
        ),
        "{}",
        failed.output
    );
    assert!(!failed.output.contains("test-token"), "{}", failed.output);

    fs::remove_dir_all(root).unwrap();
}

/// A caller that only wants one ref namespace does not have to read every
/// head and tag, and a short name is refused instead of listed as empty.
#[test]
fn github_list_remote_refs_filters_by_ref_prefix() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    run_git(&root, &["tag", "v1"]);
    run_git(&root, &["push", "-q", "origin", "v1"]);
    let executor = github_executor(&root, &MockGitHub::start(Vec::new()));

    let unfiltered = executor.execute(&call(
        "github_list_remote_refs",
        serde_json::json!({"repository": "owner/name", "branch": branch, "path": ""}),
    ));
    assert!(unfiltered.success, "{}", unfiltered.output);
    assert!(
        unfiltered.output.contains("refs/tags/v1"),
        "{}",
        unfiltered.output
    );

    let heads = executor.execute(&call(
        "github_list_remote_refs",
        serde_json::json!({"repository": "owner/name", "branch": branch, "refs": " refs/heads/ "}),
    ));
    assert!(heads.success, "{}", heads.output);
    assert!(
        heads.output.contains(&format!("refs/heads/{branch} ")),
        "{}",
        heads.output
    );
    assert!(!heads.output.contains("refs/tags/v1"), "{}", heads.output);
    assert!(heads.output.contains("Tags:\nnone"), "{}", heads.output);
    // The tracking line stays, even though it describes a ref the filter
    // would have hidden had it been read from the filtered advertisement.
    assert!(heads.output.contains("Tracking"), "{}", heads.output);

    // A strict schema can force a blank prefix on a caller that wants every
    // ref, so a blank refs lists every head and tag instead of being refused.
    let blank = executor.execute(&call(
        "github_list_remote_refs",
        serde_json::json!({"repository": "owner/name", "branch": branch, "refs": "  ", "path": " "}),
    ));
    assert!(blank.success, "{}", blank.output);
    assert!(
        blank.output.contains(&format!("refs/heads/{branch} ")),
        "{}",
        blank.output
    );
    assert!(blank.output.contains("refs/tags/v1"), "{}", blank.output);

    // A short name matches no advertised ref, so it stays refused.
    for invalid in ["heads", "refs"] {
        let refused = executor.execute(&call(
            "github_list_remote_refs",
            serde_json::json!({"repository": "owner/name", "refs": invalid}),
        ));
        assert!(!refused.success, "{invalid}: {}", refused.output);
        assert!(
            refused.output.contains("refs/heads/"),
            "{invalid}: {}",
            refused.output
        );
    }

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

/// A caller must be able to confirm what reached the remote without fetching,
/// so every push states the ref, the revision it replaced, the revision it
/// left behind, and the range it landed.
#[test]
fn github_push_branch_reports_the_revisions_it_landed() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    let previous = remote_revision(&bare, &branch);
    fs::write(root.join("README.md"), "second\n").unwrap();
    run_git(&root, &["add", "--", "README.md"]);
    run_git(&root, &["commit", "-qm", "second"]);
    let landed = revision(&root, "HEAD");

    let executor = github_executor(&root, &MockGitHub::start(Vec::new()));
    let pushed = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name"}),
    ));

    assert!(pushed.success, "{}", pushed.output);
    assert!(pushed.output.contains(&format!("Pushed branch '{branch}'")));
    assert!(
        pushed
            .output
            .contains(&format!("Remote ref: refs/heads/{branch}")),
        "{}",
        pushed.output
    );
    assert!(
        pushed
            .output
            .contains(&format!("Previous remote revision: {previous}")),
        "{}",
        pushed.output
    );
    assert!(
        pushed.output.contains(&format!("New revision: {landed}")),
        "{}",
        pushed.output
    );
    assert!(
        pushed
            .output
            .contains(&format!("Landed: 1 commits from {previous}..{landed}")),
        "{}",
        pushed.output
    );
    assert!(
        pushed.output.contains("Base freshness:"),
        "{}",
        pushed.output
    );

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

/// A branch whose own history was linearised cannot be updated without
/// rewriting the remote ref, so the lease is what makes the rewrite safe:
/// with it the ref is rewritten and reported, without it the push stays
/// refused.
#[test]
fn github_push_branch_force_with_lease_rewrites_the_remote_ref() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    // The rewrite belongs to a topic branch, so the default-branch tip stays
    // in its history: the base is current, and only the topic ref is rewritten.
    run_git(&root, &["checkout", "-q", "-b", "loom/topic"]);
    fs::write(root.join("topic.txt"), "topic\n").unwrap();
    run_git(&root, &["add", "--", "topic.txt"]);
    run_git(&root, &["commit", "-qm", "topic"]);
    run_git(&root, &["push", "-q", "origin", "loom/topic"]);
    let previous = remote_revision(&bare, "loom/topic");
    // Rewrite the tip, so the update no longer descends from the revision the
    // remote holds.
    fs::write(root.join("topic.txt"), "rewritten\n").unwrap();
    run_git(&root, &["commit", "-q", "--amend", "-m", "rewritten"]);
    let rewritten = revision(&root, "HEAD");
    assert_ne!(previous, rewritten);

    let mock = MockGitHub::start(Vec::new());
    let executor = github_executor(&root, &mock);
    let refused = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name"}),
    ));
    assert!(!refused.success, "{}", refused.output);
    assert_eq!(remote_revision(&bare, "loom/topic"), previous);

    // A leased dry run reports the rewrite it would perform and the fact that
    // the update is not a fast-forward.
    let dry_run = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "lease": previous, "dry_run": true}),
    ));
    assert!(dry_run.success, "{}", dry_run.output);
    assert!(
        dry_run.output.contains("Dry run: would force-push branch"),
        "{}",
        dry_run.output
    );
    assert!(dry_run.output.contains("still held"), "{}", dry_run.output);
    assert!(
        dry_run.output.contains("would refuse it without a lease"),
        "{}",
        dry_run.output
    );
    assert_eq!(remote_revision(&bare, "loom/topic"), previous);

    let pushed = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "lease": previous}),
    ));
    assert!(pushed.success, "{}", pushed.output);
    assert!(
        pushed
            .output
            .contains("Force-pushed branch 'loom/topic' to "),
        "{}",
        pushed.output
    );
    assert!(
        pushed.output.contains(&format!(
            "with force-with-lease: the remote refs/heads/loom/topic still held {previous}"
        )),
        "{}",
        pushed.output
    );
    assert!(
        pushed
            .output
            .contains(&format!("Previous remote revision: {previous}")),
        "{}",
        pushed.output
    );
    assert!(
        pushed
            .output
            .contains(&format!("New revision: {rewritten}")),
        "{}",
        pushed.output
    );
    assert!(
        pushed
            .output
            .contains(&format!("Landed: 1 commits from {previous}..{rewritten}")),
        "{}",
        pushed.output
    );
    assert!(
        pushed.output.contains("Base freshness:"),
        "{}",
        pushed.output
    );
    assert_eq!(remote_revision(&bare, "loom/topic"), rewritten);
    // The push reads and writes the remote itself: it needs no GitHub REST
    // call, because the credentials come from the connection.
    assert!(mock.requests().is_empty());

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn github_push_branch_force_with_lease_is_refused_without_a_matching_lease() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    // The rewrite belongs to a topic branch, so the default-branch tip stays
    // in its history and the base is current: only the lease is left to
    // decide the push.
    run_git(&root, &["checkout", "-q", "-b", "loom/topic"]);
    fs::write(root.join("topic.txt"), "topic\n").unwrap();
    run_git(&root, &["add", "--", "topic.txt"]);
    run_git(&root, &["commit", "-qm", "topic"]);
    run_git(&root, &["push", "-q", "origin", "loom/topic"]);
    let previous = remote_revision(&bare, "loom/topic");
    fs::write(root.join("topic.txt"), "rewritten\n").unwrap();
    run_git(&root, &["commit", "-q", "--amend", "-m", "rewritten"]);
    let rewritten = revision(&root, "HEAD");

    let executor = github_executor(&root, &MockGitHub::start(Vec::new()));
    // The lease names the local tip, while the remote still holds the revision
    // that tip replaced, so the refusal names both revisions.
    let refused = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "lease": rewritten}),
    ));
    assert!(!refused.success, "{}", refused.output);
    assert!(
        refused
            .output
            .contains(&format!("is at {previous}, not at the lease {rewritten}")),
        "{}",
        refused.output
    );
    assert_eq!(remote_revision(&bare, "loom/topic"), previous);

    // A lease cannot create a ref the remote does not advertise.
    run_git(&root, &["checkout", "-q", "-b", "loom/new"]);
    let absent = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "branch": "loom/new", "lease": rewritten}),
    ));
    assert!(!absent.success, "{}", absent.output);
    assert!(
        absent.output.contains("does not exist, so the lease"),
        "{}",
        absent.output
    );
    assert!(remote_revision(&bare, "loom/new").is_empty());
    // A blank lease names no revision, so it is the omitted lease: the push
    // stays fast-forward-only instead of becoming a rewrite.
    let unleased = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "lease": "  "}),
    ));
    assert!(unleased.success, "{}", unleased.output);
    assert!(
        !unleased.output.contains("force-with-lease"),
        "{}",
        unleased.output
    );
    assert_eq!(remote_revision(&bare, "loom/new"), rewritten);

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

/// The force request has to be visible to a session before it is used: the
/// description and the argument help say that the rewrite is destructive and
/// that the lease is what makes it safe.
#[test]
fn github_push_branch_advertises_the_lease_it_checks() {
    let definition = tool_definitions()
        .into_iter()
        .find(|definition| definition.name == "github_push_branch")
        .unwrap();
    assert!(
        definition
            .description
            .contains("rewrites published history")
    );
    assert!(definition.description.contains("force-with-lease"));
    let lease = &definition.input_schema["properties"]["lease"];
    assert_eq!(lease["type"], "string");
    let help = lease["description"].as_str().unwrap();
    assert!(help.contains("force-with-lease"));
    assert!(help.contains("published history"));
    assert_eq!(
        definition.input_schema["additionalProperties"],
        serde_json::json!(false)
    );
}

#[test]
fn github_push_branch_checks_the_origin_repository() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    init_git_repository(&root);
    run_git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/owner/name.git",
        ],
    );
    let executor = ToolExecutor::new(&root)
        .unwrap()
        .with_github_token(Some("test-token".to_owned()))
        .with_github_write_access(true);
    let mismatched = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "other/name"}),
    ));
    assert!(!mismatched.success);
    assert!(mismatched.output.contains("points at owner/name"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_push_branch_requires_a_github_origin_and_connection() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    init_git_repository(&root);
    run_git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "https://gitlab.com/owner/name.git",
        ],
    );

    let workspace = Workspace::open(AgentSessionId::new(), &root).unwrap();
    let executor = ToolExecutor::new_with_workspace(workspace)
        .with_github_token(Some("test-token".to_owned()))
        .with_github_write_access(true);
    let not_github = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name"}),
    ));
    assert!(!not_github.success);
    assert!(not_github.output.contains("not a GitHub repository URL"));

    let disconnected = ToolExecutor::new(&root)
        .unwrap()
        .with_github_write_access(true);
    let not_connected = disconnected.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name"}),
    ));
    assert!(!not_connected.success);
    assert!(not_connected.output.contains("not connected"));
    fs::remove_dir_all(root).unwrap();
}

/// Points the checkout's `origin` at a fresh bare repository that already
/// holds the checkout's branch, and records that branch as the remote's
/// default branch the way a clone would.
fn origin_remote(root: &Path, branch: &str) -> PathBuf {
    let bare = workspace().join("origin.git");
    run_git(root, &["init", "--bare", "-q", bare.to_str().unwrap()]);
    run_git(root, &["remote", "add", "origin", bare.to_str().unwrap()]);
    run_git(root, &["push", "-q", "origin", branch]);
    run_git(
        &bare,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
    bare
}

/// The revision `revision` resolves to in the checkout at `root`.
fn revision(root: &Path, revision: &str) -> String {
    let output = Command::new("git")
        .args(["rev-parse", revision])
        .current_dir(root)
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// The revision a bare origin holds for `branch`, or an empty string when it
/// holds no such ref.
fn remote_revision(bare: &Path, branch: &str) -> String {
    let output = Command::new("git")
        .args([
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/heads/{branch}"),
        ])
        .current_dir(bare)
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Adds one commit to `branch` on the bare origin through a second clone,
/// so a checkout that does not fetch falls behind by exactly one commit.
fn advance_origin(bare: &Path, branch: &str) {
    let parent = bare.parent().unwrap();
    let work = parent.join("upstream");
    run_git(
        parent,
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    run_git(&work, &["config", "user.email", "loom@example.test"]);
    run_git(&work, &["config", "user.name", "Loom Test"]);
    fs::write(work.join("upstream.txt"), "upstream change\n").unwrap();
    run_git(&work, &["add", "--", "upstream.txt"]);
    run_git(&work, &["commit", "-qm", "upstream change"]);
    run_git(&work, &["push", "-q", "origin", branch]);
    fs::remove_dir_all(work).unwrap();
}

#[test]
fn github_push_branch_reports_the_base_drift_in_its_result() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    // The remote moves on after the checkout was cloned, while the pushed
    // branch is new to the remote, so the push still fast-forwards.
    advance_origin(&bare, &branch);
    run_git(&root, &["checkout", "-q", "-b", "loom/pushed"]);

    let workspace = Workspace::open(AgentSessionId::new(), &root).unwrap();
    let executor = ToolExecutor::new_with_workspace(workspace)
        .with_github_token(Some("test-token".to_owned()))
        .with_github_write_access(true);
    let pushed = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name"}),
    ));

    assert!(pushed.success, "{}", pushed.output);
    assert!(
        pushed.output.contains("Base freshness:"),
        "{}",
        pushed.output
    );
    assert!(
        pushed
            .output
            .contains(&format!("origin/{branch} is 1 commit ahead at")),
        "{}",
        pushed.output
    );

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

/// A force-with-lease rewrite replaces the remote ref, so a base that is
/// behind the default branch would publish a branch without the commits the
/// remote gained after the checkout was created. The drift is measured before
/// the push, and a known drift refuses the rewrite while the remote is still
/// untouched, instead of reporting the staleness after the branch was
/// already rewritten.
#[test]
fn github_push_branch_refuses_a_lease_push_from_a_stale_base() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    // The remote moves on after the checkout was cloned, and the local tip is
    // then rewritten, so only a force-with-lease push could update the remote.
    advance_origin(&bare, &branch);
    let stale = remote_revision(&bare, &branch);
    fs::write(root.join("README.md"), "rewritten\n").unwrap();
    run_git(&root, &["commit", "-q", "--amend", "-m", "rewritten"]);
    let rewritten = revision(&root, "HEAD");
    assert_ne!(stale, rewritten);

    let executor = github_executor(&root, &MockGitHub::start(Vec::new()));
    let refused = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "lease": stale}),
    ));

    assert!(!refused.success, "{}", refused.output);
    assert!(
        refused
            .output
            .contains(&format!("rewrite of branch '{branch}'")),
        "{}",
        refused.output
    );
    assert!(
        refused
            .output
            .contains(&format!("diverged from origin/{branch} at")),
        "{}",
        refused.output
    );
    assert!(
        refused.output.contains("force push was refused"),
        "{}",
        refused.output
    );
    assert!(
        refused.output.contains("github_fetch"),
        "{}",
        refused.output
    );
    assert!(refused.output.contains("rebase"), "{}", refused.output);
    // The refusal was decided before the push was sent, so the remote still
    // holds the revision the lease named.
    assert_eq!(remote_revision(&bare, &branch), stale);

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

/// A lease push from a base that is current with its default branch is
/// allowed: the drift is known and nothing is behind, so the lease is the
/// only check the rewrite needs. The note still describes the base the push
/// was made from, not the state the push left behind.
#[test]
fn github_push_branch_allows_a_lease_push_from_an_up_to_date_base() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    let previous = remote_revision(&bare, &branch);
    fs::write(root.join("README.md"), "second\n").unwrap();
    run_git(&root, &["add", "--", "README.md"]);
    run_git(&root, &["commit", "-qm", "second"]);
    let landed = revision(&root, "HEAD");

    let executor = github_executor(&root, &MockGitHub::start(Vec::new()));
    let pushed = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name", "lease": previous}),
    ));

    assert!(pushed.success, "{}", pushed.output);
    assert!(
        pushed.output.contains("Base freshness:"),
        "{}",
        pushed.output
    );
    assert!(
        pushed
            .output
            .contains(&format!("origin/{branch} is 1 commit behind the base at")),
        "{}",
        pushed.output
    );
    assert_eq!(remote_revision(&bare, &branch), landed);

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn github_push_branch_reports_an_unknown_base_when_the_refresh_fails() {
    let root = std::env::temp_dir().join(format!("loom-push-{}", AgentSessionId::new()));
    init_git_repository(&root);
    // The pushed branch is new to the remote, so the push succeeds, while
    // the remote's recorded default branch is left absent by the fetch, so
    // only the advisory refresh fails.
    run_git(&root, &["checkout", "-q", "-b", "loom/topic"]);
    let bare = workspace().join("origin.git");
    run_git(&root, &["init", "--bare", "-q", bare.to_str().unwrap()]);
    run_git(
        &bare,
        &["symbolic-ref", "HEAD", "refs/heads/absent-default"],
    );
    run_git(&root, &["remote", "add", "origin", bare.to_str().unwrap()]);

    let workspace = Workspace::open(AgentSessionId::new(), &root).unwrap();
    let executor = ToolExecutor::new_with_workspace(workspace)
        .with_github_token(Some("test-token".to_owned()))
        .with_github_write_access(true);
    let pushed = executor.execute(&call(
        "github_push_branch",
        serde_json::json!({"repository": "owner/name"}),
    ));

    assert!(pushed.success, "{}", pushed.output);
    assert!(
        pushed.output.contains("Pushed branch 'loom/topic'"),
        "{}",
        pushed.output
    );
    assert!(
        pushed.output.contains(
            "could not be refreshed, so the base's drift from its default branch is unknown"
        ),
        "{}",
        pushed.output
    );

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn github_create_pull_request_reports_the_checkout_base_drift() {
    let root = std::env::temp_dir().join(format!("loom-pull-{}", AgentSessionId::new()));
    let branch = init_git_repository(&root);
    let bare = origin_remote(&root, &branch);
    advance_origin(&bare, &branch);

    let mock = MockGitHub::start(vec![MockResponse::json(serde_json::json!({
        "number": 12,
        "html_url": "https://github.com/owner/name/pull/12"
    }))]);
    let executor = github_executor(&root, &mock);
    let created = executor.execute(&call(
        "github_create_pull_request",
        serde_json::json!({
            "repository": "owner/name",
            "title": "Stale base",
            "head": "loom/stale",
            "base": "main"
        }),
    ));

    assert!(created.success, "{}", created.output);
    assert!(
        created.output.contains("\"number\":12"),
        "{}",
        created.output
    );
    assert!(
        created
            .output
            .contains(&format!("origin/{branch} is 1 commit ahead at")),
        "{}",
        created.output
    );

    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(bare).unwrap();
}

#[test]
fn github_create_pull_request_succeeds_when_the_base_refresh_cannot_reach_the_remote() {
    let root = std::env::temp_dir().join(format!("loom-pull-{}", AgentSessionId::new()));
    init_git_repository(&root);
    run_git(
        &root,
        &["remote", "add", "origin", "/nonexistent/loom-origin"],
    );

    let mock = MockGitHub::start(vec![MockResponse::json(serde_json::json!({
        "number": 13,
        "html_url": "https://github.com/owner/name/pull/13"
    }))]);
    let executor = github_executor(&root, &mock);
    let created = executor.execute(&call(
        "github_create_pull_request",
        serde_json::json!({
            "repository": "owner/name",
            "title": "Unknown base",
            "head": "loom/unknown",
            "base": "main"
        }),
    ));

    assert!(created.success, "{}", created.output);
    assert!(
        created.output.contains("\"number\":13"),
        "{}",
        created.output
    );
    assert!(
        created.output.contains(
            "could not be refreshed, so the base's drift from its default branch is unknown"
        ),
        "{}",
        created.output
    );

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_create_pull_request_omits_the_base_note_outside_a_checkout() {
    // A workspace root that is not a Git checkout has no base to report, so
    // the pull request still succeeds without a freshness note.
    let root = workspace();
    let mock = MockGitHub::start(vec![MockResponse::json(serde_json::json!({
        "number": 14,
        "html_url": "https://github.com/owner/name/pull/14"
    }))]);
    let executor = github_executor(&root, &mock);
    let created = executor.execute(&call(
        "github_create_pull_request",
        serde_json::json!({
            "repository": "owner/name",
            "title": "No checkout",
            "head": "loom/missing",
            "base": "main"
        }),
    ));

    assert!(created.success, "{}", created.output);
    assert!(
        !created.output.contains("Base freshness:"),
        "{}",
        created.output
    );

    fs::remove_dir_all(root).unwrap();
}

struct MockResponse {
    status: u16,
    body: String,
}

impl MockResponse {
    fn json(body: serde_json::Value) -> Self {
        Self {
            status: 200,
            body: body.to_string(),
        }
    }

    fn body(status: u16, body: &str) -> Self {
        Self {
            status,
            body: body.to_owned(),
        }
    }

    fn status(status: u16) -> Self {
        Self {
            status,
            body: String::new(),
        }
    }
}

/// A tiny blocking HTTP server for GitHub API tests. It answers each request
/// in order from a scripted queue and records the raw request so tests can
/// assert on the method, path, and JSON body.
struct MockGitHub {
    base: String,
    requests: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl MockGitHub {
    fn start(responses: Vec<MockResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let responses = Arc::new(Mutex::new(VecDeque::from(responses)));
        // The listener lives until the test process ends; the harness kills
        // the blocked accept loop at exit.
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let request = read_http_request(&mut stream);
                recorded.lock().unwrap().push(request);
                let response = responses
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or(MockResponse::body(200, "{}"));
                write_http_response(&mut stream, &response);
            }
        });
        Self {
            base: format!("http://{address}"),
            requests,
        }
    }

    fn requests(&self) -> Vec<(String, String, String)> {
        self.requests.lock().unwrap().clone()
    }
}

fn read_http_request(stream: &mut std::net::TcpStream) -> (String, String, String) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    let mut header_end = None;
    while header_end.is_none() {
        let read = stream.read(&mut chunk).unwrap_or(0);
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        header_end = buffer
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .map(|index| index + 4);
    }
    let header_end = header_end.unwrap_or(buffer.len());
    let headers = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = headers.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts.next().unwrap_or_default().to_owned();
    let path = request_parts.next().unwrap_or_default().to_owned();
    let content_length = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buffer.get(header_end..).unwrap_or_default().to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut chunk).unwrap_or(0);
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    (method, path, String::from_utf8_lossy(&body).to_string())
}

fn write_http_response(stream: &mut std::net::TcpStream, response: &MockResponse) {
    let reason = match response.status {
        201 => "Created",
        204 => "No Content",
        404 => "Not Found",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.status,
        response.body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(response.body.as_bytes()).unwrap();
    stream.flush().unwrap();
}

fn github_executor(root: &Path, mock: &MockGitHub) -> ToolExecutor {
    let mut executor = ToolExecutor::new(root)
        .unwrap()
        .with_github_token(Some("test-token".to_owned()))
        .with_github_write_access(true);
    executor.github_api_base = mock.base.clone();
    executor
}

#[test]
fn github_list_issues_filters_pull_requests_and_labels() {
    let root = workspace();
    let mock = MockGitHub::start(vec![MockResponse::json(serde_json::json!([
        {"number": 3, "title": "Real issue", "state": "closed"},
        {"number": 4, "title": "A PR", "state": "closed", "pull_request": {"url": "x"}}
    ]))]);
    let executor = github_executor(&root, &mock);
    let result = executor.execute(&call(
        "github_list_issues",
        serde_json::json!({"repository": "owner/name", "state": "closed", "labels": ["bug"]}),
    ));
    assert!(result.success, "{}", result.output);
    let issues: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(issues.as_array().unwrap().len(), 1);
    assert_eq!(issues[0]["number"], 3);
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "GET");
    assert_eq!(
        requests[0].1,
        "/repos/owner/name/issues?state=closed&per_page=100&labels=bug"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_create_issue_posts_title_body_and_labels() {
    let root = workspace();
    let mock = MockGitHub::start(vec![MockResponse::body(
        201,
        r#"{"number": 7, "html_url": "https://github.com/owner/name/issues/7", "state": "open"}"#,
    )]);
    let executor = github_executor(&root, &mock);
    let result = executor.execute(&call(
        "github_create_issue",
        serde_json::json!({
            "repository": "owner/name",
            "title": "Gap",
            "body": "Details",
            "labels": ["bug"]
        }),
    ));
    assert!(result.success, "{}", result.output);
    let created: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(created["number"], 7);
    let requests = mock.requests();
    assert_eq!(requests[0].0, "POST");
    assert_eq!(requests[0].1, "/repos/owner/name/issues");
    let body: serde_json::Value = serde_json::from_str(&requests[0].2).unwrap();
    assert_eq!(body["title"], "Gap");
    assert_eq!(body["body"], "Details");
    assert_eq!(body["labels"], serde_json::json!(["bug"]));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_update_issue_uses_one_patch_and_validates_fields() {
    let root = workspace();
    let mock = MockGitHub::start(vec![MockResponse::json(
        serde_json::json!({"number": 5, "state": "closed"}),
    )]);
    let executor = github_executor(&root, &mock);
    let result = executor.execute(&call(
        "github_update_issue",
        serde_json::json!({
            "repository": "owner/name",
            "number": 5,
            "title": "Corrected",
            "body": "Reworked",
            "state": "closed",
            "labels": ["fixed"]
        }),
    ));
    assert!(result.success, "{}", result.output);
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "PATCH");
    assert_eq!(requests[0].1, "/repos/owner/name/issues/5");
    let body: serde_json::Value = serde_json::from_str(&requests[0].2).unwrap();
    assert_eq!(body["title"], "Corrected");
    assert_eq!(body["body"], "Reworked");
    assert_eq!(body["state"], "closed");
    assert_eq!(body["labels"], serde_json::json!(["fixed"]));

    let empty = executor.execute(&call(
        "github_update_issue",
        serde_json::json!({"repository": "owner/name", "number": 5}),
    ));
    assert!(!empty.success);
    assert!(empty.output.contains("at least one"));
    let bad_state = executor.execute(&call(
        "github_update_issue",
        serde_json::json!({"repository": "owner/name", "number": 5, "state": "all"}),
    ));
    assert!(!bad_state.success);
    assert!(bad_state.output.contains("open or closed"));
    assert_eq!(mock.requests().len(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_update_issue_sends_and_reports_the_issue_type() {
    let root = workspace();
    let mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!({
            "number": 5,
            "state": "open",
            "type": {"id": 1, "name": "Bug"}
        })),
        MockResponse::json(serde_json::json!({"number": 5, "state": "closed"})),
    ]);
    let executor = github_executor(&root, &mock);
    let typed = executor.execute(&call(
        "github_update_issue",
        serde_json::json!({"repository": "owner/name", "number": 5, "type": " Bug "}),
    ));
    assert!(typed.success, "{}", typed.output);
    // A response that carries the type as an object still reports the name,
    // so the caller can confirm what is set without reading the issue.
    let updated: serde_json::Value = serde_json::from_str(&typed.output).unwrap();
    assert_eq!(updated["state"], "open");
    assert_eq!(updated["type"], "Bug");

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = serde_json::from_str(&requests[0].2).unwrap();
    assert_eq!(body["type"], "Bug");

    // An absent type omits the key rather than sending a null, and a
    // response without a type reports none instead of inventing one.
    let plain = executor.execute(&call(
        "github_update_issue",
        serde_json::json!({"repository": "owner/name", "number": 5, "state": "closed"}),
    ));
    assert!(plain.success, "{}", plain.output);
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    let body: serde_json::Value = serde_json::from_str(&requests[1].2).unwrap();
    assert!(body.get("type").is_none(), "{body}");
    let plain_result: serde_json::Value = serde_json::from_str(&plain.output).unwrap();
    assert!(plain_result.get("type").is_none(), "{plain_result}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_create_issue_sends_and_reports_the_issue_type() {
    let root = workspace();
    let mock = MockGitHub::start(vec![MockResponse::body(
        201,
        r#"{"number": 7, "html_url": "https://github.com/owner/name/issues/7", "type": "Bug"}"#,
    )]);
    let executor = github_executor(&root, &mock);
    let created = executor.execute(&call(
        "github_create_issue",
        serde_json::json!({
            "repository": "owner/name",
            "title": "Gap",
            "type": "Bug"
        }),
    ));
    assert!(created.success, "{}", created.output);
    let result: serde_json::Value = serde_json::from_str(&created.output).unwrap();
    assert_eq!(result["number"], 7);
    assert_eq!(result["type"], "Bug");
    let requests = mock.requests();
    assert_eq!(requests[0].0, "POST");
    assert_eq!(requests[0].1, "/repos/owner/name/issues");
    let body: serde_json::Value = serde_json::from_str(&requests[0].2).unwrap();
    assert_eq!(body["title"], "Gap");
    assert_eq!(body["type"], "Bug");
    fs::remove_dir_all(root).unwrap();
}

/// A strict provider schema can force a caller to send `type`, `body`, and
/// `state` on every call, so a blank one is the field it meant to omit: the
/// request leaves it out instead of being refused.
#[test]
fn github_optional_issue_fields_are_omitted_when_blank() {
    let root = workspace();
    let mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!({"number": 5, "state": "open"})),
        MockResponse::body(201, r#"{"number": 7}"#),
        MockResponse::body(201, r#"{"number": 8}"#),
    ]);
    let executor = github_executor(&root, &mock);

    let updated = executor.execute(&call(
        "github_update_issue",
        serde_json::json!({
            "repository": "owner/name",
            "number": 5,
            "title": "Corrected",
            "body": "  ",
            "state": "",
            "type": "  "
        }),
    ));
    assert!(updated.success, "{}", updated.output);

    let created = executor.execute(&call(
        "github_create_issue",
        serde_json::json!({"repository": "owner/name", "title": "Gap", "body": " ", "type": ""}),
    ));
    assert!(created.success, "{}", created.output);

    // A required title stays required: a blank one is not an omitted one.
    let blank_title = executor.execute(&call(
        "github_create_issue",
        serde_json::json!({"repository": "owner/name", "title": "  "}),
    ));
    assert!(!blank_title.success, "{}", blank_title.output);
    assert!(
        blank_title.output.contains("title must not be empty"),
        "{}",
        blank_title.output
    );
    let blank_repository = executor.execute(&call(
        "github_create_issue",
        serde_json::json!({"repository": "  ", "title": "Gap"}),
    ));
    assert!(!blank_repository.success, "{}", blank_repository.output);
    assert!(
        blank_repository.output.contains("owner/name format"),
        "{}",
        blank_repository.output
    );

    // A non-blank body is not an identifier: blank still means omitted, but
    // its own indentation and trailing blank lines reach the API unchanged.
    let verbatim = "\n    code();\n\n";
    let kept = executor.execute(&call(
        "github_create_issue",
        serde_json::json!({"repository": "owner/name", "title": "Gap", "body": verbatim}),
    ));
    assert!(kept.success, "{}", kept.output);

    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    let patched: serde_json::Value = serde_json::from_str(&requests[0].2).unwrap();
    assert_eq!(patched["title"], "Corrected");
    assert!(patched.get("body").is_none(), "{patched}");
    assert!(patched.get("state").is_none(), "{patched}");
    assert!(patched.get("type").is_none(), "{patched}");
    let posted: serde_json::Value = serde_json::from_str(&requests[1].2).unwrap();
    assert_eq!(posted["title"], "Gap");
    assert!(posted.get("body").is_none(), "{posted}");
    assert!(posted.get("type").is_none(), "{posted}");
    let sent: serde_json::Value = serde_json::from_str(&requests[2].2).unwrap();
    assert_eq!(sent["body"], "\n    code();\n\n");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_issue_type_write_reports_the_api_rejection() {
    let root = workspace();
    let rejected = r#"{"message":"Issue type 'Nope' is not a valid type","status":"422"}"#;
    let mock = MockGitHub::start(vec![
        MockResponse::body(422, rejected),
        MockResponse::body(422, rejected),
        MockResponse::body(500, r#"{"message":"Server Error"}"#),
    ]);
    let executor = github_executor(&root, &mock);
    for (name, arguments) in [
        (
            "github_update_issue",
            serde_json::json!({"repository": "owner/name", "number": 5, "type": "Nope"}),
        ),
        (
            "github_create_issue",
            serde_json::json!({"repository": "owner/name", "title": "Gap", "type": "Nope"}),
        ),
    ] {
        let result = executor.execute(&call(name, arguments));
        assert!(!result.success);
        // The API's own words reach the caller, so an unknown name is not
        // reported as a failed request, and the hint says where valid names
        // are listed.
        assert!(
            result
                .output
                .contains("Issue type 'Nope' is not a valid type"),
            "{}",
            result.output
        );
        assert!(result.output.contains("HTTP 422"), "{}", result.output);
        assert!(
            result.output.contains("github_list_issue_types"),
            "{}",
            result.output
        );
    }
    let requests = mock.requests();
    let body: serde_json::Value = serde_json::from_str(&requests[0].2).unwrap();
    assert_eq!(body["type"], "Nope");
    let body: serde_json::Value = serde_json::from_str(&requests[1].2).unwrap();
    assert_eq!(body["type"], "Nope");

    // A failure that is not tied to the type keeps the API's error alone.
    let other = executor.execute(&call(
        "github_update_issue",
        serde_json::json!({"repository": "owner/name", "number": 5, "state": "closed"}),
    ));
    assert!(!other.success);
    assert!(other.output.contains("HTTP 500"), "{}", other.output);
    assert!(!other.output.contains("Hint:"), "{}", other.output);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_list_issue_types_requires_an_owner() {
    let root = workspace();
    let result = github_executor(&root, &MockGitHub::start(Vec::new()))
        .execute(&call("github_list_issue_types", serde_json::json!({})));
    assert!(!result.success);
    assert!(
        result
            .output
            .contains("invalid arguments for 'github_list_issue_types'"),
        "{}",
        result.output
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_list_issue_types_maps_the_response_and_bounds_it() {
    let root = workspace();
    let many = (0..GITHUB_PAGE_SIZE + 5)
        .map(|index| {
            serde_json::json!({
                "id": index + 1,
                "node_id": format!("IT_{index}"),
                "name": format!("Type{index}"),
                "description": "dropped",
                "color": "red",
                "is_enabled": true
            })
        })
        .collect::<Vec<_>>();
    let mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::Value::Array(many)),
        MockResponse::json(serde_json::json!([
            {"id": 3, "name": "Task", "description": "dropped"},
            {"id": 4, "name": "Feature"}
        ])),
    ]);
    let executor = github_executor(&root, &mock);
    let result = executor.execute(&call(
        "github_list_issue_types",
        serde_json::json!({"owner": " owner "}),
    ));

    assert!(result.success, "{}", result.output);
    let types: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    let entries = types.as_array().unwrap();
    assert_eq!(entries.len(), GITHUB_PAGE_SIZE);
    assert_eq!(entries[0]["id"], 1);
    assert_eq!(entries[0]["name"], "Type0");
    // Only the id and the name a caller needs stay in the bounded result.
    assert_eq!(entries[0].as_object().unwrap().len(), 2);

    // A list within the page size comes back whole, with the fields a
    // caller does not need dropped.
    let short = executor.execute(&call(
        "github_list_issue_types",
        serde_json::json!({"owner": "owner"}),
    ));
    assert!(short.success, "{}", short.output);
    let types: serde_json::Value = serde_json::from_str(&short.output).unwrap();
    let entries = types.as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1]["name"], "Feature");
    assert_eq!(entries[1].as_object().unwrap().len(), 2);

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(request.0, "GET");
        assert_eq!(request.1, "/orgs/owner/issue-types?per_page=100");
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_list_issue_types_validates_the_owner_and_reports_api_errors() {
    let root = workspace();
    let mock = MockGitHub::start(vec![MockResponse::body(404, r#"{"message":"Not Found"}"#)]);
    let executor = github_executor(&root, &mock);
    let missing = executor.execute(&call(
        "github_list_issue_types",
        serde_json::json!({"owner": "owner"}),
    ));
    assert!(!missing.success);
    assert!(missing.output.contains("HTTP 404"), "{}", missing.output);
    // An invented route must stay distinguishable from a missing resource.
    assert!(
        missing
            .output
            .contains("for GET /orgs/owner/issue-types?per_page=100"),
        "{}",
        missing.output
    );

    let blank = executor.execute(&call(
        "github_list_issue_types",
        serde_json::json!({"owner": "  "}),
    ));
    assert!(!blank.success);
    assert!(
        blank.output.contains("owner must not be empty"),
        "{}",
        blank.output
    );
    let malformed = executor.execute(&call(
        "github_list_issue_types",
        serde_json::json!({"owner": "owner/name"}),
    ));
    assert!(!malformed.success);
    assert!(
        malformed
            .output
            .contains("owner must be a GitHub organization login"),
        "{}",
        malformed.output
    );
    // Neither locally rejected call reaches the network.
    assert_eq!(mock.requests().len(), 1);

    let disconnected = ToolExecutor::new(&root).unwrap().execute(&call(
        "github_list_issue_types",
        serde_json::json!({"owner": "owner"}),
    ));
    assert!(!disconnected.success);
    assert!(
        disconnected.output.contains("GitHub is not connected"),
        "{}",
        disconnected.output
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_comment_and_get_comments_share_the_issue_endpoint() {
    let root = workspace();
    let mock = MockGitHub::start(vec![
        MockResponse::body(201, r#"{"id": 1, "body": "ack"}"#),
        MockResponse::json(serde_json::json!([{"id": 1, "body": "ack"}])),
    ]);
    let executor = github_executor(&root, &mock);
    let posted = executor.execute(&call(
        "github_comment",
        serde_json::json!({"repository": "owner/name", "number": 9, "body": "ack"}),
    ));
    assert!(posted.success, "{}", posted.output);
    let read = executor.execute(&call(
        "github_get_comments",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(read.success, "{}", read.output);
    let requests = mock.requests();
    assert_eq!(requests[0].0, "POST");
    assert_eq!(requests[0].1, "/repos/owner/name/issues/9/comments");
    assert_eq!(requests[1].0, "GET");
    assert_eq!(
        requests[1].1,
        "/repos/owner/name/issues/9/comments?per_page=100"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_get_issue_folds_in_comments() {
    let root = workspace();
    let mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!({"number": 2, "title": "Issue"})),
        MockResponse::json(serde_json::json!([{"id": 11, "body": "feedback"}])),
    ]);
    let executor = github_executor(&root, &mock);
    let result = executor.execute(&call(
        "github_get_issue",
        serde_json::json!({"repository": "owner/name", "number": 2}),
    ));
    assert!(result.success, "{}", result.output);
    let value: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(value["issue"]["number"], 2);
    assert_eq!(value["comments"][0]["body"], "feedback");
    fs::remove_dir_all(root).unwrap();
}

/// A pull request node as returned by the draft-state look-up.
fn draft_state_node(draft: bool) -> serde_json::Value {
    serde_json::json!({
        "id": "PR_node_9",
        "isDraft": draft,
        "url": "https://github.com/owner/name/pull/9"
    })
}

/// A draft-state look-up response for the mock GraphQL endpoint.
fn draft_state_lookup(draft: bool) -> MockResponse {
    MockResponse::json(serde_json::json!({
        "data": {"repository": {"pullRequest": draft_state_node(draft)}}
    }))
}

/// A draft-state mutation response keyed by the mutation field name.
fn draft_state_mutation(operation: &str, draft: bool) -> MockResponse {
    let mut data = serde_json::Map::new();
    data.insert(
        operation.to_owned(),
        serde_json::json!({"pullRequest": draft_state_node(draft)}),
    );
    MockResponse::json(serde_json::json!({"data": serde_json::Value::Object(data)}))
}

#[test]
fn github_update_pull_request_and_mark_ready() {
    let root = workspace();
    let mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!({"number": 9, "body": "new"})),
        draft_state_lookup(true),
        draft_state_mutation("markPullRequestReadyForReview", false),
    ]);
    let executor = github_executor(&root, &mock);
    let updated = executor.execute(&call(
        "github_update_pull_request",
        serde_json::json!({
            "repository": "owner/name",
            "number": 9,
            "title": "Better",
            "body": "Design",
            "base": "main",
            "state": "open"
        }),
    ));
    assert!(updated.success, "{}", updated.output);
    let ready = executor.execute(&call(
        "github_mark_pull_request_ready_for_review",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(ready.success, "{}", ready.output);
    let result: serde_json::Value = serde_json::from_str(&ready.output).unwrap();
    assert_eq!(result["repository"], "owner/name");
    assert_eq!(result["number"], 9);
    assert_eq!(result["draft"], false);
    assert_eq!(result["changed"], true);
    assert_eq!(result["url"], "https://github.com/owner/name/pull/9");
    assert_eq!(
        result["message"],
        "Pull request owner/name#9 was marked ready for review."
    );

    let requests = mock.requests();
    assert_eq!(requests[0].0, "PATCH");
    assert_eq!(requests[0].1, "/repos/owner/name/pulls/9");
    let body: serde_json::Value = serde_json::from_str(&requests[0].2).unwrap();
    assert_eq!(body["title"], "Better");
    assert_eq!(body["body"], "Design");
    assert_eq!(body["base"], "main");
    assert_eq!(body["state"], "open");

    // Draft state is GraphQL-only: the look-up and the mutation are both
    // POST /graphql, and the invented REST route is never called.
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].0, "POST");
    assert_eq!(requests[1].1, "/graphql");
    let lookup: serde_json::Value = serde_json::from_str(&requests[1].2).unwrap();
    let query = lookup["query"].as_str().unwrap();
    assert!(query.contains("PullRequestDraftState"), "{query}");
    assert!(query.contains("pullRequest(number: $number)"), "{query}");
    assert_eq!(lookup["variables"]["owner"], "owner");
    assert_eq!(lookup["variables"]["name"], "name");
    assert_eq!(lookup["variables"]["number"], 9);
    assert_eq!(requests[2].0, "POST");
    assert_eq!(requests[2].1, "/graphql");
    let mutation: serde_json::Value = serde_json::from_str(&requests[2].2).unwrap();
    let query = mutation["query"].as_str().unwrap();
    assert!(query.contains("markPullRequestReadyForReview"), "{query}");
    assert_eq!(mutation["variables"]["pullRequestId"], "PR_node_9");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_convert_pull_request_to_draft_uses_the_graphql_mutation() {
    let root = workspace();
    let mock = MockGitHub::start(vec![
        draft_state_lookup(false),
        draft_state_mutation("convertPullRequestToDraft", true),
    ]);
    let executor = github_executor(&root, &mock);
    let result = executor.execute(&call(
        "github_convert_pull_request_to_draft",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(result.success, "{}", result.output);
    let value: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(value["repository"], "owner/name");
    assert_eq!(value["number"], 9);
    assert_eq!(value["draft"], true);
    assert_eq!(value["changed"], true);
    assert_eq!(value["url"], "https://github.com/owner/name/pull/9");
    assert_eq!(
        value["message"],
        "Pull request owner/name#9 was converted to a draft."
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].0, "POST");
    assert_eq!(requests[0].1, "/graphql");
    assert_eq!(requests[1].0, "POST");
    assert_eq!(requests[1].1, "/graphql");
    let lookup: serde_json::Value = serde_json::from_str(&requests[0].2).unwrap();
    assert_eq!(lookup["variables"]["number"], 9);
    let mutation: serde_json::Value = serde_json::from_str(&requests[1].2).unwrap();
    let query = mutation["query"].as_str().unwrap();
    assert!(query.contains("convertPullRequestToDraft"), "{query}");
    assert_eq!(mutation["variables"]["pullRequestId"], "PR_node_9");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_draft_state_tools_skip_the_mutation_when_already_settled() {
    let root = workspace();

    let ready_mock = MockGitHub::start(vec![draft_state_lookup(false)]);
    let ready_executor = github_executor(&root, &ready_mock);
    let already_ready = ready_executor.execute(&call(
        "github_mark_pull_request_ready_for_review",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(already_ready.success, "{}", already_ready.output);
    let value: serde_json::Value = serde_json::from_str(&already_ready.output).unwrap();
    assert_eq!(value["draft"], false);
    assert_eq!(value["changed"], false);
    assert_eq!(
        value["message"],
        "Pull request owner/name#9 is already ready for review."
    );
    let requests = ready_mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].1, "/graphql");

    let draft_mock = MockGitHub::start(vec![draft_state_lookup(true)]);
    let draft_executor = github_executor(&root, &draft_mock);
    let already_draft = draft_executor.execute(&call(
        "github_convert_pull_request_to_draft",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(already_draft.success, "{}", already_draft.output);
    let value: serde_json::Value = serde_json::from_str(&already_draft.output).unwrap();
    assert_eq!(value["draft"], true);
    assert_eq!(value["changed"], false);
    assert_eq!(
        value["message"],
        "Pull request owner/name#9 is already a draft."
    );
    assert_eq!(draft_mock.requests().len(), 1);

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_draft_state_tools_report_graphql_errors() {
    let root = workspace();
    let mock = MockGitHub::start(vec![
        draft_state_lookup(true),
        MockResponse::json(serde_json::json!({
            "data": serde_json::Value::Null,
            "errors": [{"message": "Resource not accessible by integration"}]
        })),
    ]);
    let executor = github_executor(&root, &mock);
    let result = executor.execute(&call(
        "github_mark_pull_request_ready_for_review",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(!result.success);
    assert!(
        result.output.contains(
            "GitHub GraphQL markPullRequestReadyForReview failed: Resource not accessible by integration"
        ),
        "{}",
        result.output
    );
    assert_eq!(mock.requests().len(), 2);

    let lookup_mock = MockGitHub::start(vec![MockResponse::json(serde_json::json!({
        "data": serde_json::Value::Null,
        "errors": [{"message": "Something is broken"}]
    }))]);
    let lookup_executor = github_executor(&root, &lookup_mock);
    let failed = lookup_executor.execute(&call(
        "github_convert_pull_request_to_draft",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(!failed.success);
    assert!(
        failed
            .output
            .contains("GitHub GraphQL PullRequestDraftState failed: Something is broken"),
        "{}",
        failed.output
    );
    assert_eq!(lookup_mock.requests().len(), 1);

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_draft_state_tools_report_graphql_transport_and_http_errors() {
    let root = workspace();
    let mock = MockGitHub::start(vec![MockResponse::body(404, r#"{"message":"Not Found"}"#)]);
    let executor = github_executor(&root, &mock);
    let http_error = executor.execute(&call(
        "github_mark_pull_request_ready_for_review",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(!http_error.success);
    assert!(
        http_error
            .output
            .contains("GitHub GraphQL PullRequestDraftState returned HTTP 404"),
        "{}",
        http_error.output
    );

    let empty_mock = MockGitHub::start(vec![MockResponse::status(200)]);
    let empty_executor = github_executor(&root, &empty_mock);
    let empty = empty_executor.execute(&call(
        "github_convert_pull_request_to_draft",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(!empty.success);
    assert!(
        empty
            .output
            .contains("GitHub GraphQL PullRequestDraftState returned an invalid response"),
        "{}",
        empty.output
    );

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_draft_state_tools_report_missing_repository_and_pull_request() {
    let root = workspace();
    let mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!({"data": {"repository": null}})),
        MockResponse::json(serde_json::json!({"data": {"repository": {"pullRequest": null}}})),
        MockResponse::json(serde_json::json!({
            "data": {"repository": {"pullRequest": {"isDraft": true}}}
        })),
        MockResponse::json(serde_json::json!({
            "data": {"repository": {"pullRequest": {"id": "PR_node_9"}}}
        })),
    ]);
    let executor = github_executor(&root, &mock);

    let missing_repository = executor.execute(&call(
        "github_mark_pull_request_ready_for_review",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(!missing_repository.success);
    assert!(
        missing_repository
            .output
            .contains("GitHub repository owner/name was not found"),
        "{}",
        missing_repository.output
    );

    let missing_pull_request = executor.execute(&call(
        "github_mark_pull_request_ready_for_review",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(!missing_pull_request.success);
    assert!(
        missing_pull_request
            .output
            .contains("pull request owner/name#9 was not found"),
        "{}",
        missing_pull_request.output
    );

    let missing_id = executor.execute(&call(
        "github_mark_pull_request_ready_for_review",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(!missing_id.success);
    assert!(
        missing_id.output.contains("did not include its node id"),
        "{}",
        missing_id.output
    );

    let missing_draft_state = executor.execute(&call(
        "github_convert_pull_request_to_draft",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(!missing_draft_state.success);
    assert!(
        missing_draft_state
            .output
            .contains("did not include its draft state"),
        "{}",
        missing_draft_state.output
    );

    let invalid_repository = executor.execute(&call(
        "github_convert_pull_request_to_draft",
        serde_json::json!({"repository": "owner", "number": 9}),
    ));
    assert!(!invalid_repository.success);
    assert!(
        invalid_repository.output.contains("owner/name format"),
        "{}",
        invalid_repository.output
    );
    assert_eq!(mock.requests().len(), 4);

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_get_pull_request_includes_comments_and_status() {
    let root = workspace();
    let mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!({"number": 9, "head": {"sha": "abc123"}})),
        MockResponse::json(serde_json::json!({"check_runs": []})),
        MockResponse::json(serde_json::json!({"state": "success"})),
        MockResponse::json(serde_json::json!([{"id": 1, "body": "conversation"}])),
        MockResponse::json(serde_json::json!([{"id": 2, "body": "inline"}])),
    ]);
    let executor = github_executor(&root, &mock);
    let result = executor.execute(&call(
        "github_get_pull_request",
        serde_json::json!({"repository": "owner/name", "number": 9}),
    ));
    assert!(result.success, "{}", result.output);
    let value: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(value["comments"][0]["body"], "conversation");
    assert_eq!(value["review_comments"][0]["body"], "inline");
    assert_eq!(value["check_runs"], serde_json::json!({"check_runs": []}));
    fs::remove_dir_all(root).unwrap();
}

/// A revision that exists but has nothing reported yet must read as "none",
/// not "pending": a session waiting on a push must not mistake "nothing
/// started" for "still running".
#[test]
fn github_get_branch_checks_reports_no_run_started() {
    let root = workspace();
    let mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!({"sha": "abc123"})),
        MockResponse::json(serde_json::json!({"total_count": 0})),
        MockResponse::json(serde_json::json!({"state": "pending"})),
    ]);
    let executor = github_executor(&root, &mock);
    let result = executor.execute(&call(
        "github_get_branch_checks",
        serde_json::json!({"repository": "owner/name", "revision": " heads/loom/feature "}),
    ));
    assert!(result.success, "{}", result.output);
    let value: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(value["repository"], "owner/name");
    assert_eq!(value["revision"], "heads/loom/feature");
    assert_eq!(value["sha"], "abc123");
    assert_eq!(value["state"], "none");
    assert!(value["message"].as_str().unwrap().contains("yet"));
    assert_eq!(value["entries"], serde_json::json!([]));
    assert_eq!(value["truncated"], false);
    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    // A multi-segment revision stays a literal path; encoding its slashes
    // would make GitHub reject the ref.
    assert_eq!(
        requests[0].1,
        "/repos/owner/name/commits/heads/loom/feature"
    );
    assert_eq!(
        requests[1].1,
        "/repos/owner/name/commits/abc123/check-runs?per_page=100"
    );
    assert_eq!(
        requests[2].1,
        "/repos/owner/name/commits/abc123/status?per_page=100"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_get_branch_checks_reports_running_checks() {
    let root = workspace();
    let mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!({"sha": "def456"})),
        MockResponse::json(serde_json::json!({
            "total_count": 2,
            "check_runs": [
                {
                    "name": "fmt",
                    "status": "queued",
                    "conclusion": null,
                    "html_url": "https://github.com/owner/name/runs/1",
                    "details_url": "https://github.com/owner/name/actions/runs/1/job/2"
                },
                {
                    "name": "rust",
                    "status": "in_progress",
                    "conclusion": null,
                    "html_url": "https://github.com/owner/name/runs/2"
                }
            ]
        })),
        MockResponse::json(serde_json::json!({
            "state": "pending",
            "statuses": [
                {
                    "context": "ci/release",
                    "state": "pending",
                    "target_url": "https://ci.example/1"
                }
            ]
        })),
    ]);
    let executor = github_executor(&root, &mock);
    let result = executor.execute(&call(
        "github_get_branch_checks",
        serde_json::json!({"repository": "owner/name", "revision": "loom/feature"}),
    ));
    assert!(result.success, "{}", result.output);
    let value: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(value["state"], "pending");
    assert_eq!(value["entries"].as_array().unwrap().len(), 3);
    assert_eq!(value["entries"][0]["kind"], "check_run");
    assert_eq!(value["entries"][0]["name"], "fmt");
    assert_eq!(value["entries"][0]["status"], "queued");
    assert_eq!(value["entries"][0]["conclusion"], serde_json::Value::Null);
    assert_eq!(
        value["entries"][0]["url"],
        "https://github.com/owner/name/runs/1"
    );
    assert_eq!(value["entries"][1]["name"], "rust");
    assert_eq!(value["entries"][2]["kind"], "status");
    assert_eq!(value["entries"][2]["name"], "ci/release");
    assert_eq!(value["entries"][2]["status"], "in_progress");
    assert_eq!(value["entries"][2]["url"], "https://ci.example/1");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_get_branch_checks_reports_failed_and_passed_runs() {
    let root = workspace();
    let failed_mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!({"sha": "aaa111"})),
        MockResponse::json(serde_json::json!({
            "check_runs": [
                {
                    "name": "msrv",
                    "status": "completed",
                    "conclusion": "failure",
                    "details_url": "https://github.com/owner/name/actions/runs/3/job/7"
                },
                {"name": "docs", "status": "completed", "conclusion": "skipped"}
            ]
        })),
        MockResponse::json(serde_json::json!({
            "state": "success",
            "statuses": [
                {
                    "context": "ci/deploy",
                    "state": "success",
                    "target_url": "https://ci.example/2"
                }
            ]
        })),
    ]);
    let executor = github_executor(&root, &failed_mock);
    let failed = executor.execute(&call(
        "github_get_branch_checks",
        serde_json::json!({"repository": "owner/name", "revision": "main"}),
    ));
    assert!(failed.success, "{}", failed.output);
    let value: serde_json::Value = serde_json::from_str(&failed.output).unwrap();
    assert_eq!(value["state"], "failure");
    assert!(value["message"].as_str().unwrap().contains("did not pass"));
    // A check run without `html_url` falls back to its `details_url`.
    assert_eq!(
        value["entries"][0]["url"],
        "https://github.com/owner/name/actions/runs/3/job/7"
    );
    assert_eq!(value["entries"][1]["conclusion"], "skipped");
    assert_eq!(value["entries"][2]["conclusion"], "success");

    let passed_mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!({"sha": "bbb222"})),
        MockResponse::json(serde_json::json!({
            "check_runs": [
                {
                    "name": "fmt",
                    "status": "completed",
                    "conclusion": "success",
                    "html_url": "https://github.com/owner/name/runs/4"
                }
            ]
        })),
        MockResponse::json(serde_json::json!({"statuses": []})),
    ]);
    let passed_executor = github_executor(&root, &passed_mock);
    let passed = passed_executor.execute(&call(
        "github_get_branch_checks",
        serde_json::json!({"repository": "owner/name", "revision": "bbb222"}),
    ));
    assert!(passed.success, "{}", passed.output);
    let value: serde_json::Value = serde_json::from_str(&passed.output).unwrap();
    assert_eq!(value["state"], "success");
    assert!(value["message"].as_str().unwrap().contains("passed"));
    assert_eq!(value["entries"].as_array().unwrap().len(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_get_branch_checks_reports_transport_and_http_errors() {
    let root = workspace();
    // An empty revision never reaches the network.
    let no_revision = ToolExecutor::new(&root)
        .unwrap()
        .with_github_token(Some("test-token".to_owned()));
    let empty = no_revision.execute(&call(
        "github_get_branch_checks",
        serde_json::json!({"repository": "owner/name", "revision": "   "}),
    ));
    assert!(!empty.success);
    assert!(empty.output.contains("revision must not be empty"));

    // An unknown ref fails with the request that failed.
    let missing_mock = MockGitHub::start(vec![MockResponse::body(
        404,
        r#"{"message":"No commit found for the ref gone"}"#,
    )]);
    let missing_executor = github_executor(&root, &missing_mock);
    let missing = missing_executor.execute(&call(
        "github_get_branch_checks",
        serde_json::json!({"repository": "owner/name", "revision": "gone"}),
    ));
    assert!(!missing.success);
    assert!(missing.output.contains("HTTP 404"), "{}", missing.output);
    assert!(
        missing
            .output
            .contains("for GET /repos/owner/name/commits/gone"),
        "{}",
        missing.output
    );
    assert_eq!(missing_mock.requests().len(), 1);

    // A malformed commit response is reported instead of being read as "no
    // checks".
    let malformed_mock = MockGitHub::start(vec![MockResponse::json(serde_json::json!({}))]);
    let malformed = github_executor(&root, &malformed_mock).execute(&call(
        "github_get_branch_checks",
        serde_json::json!({"repository": "owner/name", "revision": "main"}),
    ));
    assert!(!malformed.success);
    assert!(
        malformed.output.contains("did not include its sha"),
        "{}",
        malformed.output
    );

    // A failure after the revision resolves names the endpoint that
    // failed, for both sources.
    let checks_mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!({"sha": "ddd444"})),
        MockResponse::status(500),
    ]);
    let checks_failed = github_executor(&root, &checks_mock).execute(&call(
        "github_get_branch_checks",
        serde_json::json!({"repository": "owner/name", "revision": "main"}),
    ));
    assert!(!checks_failed.success);
    assert!(
        checks_failed
            .output
            .contains("HTTP 500 for GET /repos/owner/name/commits/ddd444/check-runs?per_page=100"),
        "{}",
        checks_failed.output
    );

    let status_mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!({"sha": "eee555"})),
        MockResponse::json(serde_json::json!({"check_runs": []})),
        MockResponse::status(500),
    ]);
    let status_failed = github_executor(&root, &status_mock).execute(&call(
        "github_get_branch_checks",
        serde_json::json!({"repository": "owner/name", "revision": "main"}),
    ));
    assert!(!status_failed.success);
    assert!(
        status_failed
            .output
            .contains("HTTP 500 for GET /repos/owner/name/commits/eee555/status?per_page=100"),
        "{}",
        status_failed.output
    );

    // A closed port fails the transport; the message names the request and
    // never carries the token.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let mut unreachable = ToolExecutor::new(&root)
        .unwrap()
        .with_github_token(Some("test-token".to_owned()));
    unreachable.github_api_base = format!("http://{address}");
    let transport = unreachable.execute(&call(
        "github_get_branch_checks",
        serde_json::json!({"repository": "owner/name", "revision": "main"}),
    ));
    assert!(!transport.success);
    assert!(
        transport
            .output
            .contains("GitHub request failed for GET /repos/owner/name/commits/main"),
        "{}",
        transport.output
    );
    assert!(
        !transport.output.contains("test-token"),
        "{}",
        transport.output
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_get_branch_checks_bounds_the_entry_list() {
    let root = workspace();
    let many = (0..GITHUB_PAGE_SIZE + 5)
        .map(|index| {
            serde_json::json!({
                "name": format!("job{index}"),
                "status": "completed",
                "conclusion": "success"
            })
        })
        .collect::<Vec<_>>();
    let mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!({"sha": "ccc333"})),
        MockResponse::json(serde_json::json!({"check_runs": many})),
        MockResponse::json(serde_json::json!({"statuses": []})),
    ]);
    let result = github_executor(&root, &mock).execute(&call(
        "github_get_branch_checks",
        serde_json::json!({"repository": "owner/name", "revision": "ccc333"}),
    ));
    assert!(result.success, "{}", result.output);
    let value: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    assert_eq!(value["state"], "success");
    assert_eq!(value["entries"].as_array().unwrap().len(), GITHUB_PAGE_SIZE);
    assert_eq!(value["truncated"], true);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_label_tools_add_and_remove() {
    let root = workspace();
    let mock = MockGitHub::start(vec![
        MockResponse::json(serde_json::json!([{"name": "bug"}])),
        MockResponse::status(204),
        MockResponse::status(204),
    ]);
    let executor = github_executor(&root, &mock);
    let added = executor.execute(&call(
        "github_add_labels",
        serde_json::json!({"repository": "owner/name", "number": 3, "labels": ["bug"]}),
    ));
    assert!(added.success, "{}", added.output);
    let removed = executor.execute(&call(
        "github_remove_labels",
        serde_json::json!({
            "repository": "owner/name",
            "number": 3,
            "labels": ["needs triage", "area/ui"]
        }),
    ));
    assert!(removed.success, "{}", removed.output);
    let requests = mock.requests();
    assert_eq!(requests[0].0, "POST");
    assert_eq!(requests[0].1, "/repos/owner/name/issues/3/labels");
    assert_eq!(requests[1].0, "DELETE");
    assert_eq!(
        requests[1].1,
        "/repos/owner/name/issues/3/labels/needs%20triage"
    );
    assert_eq!(requests[2].0, "DELETE");
    assert_eq!(requests[2].1, "/repos/owner/name/issues/3/labels/area%2Fui");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn github_api_reports_http_errors() {
    let root = workspace();
    let mock = MockGitHub::start(vec![MockResponse::body(404, r#"{"message":"Not Found"}"#)]);
    let executor = github_executor(&root, &mock);
    let result = executor.execute(&call(
        "github_get_issue",
        serde_json::json!({"repository": "owner/name", "number": 404}),
    ));
    assert!(!result.success);
    assert!(result.output.contains("HTTP 404"), "{}", result.output);
    // An invented or missing route must be distinguishable from a missing
    // resource, so the error names the request that failed.
    assert!(
        result
            .output
            .contains("for GET /repos/owner/name/issues/404"),
        "{}",
        result.output
    );
    fs::remove_dir_all(root).unwrap();
}

/// The executor default is the shipped policy: every `run_command` call is a
/// command, even one the allowlist would recognise, so nothing widens
/// without the operator handing in an enabled policy.
#[test]
fn the_executor_default_keeps_a_reading_command_a_command() {
    let root = workspace();
    let executor =
        ToolExecutor::new_with_workspace(Workspace::open(AgentSessionId::new(), &root).unwrap());
    let status = call(
        "run_command",
        serde_json::json!({"command": "git", "args": ["status", "--short"]}),
    );
    assert_eq!(executor.action_kind(&status), Some(ActionKind::Command));
    let evaluation = executor
        .policy_evaluation(&status, &ApprovalPolicy::default())
        .expect("run_command is classified");
    assert_eq!(evaluation.action, ActionKind::Command);
    assert_eq!(
        evaluation.decision,
        loom_core::PolicyDecision::RequireApproval
    );
    fs::remove_dir_all(root).unwrap();
}

/// With the explicit opt-in the same call is evaluated under the read
/// dimension, which the default policy allows, while a call the allowlist
/// does not recognise keeps prompting.
#[test]
fn an_opted_in_executor_moves_only_allowlisted_commands_to_reads() {
    let root = workspace();
    let executor =
        ToolExecutor::new_with_workspace(Workspace::open(AgentSessionId::new(), &root).unwrap())
            .with_read_only_commands(ReadOnlyCommandPolicy::enabled());
    let reads = [
        serde_json::json!({"command": "git", "args": ["log", "--oneline", "-n", "3"]}),
        serde_json::json!({"command": "git", "args": ["diff", "--stat"]}),
        serde_json::json!({"command": "rg", "args": ["-n", "pattern", "crates"]}),
        serde_json::json!({"command": "cat", "args": ["Cargo.toml"]}),
    ];
    for arguments in reads {
        let read = call("run_command", arguments.clone());
        assert_eq!(
            executor.action_kind(&read),
            Some(ActionKind::Read),
            "{arguments} reads"
        );
        let evaluation = executor
            .policy_evaluation(&read, &ApprovalPolicy::default())
            .expect("run_command is classified");
        assert_eq!(evaluation.decision, loom_core::PolicyDecision::Allow);
    }

    let commands = [
        serde_json::json!({"command": "cargo", "args": ["test"]}),
        serde_json::json!({"command": "git", "args": ["push"]}),
        serde_json::json!({"command": "git", "args": ["diff", "--output=patch.diff"]}),
        serde_json::json!({"command": "sh", "args": ["-c", "git log"]}),
        serde_json::json!({"command": "cat", "args": ["/etc/passwd"]}),
        // A malformed call is never a read, so it cannot slip past approval
        // and only fail at execution.
        serde_json::json!({"command": "git", "args": ["log", 1]}),
        serde_json::json!({"command": 1, "args": ["log"]}),
    ];
    for arguments in commands {
        let command = call("run_command", arguments.clone());
        assert_eq!(
            executor.action_kind(&command),
            Some(ActionKind::Command),
            "{arguments} stays a command"
        );
        let evaluation = executor
            .policy_evaluation(&command, &ApprovalPolicy::default())
            .expect("run_command is classified");
        assert_eq!(
            evaluation.decision,
            loom_core::PolicyDecision::RequireApproval
        );
    }
    fs::remove_dir_all(root).unwrap();
}

/// A classified read command still runs on its own instead of joining the
/// concurrent read batch, because a command can touch shared state (a `git
/// status` refreshes the index) and its output belongs in model order.
#[test]
fn a_classified_read_command_does_not_join_the_concurrent_read_batch() {
    let root = workspace();
    let executor =
        ToolExecutor::new_with_workspace(Workspace::open(AgentSessionId::new(), &root).unwrap())
            .with_read_only_commands(ReadOnlyCommandPolicy::enabled());
    let command = call(
        "run_command",
        serde_json::json!({"command": "git", "args": ["status"]}),
    );
    assert_eq!(executor.action_kind(&command), Some(ActionKind::Read));
    assert!(!executor.joins_read_batch(&command));
    let read = call("read_file", serde_json::json!({"path": "Cargo.toml"}));
    assert!(executor.joins_read_batch(&read));
    fs::remove_dir_all(root).unwrap();
}
