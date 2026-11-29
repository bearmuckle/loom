//! The left pane: a flat list of projects, grouped by the worker that runs
//! them.
//!
//! Sub agents work autonomously, so they never get a row of their own. A
//! project row summarises its agents on one line and lists them in the panel
//! that line opens.

use super::*;

use gpui_kit::Anchor;
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::popover::{Popover, PopoverState};

/// Prefix of a worker section heading's element id, which the render tests and
/// the pane agree on.
const WORKER_SECTION_ID_PREFIX: &str = "worker-section:";

/// The height of one project row.
///
/// Every row shares it because the list measures a single row and lays the rest
/// out at the same size. The rows carry their own vertical breathing room:
/// consecutive projects otherwise read as one block of text, and the section
/// heading already supplies the separation between workers.
fn project_row_height(layout: ResponsiveLayout) -> Pixels {
    // Two text lines, then the row padding above and below them. A phone row
    // stays well past the finger-sized target.
    layout.nav_row_padding() + layout.nav_row_padding() + px(31.)
}

/// The presentation of one worker section heading: the connection dot, name,
/// and the second line with live resources or the last load error.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WorkerSectionHeader {
    pub(crate) name: String,
    pub(crate) dot_color: Rgba,
    pub(crate) subtitle: String,
    pub(crate) subtitle_color: Rgba,
}

/// The sessions and project snapshots a pane's rows resolve their menu data
/// from.
///
/// One `Rc` per list content means rendering a row never clones a session or a
/// project snapshot, and a menu clones the single snapshot it needs only when
/// it opens.
#[derive(Debug, Default)]
pub(crate) struct ProjectListData {
    /// Every known session, by id, so a row finds the session it selects.
    sessions: BTreeMap<AgentSessionId, AgentSessionSnapshot>,
    /// Every known project snapshot, by root session id, which is the session a
    /// project row selects.
    projects: BTreeMap<AgentSessionId, loom_core::ProjectSnapshot>,
}

impl ProjectListData {
    fn new(sessions: &[AgentSessionSnapshot], projects: &[&loom_core::ProjectSnapshot]) -> Self {
        let mut data = Self::default();
        for session in sessions {
            data.sessions.insert(session.id, session.clone());
        }
        for project in projects {
            data.projects
                .entry(project.root_session_id)
                .or_insert_with(|| (*project).clone());
        }
        data
    }

    /// Whether these maps already hold exactly these sessions and snapshots, so
    /// a frame reuses them instead of cloning every snapshot again.
    fn covers(
        &self,
        sessions: &[AgentSessionSnapshot],
        projects: &[&loom_core::ProjectSnapshot],
    ) -> bool {
        self.sessions.len() == sessions.len()
            && sessions
                .iter()
                .all(|session| self.sessions.get(&session.id) == Some(session))
            && self.projects.len() == projects.len()
            && projects
                .iter()
                .all(|project| self.projects.get(&project.root_session_id) == Some(*project))
    }
}

/// The content the project list was last handed, kept so the view can skip
/// redundant updates instead of rebuilding the list on every frame.
#[derive(Clone, Debug)]
pub(crate) struct ProjectListView {
    pub(crate) sections: Vec<ProjectListSection>,
    pub(crate) headers: Vec<WorkerSectionHeader>,
    pub(crate) layout: ResponsiveLayout,
    /// The snapshots rows resolve their menus from, shared with every row.
    pub(crate) data: Rc<ProjectListData>,
}

impl PartialEq for ProjectListView {
    /// Compares the rendered content plus whether the shared snapshots were
    /// rebuilt, without walking every snapshot on a frame that reuses them.
    fn eq(&self, other: &Self) -> bool {
        self.sections == other.sections
            && self.headers == other.headers
            && self.layout == other.layout
            && Rc::ptr_eq(&self.data, &other.data)
    }
}

impl ProjectListView {
    /// The list coordinates of a project row.
    fn index_of(&self, session_id: AgentSessionId) -> Option<IndexPath> {
        for (section, listed) in self.sections.iter().enumerate() {
            if let Some(row) = listed
                .rows
                .iter()
                .position(|row| row.session_id == session_id)
            {
                return Some(IndexPath::new(row).section(section));
            }
        }
        None
    }

    /// The flat number of a row. Element ids and the activity animation are
    /// keyed to it, so a row keeps its id when another worker's section is
    /// present.
    fn row_number(&self, ix: IndexPath) -> usize {
        self.sections
            .iter()
            .take(ix.section)
            .map(|section| section.rows.len())
            .sum::<usize>()
            + ix.row
    }
}

