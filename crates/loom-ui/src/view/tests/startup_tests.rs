//! Startup landing: the project the browser client opens, and the screen it
//! shows while it gets there.
//!
//! `try_new_browser` is compiled only for wasm, where these tests cannot run,
//! so the decisions it makes are pure helpers that are checked here.

use super::*;
#[cfg(not(target_family = "wasm"))]
use gpui_kit::TestAppContext;
#[cfg(not(target_family = "wasm"))]
use gpui_kit::size;
use loom_core::{
    AgentSessionId, AgentSessionSnapshot, AgentSessionState, EventSequence, ProjectAgentRecord,
    ProjectId, ProjectSnapshot, Timestamp, WorkspaceId,
};

/// A window host that paints nothing, so a test can inspect the view it holds.
#[cfg(not(target_family = "wasm"))]
struct ViewHost {
    view: Entity<LoomView>,
}

#[cfg(not(target_family = "wasm"))]
impl Render for ViewHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.view
            .update(cx, |view, cx| view.render_worker_setup(window, cx))
    }
}

/// With no `--remote` and no worker remembered from a previous setup, the
/// native client opens the setup screen instead of starting a backend itself.
#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn a_native_client_without_a_worker_starts_on_the_setup_screen(cx: &mut gpui_kit::TestAppContext) {
    cx.update(gpui_kit::init);
    let options = UiOptions {
        project: None,
        task: "setup".to_owned(),
        model: ModelId::new("deterministic/demo"),
        remote: None,
        token: None,
        session: None,
        reset_state: false,
        server_binary: None,
        ca: None,
        allow_insecure_remote: false,
    };
    let mut created = None;
    let _handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let view = cx.new(|cx| LoomView::new_setup(&options, None, None, cx.focus_handle()));
        created = Some(view.clone());
        ViewHost { view }
    });
    let view = created.expect("the window created the setup view");
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.setup.is_some());
        assert!(!view.is_connected());
        assert!(view.workers.entries.is_empty());
        assert!(view.sessions.is_empty());
    });
}

/// A setup screen that carries a startup failure shows it instead of hiding
/// why the remembered worker could not be reached.
#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn a_setup_screen_keeps_the_reason_the_last_worker_failed(cx: &mut gpui_kit::TestAppContext) {
    cx.update(gpui_kit::init);
    let options = UiOptions {
        project: None,
        task: "setup".to_owned(),
        model: ModelId::new("deterministic/demo"),
        remote: None,
        token: None,
        session: None,
        reset_state: false,
        server_binary: None,
        ca: None,
        allow_insecure_remote: false,
    };
    let mut created = None;
    let _handle = cx.open_window(size(px(1280.), px(800.)), |_, cx| {
        let view = cx.new(|cx| {
            LoomView::new_setup(
                &options,
                None,
                Some("the worker is down".to_owned()),
                cx.focus_handle(),
            )
        });
        created = Some(view.clone());
        ViewHost { view }
    });
    let view = created.expect("the window created the setup view");
    cx.update(|cx| {
        assert_eq!(
            view.read(cx)
                .setup
                .as_ref()
                .and_then(|setup| setup.error.as_deref()),
            Some("the worker is down")
        );
    });
}

fn session(id: AgentSessionId, name: &str, updated_at: u64) -> AgentSessionSnapshot {
    AgentSessionSnapshot {
        id,
        workspace_id: WorkspaceId::new(),
        name: name.to_owned(),
        goal: None,
        state: AgentSessionState::Idle,
        created_at: Timestamp::from_unix_millis(1),
        updated_at: Timestamp::from_unix_millis(updated_at),
        title_source: loom_core::SessionTitleSource::Auto,
        backend: None,
    }
}

/// A project snapshot with `root` at depth 1 and the other ids as children.
fn project(root: AgentSessionId, children: &[AgentSessionId]) -> ProjectSnapshot {
    let project_id = ProjectId::from_uuid(*root.as_uuid());
    let agent = |session_id: AgentSessionId, parent_session_id: Option<AgentSessionId>| {
        ProjectAgentRecord {
            session_id,
            project_id,
            parent_session_id,
            depth: if parent_session_id.is_some() { 2 } else { 1 },
            state: AgentSessionState::Idle,
            task_summary: None,
            output_cursor: EventSequence::default(),
            updated_at: Timestamp::from_unix_millis(1),
        }
    };
    ProjectSnapshot {
        project_id,
        root_session_id: root,
        parent_project_id: None,
        agents: std::iter::once(agent(root, None))
            .chain(children.iter().map(|child| agent(*child, Some(root))))
            .collect(),
        tasks: Vec::new(),
        worktrees: Vec::new(),
    }
}