/// The left pane's list delegate: sections are worker groups, items are
/// projects.
pub(crate) struct ProjectListDelegate {
    /// Weak because the view owns the list, so a strong handle would keep the
    /// view alive for as long as the list exists.
    view: WeakEntity<LoomView>,
    content: ProjectListView,
}

impl ProjectListDelegate {
    pub(crate) fn new(view: WeakEntity<LoomView>, layout: ResponsiveLayout) -> Self {
        Self {
            view,
            content: ProjectListView {
                sections: Vec::new(),
                headers: Vec::new(),
                layout,
                data: Rc::new(ProjectListData::default()),
            },
        }
    }

    /// Replaces what the list renders.
    pub(crate) fn set_content(&mut self, content: ProjectListView) {
        self.content = content;
    }
}

impl ListDelegate for ProjectListDelegate {
    type Item = ListItem;

    fn sections_count(&self, _: &App) -> usize {
        // A list always has at least one section, even when it is empty.
        self.content.sections.len().max(1)
    }

    fn items_count(&self, section: usize, _: &App) -> usize {
        self.content
            .sections
            .get(section)
            .map_or(0, |section| section.rows.len())
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) -> Option<ListItem> {
        let row = self.content.sections.get(ix.section)?.rows.get(ix.row)?;
        let row_index = self.content.row_number(ix);
        let view = self.view.upgrade();
        Some(render_project_row(
            row,
            row_index,
            self.content.layout,
            view.as_ref(),
            &self.content.data,
        ))
    }

    fn render_section_header(
        &mut self,
        section: usize,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) -> Option<impl IntoElement> {
        // Only sections with project rows are rendered, so every heading that
        // reaches this point belongs on screen.
        let node_id = self.content.sections.get(section)?.node_id.clone();
        let header = self.content.headers.get(section).cloned();
        Some(render_worker_section_row(
            header.as_ref(),
            &node_id,
            self.content.layout,
        ))
    }

    fn render_empty(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        render_empty_project_list()
    }

    fn set_selected_index(
        &mut self,
        _ix: Option<IndexPath>,
        _window: &mut Window,
        _cx: &mut Context<ListState<Self>>,
    ) {
        // The list keeps its own selection; the view only reads it back through
        // `ListEvent` to open the project under it.
    }
}

/// Renders a worker section heading: status dot and name on one line, then the
/// worker's resources or the last load error beneath.
fn render_worker_section_row(
    header: Option<&WorkerSectionHeader>,
    node_id: &str,
    layout: ResponsiveLayout,
) -> gpui_kit::AnyElement {
    let name = header
        .map(|header| header.name.clone())
        .unwrap_or_else(|| node_id.to_owned());
    let dot_color = header.map_or(rgb(0x64748b), |header| header.dot_color);
    let subtitle = header
        .map(|header| header.subtitle.clone())
        .unwrap_or_default();
    let subtitle_color = header.map_or(rgb(0x64748b), |header| header.subtitle_color);
    div()
        .id(format!("{WORKER_SECTION_ID_PREFIX}{node_id}"))
        .test_support()
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(name.clone())
        .when(!subtitle.is_empty(), |element| {
            element.aria_description(subtitle.clone())
        })
        .w_full()
        .px_2()
        .pt_3()
        .pb_1()
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .w(px(8.))
                                .h(px(8.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(dot_color),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_size(layout.nav_row_font_size())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xe5e7eb))
                                .child(name),
                        ),
                )
                .child(
                    div()
                        .pl(px(16.))
                        .min_w(px(0.))
                        .truncate()
                        .text_xs()
                        .text_color(subtitle_color)
                        .child(subtitle),
                ),
        )
        .into_any_element()
}

/// Renders the pane's empty state: no project rows to list.
fn render_empty_project_list() -> impl IntoElement {
    div()
        .id("project-list-empty")
        .test_support()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_1()
        .px_4()
        .child(
            div()
                .text_sm()
                .text_color(rgb(0x8f98a6))
                .child("No projects yet"),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(0x64748b))
                .child("Create a project to start the list"),
        )
}