/// The landing session is the project whose activity is newest, never the
/// sub-agent that produced that activity.
#[test]
fn the_most_recent_project_is_opened_rather_than_its_sub_agent() {
    let older_root = AgentSessionId::new();
    let newer_root = AgentSessionId::new();
    let newer_agent = AgentSessionId::new();
    // The worker lists newest activity first, and a sub-agent's update is
    // usually the newest of all.
    let sessions = vec![
        session(newer_agent, "Researcher", 40),
        session(newer_root, "Checkout flow", 30),
        session(older_root, "Billing", 20),
    ];
    let projects = vec![
        project(newer_root, &[newer_agent]),
        project(older_root, &[]),
    ];

    let landing = landing_session(&sessions, &projects).expect("a landing session");

    assert_eq!(
        landing.id, newer_root,
        "the client opens the sub-agent's project, not its transcript"
    );
    assert_eq!(landing.name, "Checkout flow");
}

/// A root session is already the project, so it lands unchanged.
#[test]
fn the_most_recent_session_lands_when_it_is_a_root() {
    let root = AgentSessionId::new();
    let other = AgentSessionId::new();
    let sessions = vec![session(root, "Latest", 30), session(other, "Other", 20)];
    let projects = vec![project(root, &[]), project(other, &[])];

    assert_eq!(
        landing_session(&sessions, &projects).map(|session| session.id),
        Some(root)
    );
}

/// A session no snapshot covers keeps its own row, so it lands as itself.
#[test]
fn a_session_outside_every_project_lands_as_itself() {
    let standalone = AgentSessionId::new();
    let root = AgentSessionId::new();
    let sessions = vec![
        session(standalone, "Standalone", 30),
        session(root, "Project", 20),
    ];

    assert_eq!(
        landing_session(&sessions, &[project(root, &[])]).map(|session| session.id),
        Some(standalone)
    );
}

/// A sub-agent whose project root is not in the loaded list cannot be replaced,
/// so the most recent session is still better than nothing.
#[test]
fn a_sub_agent_without_its_root_lands_as_itself() {
    let agent = AgentSessionId::new();
    let sessions = vec![session(agent, "Researcher", 30)];
    let projects = vec![project(agent, &[])];

    assert_eq!(
        landing_session(&sessions, &projects).map(|session| session.id),
        Some(agent)
    );
    assert!(landing_session(&[], &projects).is_none());
}

/// A link names one session, so it opens that session even when it is a
/// delegated sub-agent rather than the project the client would land on.
#[test]
fn a_linked_session_opens_instead_of_the_landing_one() {
    let root = AgentSessionId::new();
    let agent = AgentSessionId::new();
    let sessions = vec![
        session(root, "Checkout flow", 40),
        session(agent, "Researcher", 30),
    ];

    let (linked, notice) = linked_session(&sessions, Some(&agent.to_string()));

    assert_eq!(linked.map(|session| session.id), Some(agent));
    assert!(
        notice.is_none(),
        "a session the worker lists needs no notice"
    );
}

/// An id the worker does not list is either unknown, archived (the list omits
/// archived sessions), or another worker's. The client says which id it tried
/// and keeps the view it would have opened anyway.
#[test]
fn an_unknown_or_archived_linked_session_is_reported() {
    let root = AgentSessionId::new();
    let archived = AgentSessionId::new();
    let sessions = vec![session(root, "Checkout flow", 40)];

    for requested in [archived.to_string(), "not-a-session".to_owned()] {
        let (linked, notice) = linked_session(&sessions, Some(&requested));
        assert!(
            linked.is_none(),
            "{requested} is not a session of this worker"
        );
        let notice = notice.expect("a missing session is reported");
        assert!(
            notice.contains(&requested),
            "the notice names the id the link asked for: {notice}"
        );
        assert!(
            notice.contains("archived"),
            "the notice says an archived session reads the same as an unknown one: {notice}"
        );
    }
}

/// A client started without a link leaves the landing choice alone.
#[test]
fn a_client_without_a_link_keeps_its_landing_session() {
    let sessions = vec![session(AgentSessionId::new(), "Only", 40)];
    assert_eq!(linked_session(&sessions, None), (None, None));
}