/// Renders one project row: its name over its source, with the agent summary
/// beside the second line.
fn render_project_row(
    row: &ProjectListRow,
    row_index: usize,
    layout: ResponsiveLayout,
    view: Option<&Entity<LoomView>>,
    data: &Rc<ProjectListData>,
) -> ListItem {
    let mut title_line = div()
        .flex()
        .items_center()
        .gap_2()
        .w_full()
        .min_w(px(0.))
        .when(row.sub_project, |line| {
            // A branch sits under the project it was branched out of, so its
            // row is indented and carries the branch mark instead of a second
            // heading level.
            line.pl(px(12.)).child(
                div()
                    .flex_shrink_0()
                    .text_color(rgb(0x64748b))
                    .child(Icon::new(AssetIconName::GitBranch).size_3()),
            )
        })
        .child(
            div()
                .id(("project-name", row_index))
                .test_support()
                .role(Role::Label)
                .aria_value(row.name.clone())
                .aria_label(row.name.clone())
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_size(layout.project_row_font_size())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xe5e7eb))
                .child(row.name.clone()),
        );
    // The activity dots cover the project and every agent it delegated to; the
    // pill stays quiet unless the project's own session needs attention.
    if row.active {
        title_line = title_line.child(task_activity_indicator(row_index, row.status));
    }
    if let Some(pill) = row.attention {
        title_line = title_line.child(
            div()
                .id(("project-status", row_index))
                .test_support()
                .role(Role::Label)
                .aria_value(pill.label)
                .aria_label(pill.label)
                .flex_shrink_0()
                .px(px(7.))
                .py(px(1.))
                .rounded_full()
                .bg(rgb(pill.background))
                .text_size(layout.nav_row_font_size())
                .text_color(rgb(pill.foreground))
                .child(pill.label),
        );
    }

    let mut detail_line = div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .w_full()
        .min_w(px(0.))
        .child(
            div()
                .id(("project-detail", row_index))
                .test_support()
                .when(!row.detail.is_empty(), |element| {
                    element.role(Role::Label).aria_value(row.detail.clone())
                })
                .aria_label(row.detail.clone())
                .flex_shrink_1()
                .min_w(px(0.))
                .truncate()
                .text_xs()
                .text_color(rgb(0x8f98a6))
                .child(row.detail.clone()),
        );
    // The row's right-hand controls share line two and shrink together, so a
    // long summary never squeezes the detail out of the row.
    let mut detail_trailing = div()
        .flex()
        .items_center()
        .justify_end()
        .flex_shrink_1()
        .min_w(px(0.))
        .gap_1()
        .overflow_hidden();
    if let (Some(summary), Some(view)) = (row.summary.clone(), view) {
        detail_trailing = detail_trailing.child(project_agents_summary(
            row_index,
            summary,
            row.agents.clone(),
            row.session_id,
            data,
            view,
        ));
    }
    if let (true, Some(view)) = (layout.phone, view) {
        let menu_view = view.clone();
        let menu_data = data.clone();
        let session_id = row.session_id;
        detail_trailing = detail_trailing.child(
            Button::new(("project-menu", row_index))
                .icon(Icon::new(IconName::Ellipsis))
                .ghost()
                .small()
                .accessibility_label("Project actions")
                .dropdown_menu(move |menu, _, _| {
                    project_session_menu(menu, session_id, &menu_data, &menu_view)
                }),
        );
    }
    detail_line = detail_line.child(detail_trailing);

    let content = div()
        .id(("project-row-content", row_index))
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(1.))
        .child(title_line)
        .child(detail_line);
    // Right-click reaches the same menu the phone's ellipsis opens.
    let content = match view {
        Some(view) => {
            let menu_view = view.clone();
            let menu_data = data.clone();
            let session_id = row.session_id;
            content
                .context_menu(move |menu, _, _| {
                    project_session_menu(menu, session_id, &menu_data, &menu_view)
                })
                .into_any_element()
        }
        None => content.into_any_element(),
    };
    ListItem::new(("project-row", row_index))
        .role(Role::ListItem)
        .accessibility_label(row.name.clone())
        .mx_1()
        .rounded_md()
        .px_2()
        .py_0()
        .h(project_row_height(layout))
        .child(content)
}

/// The project row's own context menu, built from the row's session and the
/// snapshot that covers it.
///
/// Both are cloned here rather than while rendering, so a frame that only draws
/// the row never copies a snapshot.
fn project_session_menu(
    menu: PopupMenu,
    session_id: AgentSessionId,
    data: &ProjectListData,
    view: &Entity<LoomView>,
) -> PopupMenu {
    let Some(session) = data.sessions.get(&session_id).cloned() else {
        return menu;
    };
    let project = data.projects.get(&session_id).cloned();
    LoomView::build_project_session_context_menu(menu, session, project, view.clone())
}