/// A desktop client started with `--session` opens that session, and an id the
/// worker does not list is reported while the usual session opens instead.
#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn a_desktop_client_opens_the_session_its_flag_names(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let backend = crate::local_backend::OwnedBackend::new();
    let connection = ClientConnection::InProcess(Box::new(backend.connect()));
    let negotiation = crate::connection::negotiate(&connection).unwrap();
    let workspace = crate::connection::create_workspace(&connection, "Links").unwrap();
    let first =
        crate::connection::create_session_in_workspace(&connection, workspace.id, "First").unwrap();
    let second =
        crate::connection::create_session_in_workspace(&connection, workspace.id, "Second")
            .unwrap();

    let open = |cx: &mut TestAppContext, requested: Option<AgentSessionId>| {
        let connection = ClientConnection::InProcess(Box::new(backend.connect()));
        crate::connection::negotiate(&connection).unwrap();
        cx.new(|cx| {
            let options = UiOptions {
                project: None,
                task: String::new(),
                model: ModelId::new("deterministic/demo"),
                remote: None,
                token: None,
                session: requested,
                reset_state: false,
                server_binary: None,
                ca: None,
                allow_insecure_remote: false,
            };
            let mut view = LoomView::initialize_from_connection(
                &options,
                connection,
                cx.focus_handle(),
                crate::view::lifecycle::init::ConnectionInitOptions {
                    workspace_root: PathBuf::new(),
                    demo_workspace: false,
                    remote_cleanup_guard: None,
                    discover_models: false,
                    server_protocol_version: Some(negotiation.protocol_version),
                    backend_endpoint: None,
                    local_worker: true,
                },
            )
            .unwrap();
            // The delayed worker-status poll is not part of this test.
            view.workers.entries.clear();
            view
        })
    };

    let linked = open(cx, Some(second.id));
    cx.run_until_parked();
    linked.read_with(cx, |view, _| {
        assert_eq!(
            view.active_session.id, second.id,
            "--session did not open the session it named"
        );
        assert!(
            view.status_banner.is_none(),
            "a session the worker lists needs no notice: {:?}",
            view.status_banner.as_ref().map(|note| note.text.clone())
        );
    });

    let missing = AgentSessionId::new();
    let unlisted = open(cx, Some(missing));
    cx.run_until_parked();
    unlisted.read_with(cx, |view, _| {
        assert!(
            view.active_session.id == first.id || view.active_session.id == second.id,
            "a missing linked session must still open a real one, opened {}",
            view.active_session.id
        );
        let notice = view
            .status_banner
            .as_ref()
            .map(|note| note.text.clone())
            .expect("a linked session that is not listed is reported");
        assert!(
            notice.contains(&missing.to_string()),
            "the notice names the id the link asked for: {notice}"
        );
    });
}

/// The startup screen never reads as a failure: no reconnect action, no raw
/// details, and copy that says what the client is doing. It offers no actions
/// at all, because a bootstrap in flight is progress.
#[test]
fn the_startup_screen_offers_progress_instead_of_a_settings_prompt() {
    let connecting = startup_screen(false);
    assert_eq!(connecting.heading, "Connecting to your worker");
    assert!(!connecting.reconnect);
    assert!(connecting.details.is_none());
    assert!(connecting.progress.is_none());

    let opening = startup_screen(true);
    assert_eq!(opening.heading, "Opening your most recent project");
    assert!(!opening.reconnect);
    assert!(opening.details.is_none());
    assert!(opening.progress.is_none());
    // The two phases say different things, so neither can be mistaken for the
    // disconnected screen's "connect a worker" or "reconnecting" copy.
    assert_ne!(connecting.detail, opening.detail);
    assert_ne!(connecting.heading, disconnected_screen(None).heading);
    assert_ne!(
        opening.heading,
        disconnected_screen(Some("the connection closed (code 1006)")).heading
    );
}

/// The first browser frame has no covering surface. A page with a worker URL
/// bootstraps at once, so the startup screen must not have the settings dialog
/// on top of it; a page without one is onboarded by the welcome dialog, whose
/// button opens Settings.
#[test]
fn the_browser_client_starts_without_a_covering_surface() {
    assert!(
        browser_startup_covering_surface().is_none(),
        "the first browser view covers itself with the settings dialog"
    );
}

/// The startup screen paints the settings dialog only once no bootstrap is in
/// flight: an automatic startup that reaches Settings holds the whole screen
/// with its own progress, and a settings dialog the view still holds waits
/// until the disconnected screen that offers it is on screen.
#[test]
fn the_startup_screen_hides_the_settings_dialog_while_a_bootstrap_runs() {
    let cases = [
        // settings open, bootstrap in flight, settings dialog painted
        (true, true, false),
        (true, false, true),
        (false, true, false),
        (false, false, false),
    ];
    for (settings_open, browser_starting, painted) in cases {
        assert_eq!(
            startup_screen_shows_settings(settings_open, browser_starting),
            painted,
            "settings open {settings_open}, bootstrap in flight {browser_starting}"
        );
    }
}