/// The agent summary chip on a project row's second line, and the status panel
/// it opens.
///
/// The panel is a popover, not a menu. A menu draws its items in the menu type,
/// which is larger than the row's own subtitle, so an agent's status could
/// never read like the line it belongs to. Only the status left the menu; an
/// agent's actions keep theirs.
fn project_agents_summary(
    row_index: usize,
    summary: String,
    agents: Vec<ProjectAgentRow>,
    root_session_id: AgentSessionId,
    data: &Rc<ProjectListData>,
    view: &Entity<LoomView>,
) -> Popover {
    let panel_data = data.clone();
    let panel_view = view.clone();
    Popover::new(("project-agents-popover", row_index))
        // Above the chip and right-aligned with it, so the panel grows into the
        // list instead of past the pane's right edge.
        .anchor(Anchor::BottomRight)
        .offset(px(4.))
        .arrow(false)
        // The panel draws its own surface in the row's palette, so it does not
        // take the component library's roomier popover padding.
        .appearance(false)
        // The panel dismisses itself instead of using `overlay_closable`: a
        // click on one of an agent's child controls is outside these bounds but
        // belongs to that menu, so the panel must be able to tell them apart.
        .overlay_closable(false)
        .trigger(
            Button::new(("project-agents", row_index))
                .label(summary.clone())
                .ghost()
                .small()
                .accessibility_label(summary),
        )
        .content(move |_, window, cx| {
            let popover = cx.entity();
            // Whether the panel's child-control menu is on screen. It renders
            // outside the panel's bounds, so the panel must not read a click on
            // one of its items as a click away from the panel.
            let actions_menu_open =
                window
                    .use_keyed_state(("project-agents-actions-open", row_index), cx, |_, _| false);
            project_agent_status_panel(
                row_index,
                &agents,
                root_session_id,
                &panel_data,
                &panel_view,
                &popover,
                &actions_menu_open,
                window.text_style().line_height,
            )
        })
}

/// The delegated agents of one project, as the row's summary opens them: one
/// compact row per agent, in the row's own type and colours.
///
/// A row opens that agent's transcript. Its trailing ellipsis opens the agent's
/// child controls, which stay a menu because a menu is the right control for
/// actions.
#[allow(clippy::too_many_arguments)]
fn project_agent_status_panel(
    row_index: usize,
    agents: &[ProjectAgentRow],
    root_session_id: AgentSessionId,
    data: &Rc<ProjectListData>,
    view: &Entity<LoomView>,
    popover: &Entity<PopoverState>,
    actions_menu_open: &Entity<bool>,
    line_height: gpui_kit::DefiniteLength,
) -> gpui_kit::AnyElement {
    let dismiss = popover.clone();
    let menu_open = actions_menu_open.clone();
    let mut panel = div()
        .id(("project-agents-panel", row_index))
        .test_support()
        .flex()
        .flex_col()
        .gap_0p5()
        .p_1()
        .w(px(220.))
        .rounded_md()
        .border_1()
        .border_color(rgb(0x242833))
        .bg(rgb(0x171c25))
        // A click anywhere else closes the panel. The child-control menu is a
        // popup of its own, drawn beyond these bounds, so its items are excepted.
        .on_mouse_down_out(move |_, window, cx| {
            if *menu_open.read(cx) {
                return;
            }
            dismiss.update(cx, |state, cx| state.dismiss(window, cx));
        });
    for (index, agent) in agents.iter().enumerate() {
        let pill = session_status_pill(agent.state, None);
        let agent_session_id = agent.session_id;
        let row_data = data.clone();
        let row_view = view.clone();
        let row_popover = popover.clone();
        let actions_data = data.clone();
        let actions_view = view.clone();
        let actions_popover = popover.clone();
        let actions_menu = actions_menu_open.clone();
        panel = panel.child(
            div()
                .id(("project-agent-row", index))
                .test_support()
                .role(Role::Group)
                .aria_label(agent.name.clone())
                .flex()
                .items_center()
                .gap_1()
                .child(
                    BaseButton::new(("project-agent-open", index))
                        .accessibility_label(format!("{} · {}", agent.name, pill.label))
                        .line_height(line_height)
                        .flex()
                        .flex_1()
                        .min_w(px(0.))
                        .items_center()
                        .gap_2()
                        .px_1()
                        .py_0p5()
                        .rounded_sm()
                        .cursor_pointer()
                        .hover(|row| row.bg(rgb(0x1b1d24)))
                        .on_click(move |_, window, cx| {
                            // The open button is the agent's transcript action;
                            // the panel has done its job once the agent is on
                            // screen.
                            row_popover.update(cx, |state, cx| state.dismiss(window, cx));
                            let Some(session) = row_data.sessions.get(&agent_session_id).cloned()
                            else {
                                return;
                            };
                            row_view.update(cx, |view, cx| view.open_agent_transcript(session, cx));
                        })
                        .child(
                            div()
                                .w(px(8.))
                                .h(px(8.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(rgb(pill.foreground)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_xs()
                                .text_color(rgb(0xe5e7eb))
                                .child(agent.name.clone()),
                        )
                        .child(
                            div()
                                .id(("project-agent-status", index))
                                .test_support()
                                .role(Role::Label)
                                .aria_value(pill.label)
                                .aria_label(pill.label)
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(rgb(0x8f98a6))
                                .child(pill.label),
                        ),
                )
                .child(
                    Button::new(("project-agent-actions", index))
                        .icon(Icon::new(IconName::Ellipsis))
                        .ghost()
                        .small()
                        .accessibility_label("Agent actions")
                        .dropdown_menu(move |menu, _, _| {
                            project_agent_actions_menu(
                                menu,
                                agent_session_id,
                                root_session_id,
                                &actions_data,
                                &actions_view,
                            )
                        })
                        .on_open_change(move |open, window, cx| {
                            actions_menu.update(cx, |state, _| *state = *open);
                            if !*open {
                                // The action ran or was abandoned, so the
                                // status panel has nothing left to say.
                                actions_popover.update(cx, |state, cx| state.dismiss(window, cx));
                            }
                        }),
                ),
        );
    }
    panel.into_any_element()
}

/// The child-control menu of one delegated agent, which opens with that
/// agent's transcript and keeps the controls a status row has no room for.
fn project_agent_actions_menu(
    menu: PopupMenu,
    agent_session_id: AgentSessionId,
    root_session_id: AgentSessionId,
    data: &Rc<ProjectListData>,
    view: &Entity<LoomView>,
) -> PopupMenu {
    let (Some(session), Some(project)) = (
        data.sessions.get(&agent_session_id).cloned(),
        data.projects.get(&root_session_id).cloned(),
    ) else {
        return menu;
    };
    LoomView::build_project_session_context_menu(menu, session, Some(project), view.clone())
}

impl LoomView {
    pub(crate) fn render_new_session_button(
        &self,
        view: &Entity<Self>,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let _ = view;
        header_icon_action(
            Button::new("new-session")
                .icon(Icon::new(IconName::Plus))
                .ghost(),
            layout,
        )
        .accessibility_label("New project")
        .tooltip("New project")
        .on_click(cx.listener(Self::new_session))
        .into_any_element()
    }

    /// Opens the archived-session management surface.
    pub(crate) fn render_archived_sessions_button(
        &self,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        header_icon_action(
            Button::new("archived-sessions")
                .icon(Icon::new(AssetIconName::Archive))
                .ghost(),
            layout,
        )
        .accessibility_label("Archived sessions")
        .tooltip("Archived sessions")
        .on_click(cx.listener(|view, _, _, cx| {
            view.open_archived_sessions(cx);
        }))
        .into_any_element()
    }

    /// Opens the Settings surface from the projects pane header.
    pub(crate) fn render_settings_button(
        &self,
        view: &Entity<Self>,
        layout: ResponsiveLayout,
    ) -> gpui_kit::AnyElement {
        header_icon_action(
            Button::new("settings-button")
                .icon(Icon::new(IconName::Settings))
                .ghost(),
            layout,
        )
        .accessibility_label("Settings")
        .tooltip("Settings")
        .on_click({
            let view = view.clone();
            move |_, _, cx| {
                view.update(cx, |view, cx| {
                    view.open_settings_from_menu(cx);
                });
            }
        })
        .into_any_element()
    }

    /// Derives the pane's project rows and hands them to the list, creating it
    /// on the first frame.
    ///
    /// The list is only rebuilt when the derived rows, the headings, the layout,
    /// or the shared snapshots change, and the highlight is only moved when they
    /// change or the project that owns the active session changes, so this
    /// cannot notify in a loop.
    pub(crate) fn sync_project_list(
        &mut self,
        layout: ResponsiveLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Keep the active session's sidebar row and cached project snapshots
        // aligned with the single derived run-state presentation so pills and
        // activity dots never disagree with the open session's footer.
        let derived_session_state = self.session_run_presentation().session_state;
        if self.active_session.state != derived_session_state
            || self.session_state != derived_session_state
            || self
                .sessions
                .iter()
                .find(|session| session.id == self.active_session.id)
                .is_some_and(|session| session.state != derived_session_state)
        {
            self.session_state = derived_session_state;
            self.active_session.state = derived_session_state;
            self.update_session_list();
            self.sync_active_session_in_project_snapshots();
        }
        let filter = self
            .session_filter_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let node_order = self
            .worker_nodes
            .iter()
            .map(|node| node.status.node_id.clone())
            .collect::<Vec<_>>();
        // The snapshots of every project the client knows about, plus the one on
        // screen, so a project keeps its row while the list is being fetched.
        let mut projects = self.project_tree_snapshots.iter().collect::<Vec<_>>();
        if let Some(active_project) = self.project_snapshot.as_ref()
            && !projects
                .iter()
                .any(|known| known.project_id == active_project.project_id)
        {
            projects.push(active_project);
        }
        let model = project_list_model(ProjectListInput {
            sessions: &self.sessions,
            owners: &self.session_node_ids,
            node_order: &node_order,
            default_node_id: &self.default_backend_node_id,
            projects: &projects,
            active_session_id: self.active_session.id,
            source_labels: &self.session_sources,
            pending: &self.session_pending_work,
            filter: &filter,
            now_millis: Timestamp::now().as_unix_millis(),
        });
        let headers = model
            .sections
            .iter()
            .map(|section| self.worker_section_header(&section.node_id))
            .collect::<Vec<_>>();
        // Rows resolve the session and project snapshot their menus need from
        // these shared maps, so a frame reuses them and a menu copies one
        // snapshot only when it opens.
        let data = match self.project_list_view.as_ref() {
            Some(listed) if listed.data.covers(&self.sessions, &projects) => {
                Rc::clone(&listed.data)
            }
            _ => Rc::new(ProjectListData::new(&self.sessions, &projects)),
        };
        let view_content = ProjectListView {
            sections: model.sections,
            headers,
            layout,
            data,
        };

        let list = match self.project_list.clone() {
            Some(list) => list,
            None => {
                let delegate = ProjectListDelegate::new(cx.entity().downgrade(), layout);
                let list: Entity<ListState<ProjectListDelegate>> =
                    cx.new(|cx| ListState::new(delegate, window, cx));
                self.project_list_subscription = Some(cx.subscribe(
                    &list,
                    |view: &mut Self,
                     _list: Entity<ListState<ProjectListDelegate>>,
                     event: &ListEvent,
                     cx: &mut Context<Self>| {
                        view.on_project_list_event(event, cx);
                    },
                ));
                self.project_list = Some(list.clone());
                self.project_list_active = None;
                list
            }
        };

        let changed = self.project_list_view.as_ref() != Some(&view_content);
        if changed {
            list.update(cx, |state, cx| {
                state.delegate_mut().set_content(view_content.clone());
                cx.notify();
            });
            self.project_list_view = Some(view_content);
        }

        // The highlight follows the project that owns the active session, so a
        // sub agent keeps its project's row selected. Re-applying it when the
        // rows change matters too: a filter or a row disappearing can move the
        // selected project to other coordinates, or drop it entirely.
        if changed || self.project_list_active != model.selected {
            self.project_list_active = model.selected;
            let index = self
                .project_list_view
                .as_ref()
                .zip(model.selected)
                .and_then(|(view, selected)| view.index_of(selected));
            list.update(cx, |state, cx| {
                state.set_selected_index(index, window, cx);
                cx.notify();
            });
        }
    }

    /// Handles the list's own events: a click or Enter opens the project under
    /// the highlight, while Up/Down only move it.
    fn on_project_list_event(&mut self, event: &ListEvent, cx: &mut Context<Self>) {
        let ListEvent::Confirm(ix) = event else {
            return;
        };
        let session_id = self
            .project_list_view
            .as_ref()
            .and_then(|view| view.sections.get(ix.section))
            .and_then(|section| section.rows.get(ix.row))
            .map(|row| row.session_id);
        let Some(session) = session_id.and_then(|session_id| {
            self.sessions
                .iter()
                .find(|session| session.id == session_id)
                .cloned()
        }) else {
            return;
        };
        self.navigate_to_session(session, cx);
    }

    /// Opens a session from the left pane. A project row and an agent's
    /// submenu item both take this path.
    pub(crate) fn navigate_to_session(
        &mut self,
        session: AgentSessionSnapshot,
        cx: &mut Context<Self>,
    ) {
        // Selecting from the phone drawer navigates, so dismiss the drawer even
        // when the session is already active.
        self.session_drawer_open = false;
        // Re-selecting the session already on screen would reload and briefly
        // blank the conversation. It must still dismiss whatever covers the
        // conversation; otherwise a click on the open project looks like it did
        // nothing while Settings or the new-project pane is in front of it.
        if self.active_session.id != session.id {
            self.select_session(session, cx);
        } else {
            self.dismiss_surfaces();
        }
        cx.notify();
    }

    /// Renders the pane's project list: one scrolling region for every worker
    /// section.
    pub(crate) fn render_session_list(&self) -> gpui_kit::AnyElement {
        match self.project_list.clone() {
            Some(list) => List::new(&list).w_full().h_full().into_any_element(),
            None => div().w_full().h_full().into_any_element(),
        }
    }

    /// Builds a worker's section header: status dot and name on one line, then
    /// live resources or the last load error beneath, so a long worker name is
    /// never clipped. The heading is a section title, not a tree node, so it
    /// carries no expand/collapse control.
    pub(crate) fn worker_section_header(&self, node_id: &str) -> WorkerSectionHeader {
        let node = self
            .worker_nodes
            .iter()
            .find(|node| node.status.node_id == node_id);
        let name = self
            .node_names
            .get(node_id)
            .cloned()
            .or_else(|| node.map(worker_node_display_name))
            .unwrap_or_else(|| "Removed worker".to_owned());
        let online = node.is_some_and(|node| {
            matches!(node.connection_state, WorkerConnectionState::Connected) && node.status.online
        });
        let dot_color = if online { rgb(0x34d399) } else { rgb(0x64748b) };
        let load_error = self.node_session_load_errors.get(node_id);
        let (subtitle, subtitle_color) = if let Some(error) = load_error {
            (error.clone(), rgb(0xfca5a5))
        } else if let Some(node) = node {
            if online {
                (
                    format_worker_node_resources_compact(&node.status.resources),
                    rgb(0x64748b),
                )
            } else {
                ("offline".to_owned(), rgb(0x64748b))
            }
        } else {
            ("No worker is connected".to_owned(), rgb(0x64748b))
        };
        WorkerSectionHeader {
            name,
            dot_color,
            subtitle,
            subtitle_color,
        }
    }

    /// Renders the mode switcher at the top of the sidebar that moves between
    /// the session-centric layout and supervisor bot mode.
    pub(crate) fn render_bot_mode_toggle(
        &self,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let active = self.bot_mode;
        Button::new("bot-mode-toggle")
            .w_full()
            .icon(Icon::new(AssetIconName::BotMessageSquare))
            .label(if active { "Bot mode · On" } else { "Bot mode" })
            .accessibility_label("Bot mode")
            .tooltip(if active {
                "Switch to session view"
            } else {
                "Switch to bot mode"
            })
            .when(active, Button::primary)
            .when(!active, Button::ghost)
            .when(layout.phone, |button| button.h(layout.control_size()))
            .when(!layout.phone, |button| button.small())
            .on_click(cx.listener(|view, _, _, cx| {
                view.toggle_bot_mode(cx);
            }))
            .into_any_element()
    }

    /// Renders the bot-mode sidebar: the supervisor bot is the primary item,
    /// while sessions sit folded one level down behind a disclosure.
    fn render_bot_sidebar(
        &self,
        view: &Entity<Self>,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let open_proposals = self.supervisor.open_proposals().len();
        let scope_label = match self.supervisor.scope_choice {
            SupervisorScopeChoice::Workspace => "Workspace",
            SupervisorScopeChoice::Project => "Project",
        };
        let active_policy = self.supervisor.stored
            && (self.supervisor.policy.afk.enabled
                || self.supervisor.policy.hung_watch.enabled
                || self.supervisor.policy.usage_guard.enabled);
        let status_label = if active_policy {
            "Active"
        } else if self.supervisor.stored {
            "Saved (paused)"
        } else {
            "Dormant"
        };
        let dot_color = if active_policy {
            rgb(0x34d399)
        } else {
            rgb(0x64748b)
        };
        let sessions_expanded = self.bot_mode_sessions_expanded;
        let session_count = self.sessions.len();

        let primary_bot_item = BaseButton::new("bot-sidebar-supervisor")
            .accessibility_label("Supervisor bot")
            .w_full()
            .px_2p5()
            .py_2()
            .rounded_md()
            .bg(rgb(0x202b3b))
            .border_1()
            .border_color(rgb(0x3b5d85))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(0x293b56)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.focus_bot_mode_main(cx);
            }))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .w(px(8.))
                                            .h(px(8.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(dot_color),
                                    )
                                    .child(
                                        Icon::new(AssetIconName::BotMessageSquare)
                                            .size_4()
                                            .text_color(rgb(0x93c5fd)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .truncate()
                                            .text_size(layout.project_row_font_size())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xf3f4f6))
                                            .child("Supervisor bot"),
                                    ),
                            )
                            .when(open_proposals > 0, |row| {
                                row.child(
                                    div()
                                        .id("bot-sidebar-open-proposals")
                                        .test_support()
                                        .role(Role::Label)
                                        .aria_value(format!("{open_proposals} open"))
                                        .aria_label(format!("{open_proposals} open proposals"))
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(rgb(0x493b1a))
                                        .text_xs()
                                        .text_color(rgb(0xfbbf24))
                                        .child(format!("{open_proposals} open")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .pl(px(16.))
                            .truncate()
                            .text_xs()
                            .text_color(rgb(0x94a3b8))
                            .child(format!("{scope_label}  ·  {status_label}")),
                    ),
            );

        let sessions_disclosure = BaseButton::new("bot-sidebar-sessions-toggle")
            .accessibility_label("Sessions")
            .w_full()
            .px_2()
            .py_1p5()
            .rounded_md()
            .cursor_pointer()
            .hover(|style| style.bg(rgb(0x1b1d24)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_bot_mode_sessions_expanded(cx);
            }))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(if sessions_expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size_3p5()
                                .text_color(rgb(0x8f98a6)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xcbd5e1))
                                    .child("Sessions"),
                            ),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_full()
                            .bg(rgb(0x20242c))
                            .text_xs()
                            .text_color(rgb(0x8f98a6))
                            .child(session_count.to_string()),
                    ),
            );

        div()
            .id("bot-sidebar")
            .test_support()
            .role(Role::Region)
            .aria_label("Supervisor sidebar")
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .min_w(px(0.))
                            .gap_1()
                            .child(
                                div()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgb(0x8f98a6))
                                    .child("Supervisor"),
                            )
                            .child(self.render_new_session_button(view, layout, cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .child(self.render_archived_sessions_button(layout, cx))
                            .child(self.render_settings_button(view, layout)),
                    ),
            )
            .child(primary_bot_item)
            .child(
                div()
                    .w_full()
                    .pt_1()
                    .border_t_1()
                    .border_color(rgb(0x242833))
                    .child(sessions_disclosure),
            )
            .when(sessions_expanded, |sidebar| {
                let mut list = div()
                    .id("bot-sidebar-sessions-list")
                    .test_support()
                    .role(Role::Region)
                    .aria_label("Folded sessions")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .pl_2()
                    .flex()
                    .flex_col()
                    .gap_1();
                if self.sessions.is_empty() {
                    list = list.child(
                        div()
                            .px_2()
                            .py_1()
                            .text_xs()
                            .text_color(rgb(0x64748b))
                            .child("No sessions yet"),
                    );
                } else {
                    for (idx, session) in self.sessions.iter().enumerate() {
                        let session_clone = session.clone();
                        let pill = session_status_pill(session.state, None);
                        list = list.child(
                            BaseButton::new(("bot-sidebar-session-row", idx))
                                .accessibility_label(session.name.clone())
                                .w_full()
                                .px_2()
                                .py_1p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(0x1b1d24)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_session_from_bot_mode(session_clone.clone(), cx);
                                }))
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.))
                                                .truncate()
                                                .text_xs()
                                                .text_color(rgb(0xe5e7eb))
                                                .child(session.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_xs()
                                                .text_color(rgb(pill.foreground))
                                                .child(pill.label),
                                        ),
                                ),
                        );
                    }
                }
                sidebar.child(list)
            })
            .into_any_element()
    }

    pub(crate) fn render_session_sidebar(
        &mut self,
        view: &Entity<Self>,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .w_full()
            .h_full()
            .relative()
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .bg(rgb(0x17191f))
            .when(layout.phone, |sidebar| {
                sidebar.child(
                    div().flex().items_center().justify_between().child(
                        Button::new("close-session-drawer")
                            .icon(Icon::new(IconName::ChevronLeft))
                            .ghost()
                            .large()
                            .h(layout.control_size())
                            .w(layout.control_size())
                            .accessibility_label("Back")
                            .tooltip("Back")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.session_drawer_open = false;
                                cx.notify();
                            })),
                    ),
                )
            })
            .child(self.render_bot_mode_toggle(layout, cx))
            .when(self.bot_mode, |sidebar| {
                sidebar.child(self.render_bot_sidebar(view, layout, cx))
            })
            .when(!self.bot_mode, |sidebar| {
                sidebar
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                // Pair creation directly with the Projects heading so
                                // New stays spatially apart from Archived sessions and
                                // Settings on the trailing edge.
                                div()
                                    .flex()
                                    .items_center()
                                    .min_w(px(0.))
                                    .gap_1()
                                    .child(
                                        div()
                                            .min_w(px(0.))
                                            .truncate()
                                            .text_xs()
                                            .text_color(rgb(0x8f98a6))
                                            .child("Projects"),
                                    )
                                    .child(self.render_new_session_button(view, layout, cx)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1()
                                    .child(self.render_archived_sessions_button(layout, cx))
                                    .child(self.render_settings_button(view, layout)),
                            ),
                    )
                    .when_some(self.session_filter_input.as_ref(), |element, input| {
                        let field = KitInput::new(input).id("session-filter");
                        // The phone drawer opts into the medium field so the filter
                        // reads at the same scale as the list rows; desktop keeps the
                        // compact field used across the rest of the sidebar.
                        let field = if layout.phone { field } else { field.small() };
                        element.child(focusable_input(input, field))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.))
                            .id("session-list")
                            .test_support()
                            .role(Role::Region)
                            .aria_label("Projects")
                            .child(self.render_session_list()),
                    )
            })
    }
}
