//! The settings surface, built on the component library's settings layout:
//! a searchable page list beside the page on display, with each setting a
//! titled, described row whose control moves under its text on a narrow pane.
//!
//! The component calls a row's renderer while laying out, after the view has
//! rendered, so every control is drawn by the view itself through
//! [`LoomView::settings_control`]. That keeps each control's listeners, ids
//! and accessible names where the view's state is, instead of copying the
//! state into the component's value fields.

use super::*;
use gpui_kit::component::group_box::GroupBoxVariant;
use gpui_kit::component::setting::{
    SelectIndex, SettingField, SettingGroup, SettingItem, SettingPage, Settings, SettingsState,
};

/// The id of the worker connect form's settings row, which a failed or new
/// connection reveals.
pub(crate) const WORKER_CONNECT_SETTING_ID: &str = "settings-worker-connect";

/// One control on the settings surface. The view draws each one in
/// [`LoomView::settings_control`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SettingsControl {
    AutoApprove,
    AskBeforeDestructive,
    DefaultModel,
    CpuPulseThreshold,
    AgentConcurrency,
    RunQueueTimeout,
    AutoArchiveAgents,
    AutoTitleProjects,
    ShowReasoning,
    IssueLinks,
    PullRequestLinks,
    OutputDetail,
    Notifications,
    ClearTranscriptCache,
    Theme,
    FontScale,
    Copilot,
    RepositoryAccess,
    GitHubWrites,
    ProviderList,
    WorkerScope,
    WorkerList,
    FleetActions,
    FleetDevices,
    WorkerConnect,
    WorkerSignIn,
    AboutHeader,
    AboutVersion,
    AboutPlatform,
    AboutProtocol,
    AboutLink(usize),
}

/// The settings sidebar width on desktop/tablet layouts; phone layouts use a
/// single-column section switcher instead of a permanent side rail.
fn settings_sidebar_width() -> Pixels {
    px(200.)
}

/// One row in a settings group, shared by the desktop `Settings` component and
/// the single-column phone layout so both surfaces stay in sync.
struct PhoneSettingRow {
    title: Option<&'static str>,
    description: Option<String>,
    control: SettingsControl,
}

/// One titled group of settings rows for the single-column phone layout.
struct PhoneSettingGroup {
    title: Option<&'static str>,
    rows: Vec<PhoneSettingRow>,
}

/// The page index of a section, in the order the sidebar lists them.
pub(crate) fn settings_page_index(section: SettingsSection) -> usize {
    SETTINGS_SECTIONS
        .iter()
        .position(|(candidate, _)| *candidate == section)
        .unwrap_or_default()
}

/// The section at a page index, if any.
pub(crate) fn settings_section_at(page_ix: usize) -> Option<SettingsSection> {
    SETTINGS_SECTIONS.get(page_ix).map(|(section, _)| *section)
}

impl LoomView {
    /// Creates the settings layout's state on the first frame and keeps the
    /// view's section in step with the page the layout selects.
    pub(crate) fn ensure_settings_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_state.is_some() {
            return;
        }
        let state = cx.new(|cx| SettingsState::new(window, cx));
        self.settings_state_subscription = Some(cx.observe(&state, |view, state, cx| {
            let page_ix = state.read(cx).selected_index().page_ix;
            if let Some(section) = settings_section_at(page_ix) {
                view.select_settings_section(section, cx);
            }
        }));
        self.settings_state = Some(state);
    }

    pub(crate) fn render_settings_dialog(
        &self,
        section: SettingsSection,
        layout: ResponsiveLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let phone = layout.phone;
        let keyboard_padding = bottom_occlusion(window);
        let body = if phone {
            self.render_phone_settings_page(section, keyboard_padding, cx)
        } else {
            match self.settings_state.clone() {
                Some(state) => {
                    // An opener such as "Providers for this worker" picks the page
                    // by changing the section, and the layout follows. A page picked
                    // in the layout's own list reaches the section through the
                    // observer instead, so a frame drawn before that observer runs
                    // must not push the old section back onto the list.
                    let page_ix = settings_page_index(section);
                    let opened =
                        self.settings_synced_section.replace(Some(section)) != Some(section);
                    if opened && state.read(cx).selected_index().page_ix != page_ix {
                        state.update(cx, |state, cx| {
                            state.set_selected_index(
                                SelectIndex {
                                    page_ix,
                                    group_ix: None,
                                },
                                cx,
                            );
                        });
                    }
                    Settings::new("loom-settings")
                        .state(&state)
                        .with_group_variant(GroupBoxVariant::Outline)
                        .sidebar_width(settings_sidebar_width())
                        .sidebar_size_range(px(112.)..px(320.))
                        .pages(self.settings_pages(cx.entity()))
                        .into_any_element()
                }
                None => div().into_any_element(),
            }
        };

        div()
            .id("settings-dialog")
            .test_support()
            .role(Role::Dialog)
            .aria_label("Settings")
            .occlude()
            .size_full()
            .absolute()
            .top(px(0.))
            .left(px(0.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .window_rounded_conversation()
            .bg(theme::background())
            .text_color(theme::foreground())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_4()
                    .when(!phone, |element| element.px_6().py_3())
                    .when(phone, |element| element.py_2())
                    .border_b_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .id("settings-dialog-title")
                            .test_support()
                            .role(Role::Heading)
                            .aria_level(1)
                            .aria_label("Settings")
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::foreground())
                            .child("Settings"),
                    )
                    .child(
                        header_icon_action(
                            Button::new("close-settings")
                                .icon(Icon::new(IconName::Close))
                                .ghost(),
                            layout,
                        )
                        .accessibility_label("Close settings")
                        .tooltip("Close settings")
                        .on_click(cx.listener(Self::close_settings)),
                    ),
            )
            .when(phone, |dialog| {
                dialog.child(self.render_phone_settings_sections(section, cx))
            })
            .child(
                div()
                    .id("settings-content")
                    .test_support()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .when(!phone, |el| el.pb(keyboard_padding))
                    .child(body),
            )
            .into_any()
    }

    /// Wrapping top section bar for the single-column phone Settings layout.
    fn render_phone_settings_sections(
        &self,
        section: SettingsSection,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let mut section_strip = div()
            .id("settings-phone-sections")
            .test_support()
            .w_full()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(theme::border())
            .bg(theme::surface())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1();
        for (index, (candidate, label)) in SETTINGS_SECTIONS.into_iter().enumerate() {
            let selected = candidate == section;
            section_strip = section_strip.child(
                Button::new(("settings-phone-section", index))
                    .label(label)
                    .accessibility_label(label)
                    .small()
                    .h(px(32.))
                    .when(selected, |button| button.primary())
                    .when(!selected, |button| button.ghost())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.select_settings_section(candidate, cx);
                        if let Some(state) = view.settings_state.clone() {
                            state.update(cx, |state, cx| {
                                state.set_selected_index(
                                    SelectIndex {
                                        page_ix: index,
                                        group_ix: None,
                                    },
                                    cx,
                                );
                            });
                        }
                    })),
            );
        }
        section_strip.into_any_element()
    }

    /// Single-column phone Settings page content: full-width scrollable column
    /// so narrow screens never lose 148px to a permanent sidebar rail.
    fn render_phone_settings_page(
        &self,
        section: SettingsSection,
        keyboard_padding: Pixels,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let groups = self.phone_settings_groups(section);
        let mut page = div()
            .id("settings-phone-page")
            .test_support()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.phone_settings_scroll)
            .px_3()
            .pt_3()
            .pb(px(16.) + keyboard_padding)
            .flex()
            .flex_col()
            .gap_3();
        for group in groups {
            let mut card = settings_card();
            for (row_index, row) in group.rows.into_iter().enumerate() {
                let control = self.settings_control(row.control, cx);
                let row_el = if let Some(title) = row.title {
                    div()
                        .w_full()
                        .px_3()
                        .py_3()
                        .when(row_index > 0, |el| {
                            el.border_t_1().border_color(theme::border())
                        })
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::foreground())
                                        .child(title),
                                )
                                .when_some(row.description, |col, description| {
                                    col.child(
                                        div()
                                            .text_xs()
                                            .text_color(theme::muted())
                                            .child(description),
                                    )
                                }),
                        )
                        .child(div().w_full().min_w(px(0.)).child(control))
                } else {
                    div()
                        .w_full()
                        .px_3()
                        .py_3()
                        .when(row_index > 0, |el| {
                            el.border_t_1().border_color(theme::border())
                        })
                        .min_w(px(0.))
                        .child(control)
                };
                card = card.child(row_el);
            }
            page = page.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when_some(group.title, |col, title| {
                        col.child(settings_section_heading(title))
                    })
                    .child(card),
            );
        }

        page.into_any_element()
    }

    /// Groups and items for one section in the single-column phone layout.
    fn phone_settings_groups(&self, section: SettingsSection) -> Vec<PhoneSettingGroup> {
        let item =
            |title: &'static str, description: &str, control: SettingsControl| PhoneSettingRow {
                title: Some(title),
                description: (!description.is_empty()).then(|| description.to_owned()),
                control,
            };
        let element = |control: SettingsControl| PhoneSettingRow {
            title: None,
            description: None,
            control,
        };
        match section {
            SettingsSection::Agents => {
                let mut worker_rows = Vec::new();
                if self.settings_scope_choices().len() > 1 {
                    worker_rows.push(element(SettingsControl::WorkerScope));
                }
                worker_rows.extend([
                    item(
                        "Parallel project agents",
                        "Maximum delegated agents running at once on this worker",
                        SettingsControl::AgentConcurrency,
                    ),
                    item(
                        "Run queue timeout",
                        "How long a run may wait for a free agent slot on this worker before it is rejected",
                        SettingsControl::RunQueueTimeout,
                    ),
                    item(
                        "Auto-archive completed sub agents",
                        "Archive a delegated agent once its task is done and any code change is integrated",
                        SettingsControl::AutoArchiveAgents,
                    ),
                    item(
                        "Automatic project titles",
                        "Name a project from the work its agent plans, or from its goal; a manual rename stops it",
                        SettingsControl::AutoTitleProjects,
                    ),
                ]);
                vec![
                    PhoneSettingGroup {
                        title: Some("WORKER"),
                        rows: worker_rows,
                    },
                    PhoneSettingGroup {
                        title: Some("SESSIONS"),
                        rows: vec![
                            item(
                                "Auto-approve non-destructive actions",
                                "In Agent and Edit, writes, commands, and network won't prompt",
                                SettingsControl::AutoApprove,
                            ),
                            item(
                                "Ask before destructive actions",
                                "Deletes, pushes, and other irreversible actions prompt first",
                                SettingsControl::AskBeforeDestructive,
                            ),
                            item(
                                "Default model for new sessions",
                                "Used when a session has no model of its own",
                                SettingsControl::DefaultModel,
                            ),
                            item(
                                "Session indicator pulse threshold",
                                "Pulse when CPU usage is above this value",
                                SettingsControl::CpuPulseThreshold,
                            ),
                        ],
                    },
                ]
            }
            SettingsSection::Transcript => vec![
                PhoneSettingGroup {
                    title: None,
                    rows: vec![
                        item(
                            "Output detail",
                            self.output_detail.description(),
                            SettingsControl::OutputDetail,
                        ),
                        item(
                            "Show model reasoning",
                            "Reveal the model's thinking above each answer",
                            SettingsControl::ShowReasoning,
                        ),
                    ],
                },
                PhoneSettingGroup {
                    title: Some("SESSION HEADER"),
                    rows: vec![
                        item(
                            "Session issue links",
                            "Link the related issue above the conversation in the session header",
                            SettingsControl::IssueLinks,
                        ),
                        item(
                            "Session pull request links",
                            "Link the related pull request above the conversation in the session header",
                            SettingsControl::PullRequestLinks,
                        ),
                    ],
                },
                PhoneSettingGroup {
                    title: Some("CACHE"),
                    rows: vec![item(
                        "Cached conversations",
                        "Pages of conversations are kept on this device so reopening one is quick: \
                         up to 64 pages or 8 MiB, for at most 30 days. Clearing them only means \
                         the next open reads from the worker again.",
                        SettingsControl::ClearTranscriptCache,
                    )],
                },
            ],
            SettingsSection::Providers => vec![
                PhoneSettingGroup {
                    title: None,
                    rows: vec![element(SettingsControl::WorkerScope)],
                },
                PhoneSettingGroup {
                    title: Some("GITHUB"),
                    rows: vec![
                        item(
                            "GitHub Copilot",
                            "Lets this worker use GitHub Copilot as a model provider. Separate from \
                             signing in to the worker.",
                            SettingsControl::Copilot,
                        ),
                        item(
                            "GitHub repository access",
                            "Authorize clone, push, and pull requests through the GitHub CLI app on \
                             the worker",
                            SettingsControl::RepositoryAccess,
                        ),
                        item(
                            "Allow GitHub writes and pull requests",
                            "Let the agent push branches and open pull requests with the connected \
                             account",
                            SettingsControl::GitHubWrites,
                        ),
                    ],
                },
                PhoneSettingGroup {
                    title: Some("MODEL PROVIDERS"),
                    rows: vec![element(SettingsControl::ProviderList)],
                },
            ],
            SettingsSection::Workers => vec![
                PhoneSettingGroup {
                    title: Some("CONNECTED WORKERS"),
                    rows: vec![
                        element(SettingsControl::WorkerList),
                        element(SettingsControl::FleetActions),
                        element(SettingsControl::FleetDevices),
                    ],
                },
                PhoneSettingGroup {
                    title: Some("ADD A WORKER"),
                    rows: vec![element(SettingsControl::WorkerConnect)],
                },
                PhoneSettingGroup {
                    title: None,
                    rows: vec![element(SettingsControl::WorkerSignIn)],
                },
            ],
            SettingsSection::Appearance => vec![PhoneSettingGroup {
                title: None,
                rows: vec![
                    item(
                        "Theme",
                        "Follow the system, or choose paper (light) or ink (dark)",
                        SettingsControl::Theme,
                    ),
                    item(
                        "Font size",
                        "Relative to the system display scale",
                        SettingsControl::FontScale,
                    ),
                    item(
                        "Notifications",
                        "Notify when an agent finishes or needs an answer",
                        SettingsControl::Notifications,
                    ),
                ],
            }],
            SettingsSection::About => vec![
                PhoneSettingGroup {
                    title: None,
                    rows: vec![element(SettingsControl::AboutHeader)],
                },
                PhoneSettingGroup {
                    title: Some("THIS BUILD"),
                    rows: vec![
                        item("Version", "", SettingsControl::AboutVersion),
                        item("Platform", "", SettingsControl::AboutPlatform),
                        item("Protocol", "", SettingsControl::AboutProtocol),
                    ],
                },
                PhoneSettingGroup {
                    title: Some("LINKS"),
                    rows: about_links()
                        .into_iter()
                        .enumerate()
                        .map(|(index, link)| {
                            item(
                                link.label,
                                link.url().as_str(),
                                SettingsControl::AboutLink(index),
                            )
                        })
                        .collect(),
                },
            ],
        }
    }

    /// The settings pages, in the order of [`SETTINGS_SECTIONS`].
    fn settings_pages(&self, view: Entity<Self>) -> Vec<SettingPage> {
        let item = |title: &str, description: &str, control: SettingsControl| {
            settings_item(&view, title, description, control)
        };
        let element = |control: SettingsControl| settings_element(&view, control);

        // Naming the worker matters only when there is a choice.
        let mut worker_group = SettingGroup::new().title("Worker");
        if self.settings_scope_choices().len() > 1 {
            worker_group =
                worker_group.item(element(SettingsControl::WorkerScope).keywords(["worker"]));
        }
        let agents = SettingPage::new("Agents")
            .icon(Icon::new(AssetIconName::Bot))
            .resettable(false)
            .group(
                worker_group
                    .item(item(
                        "Parallel project agents",
                        "Maximum delegated agents running at once on this worker",
                        SettingsControl::AgentConcurrency,
                    ))
                    .item(item(
                        "Run queue timeout",
                        "How long a run may wait for a free agent slot on this worker before it is rejected",
                        SettingsControl::RunQueueTimeout,
                    ))
                    .item(item(
                        "Auto-archive completed sub agents",
                        "Archive a delegated agent once its task is done and any code change is integrated",
                        SettingsControl::AutoArchiveAgents,
                    ))
                    .item(item(
                        "Automatic project titles",
                        "Name a project from the work its agent plans, or from its goal; a manual rename stops it",
                        SettingsControl::AutoTitleProjects,
                    )),
            )
            .group(
                SettingGroup::new()
                    .title("Sessions")
                    .item(item(
                        "Auto-approve non-destructive actions",
                        "In Agent and Edit, writes, commands, and network won't prompt",
                        SettingsControl::AutoApprove,
                    ))
                    .item(item(
                        "Ask before destructive actions",
                        "Deletes, pushes, and other irreversible actions prompt first",
                        SettingsControl::AskBeforeDestructive,
                    ))
                    // Model names are long, so the picker sits under its label
                    // instead of squeezing beside it.
                    .item(
                        item(
                            "Default model for new sessions",
                            "Used when a session has no model of its own",
                            SettingsControl::DefaultModel,
                        )
                        .layout(gpui_kit::Axis::Vertical),
                    )
                    .item(item(
                        "Session indicator pulse threshold",
                        "Pulse when CPU usage is above this value",
                        SettingsControl::CpuPulseThreshold,
                    )),
            );

        let transcript = SettingPage::new("Transcript")
            .icon(Icon::new(AssetIconName::MessageSquare))
            .resettable(false)
            .group(
                SettingGroup::new()
                    .item(item(
                        "Output detail",
                        self.output_detail.description(),
                        SettingsControl::OutputDetail,
                    ))
                    .item(item(
                        "Show model reasoning",
                        "Reveal the model's thinking above each answer",
                        SettingsControl::ShowReasoning,
                    )),
            )
            .group(
                SettingGroup::new()
                    .title("Session header")
                    .item(item(
                        "Session issue links",
                        "Link the related issue above the conversation in the session header",
                        SettingsControl::IssueLinks,
                    ))
                    .item(item(
                        "Session pull request links",
                        "Link the related pull request above the conversation in the session header",
                        SettingsControl::PullRequestLinks,
                    )),
            )
            .group(
                SettingGroup::new().title("Cache").item(item(
                    "Cached conversations",
                    "Pages of conversations are kept on this device so reopening one is quick: \
                     up to 64 pages or 8 MiB, for at most 30 days. Clearing them only means \
                     the next open reads from the worker again.",
                    SettingsControl::ClearTranscriptCache,
                )),
            );

        let providers = SettingPage::new("Providers")
            .icon(Icon::new(AssetIconName::Globe))
            .resettable(false)
            .group(
                SettingGroup::new()
                    .item(element(SettingsControl::WorkerScope).keywords(["worker"])),
            )
            .group(
                SettingGroup::new()
                    .title("GitHub")
                    .item(item(
                        "GitHub Copilot",
                        "Lets this worker use GitHub Copilot as a model provider. Separate from \
                         signing in to the worker.",
                        SettingsControl::Copilot,
                    ))
                    .item(item(
                        "GitHub repository access",
                        "Authorize clone, push, and pull requests through the GitHub CLI app on \
                         the worker",
                        SettingsControl::RepositoryAccess,
                    ))
                    .item(item(
                        "Allow GitHub writes and pull requests",
                        "Let the agent push branches and open pull requests with the connected \
                         account",
                        SettingsControl::GitHubWrites,
                    )),
            )
            .group(
                SettingGroup::new().title("Model providers").item(
                    element(SettingsControl::ProviderList)
                        .keywords(["provider", "model", "api key", "openai", "ollama"]),
                ),
            );

        let workers = SettingPage::new("Workers")
            .icon(Icon::new(AssetIconName::Server))
            .resettable(false)
            .group(
                SettingGroup::new()
                    .title("Connected workers")
                    .item(
                        element(SettingsControl::WorkerList).keywords(["worker", "node", "fleet"]),
                    )
                    .item(
                        element(SettingsControl::FleetActions)
                            .keywords(["fleet", "pair", "qr", "join", "enroll", "worker"]),
                    )
                    .item(
                        element(SettingsControl::FleetDevices)
                            .keywords(["fleet", "device", "revoke", "token"]),
                    ),
            )
            .group(
                SettingGroup::new()
                    .title("Add a worker")
                    .item(
                        element(SettingsControl::WorkerConnect)
                            .id(WORKER_CONNECT_SETTING_ID)
                            .keywords(["connect", "url", "ssh", "token"]),
                    )
                    .item(
                        element(SettingsControl::WorkerSignIn)
                            .keywords(["sign in", "github", "account"]),
                    ),
            );

        let appearance = SettingPage::new("Appearance")
            .icon(Icon::new(AssetIconName::Palette))
            .resettable(false)
            .group(
                SettingGroup::new()
                    .item(item(
                        "Theme",
                        "Follow the system, or choose paper (light) or ink (dark)",
                        SettingsControl::Theme,
                    ))
                    .item(item(
                        "Font size",
                        "Relative to the system display scale",
                        SettingsControl::FontScale,
                    ))
                    .item(item(
                        "Notifications",
                        "Notify when an agent finishes or needs an answer",
                        SettingsControl::Notifications,
                    )),
            );

        let mut links = SettingGroup::new().title("Links");
        for (index, link) in about_links().into_iter().enumerate() {
            links = links.item(item(
                link.label,
                link.url().as_str(),
                SettingsControl::AboutLink(index),
            ));
        }
        let about = SettingPage::new("About")
            .icon(Icon::new(AssetIconName::Info))
            .resettable(false)
            .group(SettingGroup::new().item(element(SettingsControl::AboutHeader)))
            .group(
                SettingGroup::new()
                    .title("This build")
                    .item(item("Version", "", SettingsControl::AboutVersion))
                    .item(item("Platform", "", SettingsControl::AboutPlatform))
                    .item(item("Protocol", "", SettingsControl::AboutProtocol)),
            )
            .group(links);

        vec![agents, transcript, providers, workers, appearance, about]
    }

    /// Draws one settings control from the view's current state.
    fn settings_control(
        &self,
        control: SettingsControl,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let connected = self.is_connected();
        // The worker-side values belong to the scoped worker; until its config
        // has loaded they are shown from the home worker and not editable.
        let scoped_config = self.scoped_workspace_config();
        let worker_ready = connected && scoped_config.is_some();
        let worker_config = scoped_config.unwrap_or(&self.workspace_config);
        match control {
            SettingsControl::AutoApprove => Switch::new("session-auto-approve-toggle")
                .checked(self.auto_approve_actions)
                .disabled(!connected || self.session.approval_settings_request_in_flight)
                .accessibility_label("Auto-approve non-destructive actions")
                .on_change(cx.listener(|view, _: &bool, _, cx| {
                    view.toggle_auto_approve_actions(cx);
                }))
                .into_any_element(),
            SettingsControl::AskBeforeDestructive => {
                Switch::new("session-ask-before-destructive-toggle")
                    .checked(self.ask_before_destructive_actions)
                    .disabled(!connected || self.session.approval_settings_request_in_flight)
                    .accessibility_label("Ask before destructive actions")
                    .on_change(cx.listener(|view, _: &bool, _, cx| {
                        view.toggle_ask_before_destructive_actions(cx);
                    }))
                    .into_any_element()
            }
            SettingsControl::DefaultModel => {
                let select = self.model_selects.default.select.as_ref().map_or_else(
                    || div().into_any_element(),
                    |state| {
                        Select::new(state)
                            .id("default-model-select")
                            .w_full()
                            .small()
                            .accessibility_label("Default model for new sessions")
                            .placeholder("No configured models are available")
                            .search_placeholder("Search models")
                            .into_any_element()
                    },
                );
                div()
                    .w_full()
                    .max_w(px(420.))
                    .child(select)
                    .into_any_element()
            }
            SettingsControl::CpuPulseThreshold => {
                let threshold = self.workspace_config.cpu_pulse_threshold_percent;
                settings_stepper(
                    "cpu-pulse-threshold-value",
                    Button::new("cpu-pulse-threshold-decrease")
                        .label("-")
                        .accessibility_label("Decrease session indicator pulse threshold")
                        .small()
                        .disabled(!connected || threshold == 0)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.adjust_cpu_pulse_threshold(-1, cx);
                        })),
                    format!("{}%", threshold.min(100)),
                    Button::new("cpu-pulse-threshold-increase")
                        .label("+")
                        .accessibility_label("Increase session indicator pulse threshold")
                        .small()
                        .disabled(!connected || threshold >= 100)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.adjust_cpu_pulse_threshold(1, cx);
                        })),
                )
                .into_any_element()
            }
            SettingsControl::AgentConcurrency => {
                let concurrency = worker_config.project_agent_concurrency;
                settings_stepper(
                    "project-agent-concurrency-value",
                    Button::new("project-agent-concurrency-decrease")
                        .label("-")
                        .accessibility_label("Decrease parallel project agents")
                        .small()
                        .disabled(
                            !worker_ready
                                || concurrency <= loom_protocol::MIN_PROJECT_AGENT_CONCURRENCY,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.adjust_project_agent_concurrency(-1, cx);
                        })),
                    concurrency.to_string(),
                    Button::new("project-agent-concurrency-increase")
                        .label("+")
                        .accessibility_label("Increase parallel project agents")
                        .small()
                        .disabled(
                            !worker_ready
                                || concurrency >= loom_protocol::MAX_PROJECT_AGENT_CONCURRENCY,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.adjust_project_agent_concurrency(1, cx);
                        })),
                )
                .into_any_element()
            }
            SettingsControl::RunQueueTimeout => {
                let timeout = worker_config.run_admission_timeout_secs;
                settings_stepper(
                    "run-admission-timeout-value",
                    Button::new("run-admission-timeout-decrease")
                        .label("-")
                        .accessibility_label("Decrease run queue timeout")
                        .small()
                        .disabled(
                            !worker_ready
                                || timeout <= loom_protocol::MIN_RUN_ADMISSION_TIMEOUT_SECS,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.adjust_run_admission_timeout(-5, cx);
                        })),
                    format!("{} min", timeout / 60),
                    Button::new("run-admission-timeout-increase")
                        .label("+")
                        .accessibility_label("Increase run queue timeout")
                        .small()
                        .disabled(
                            !worker_ready
                                || timeout >= loom_protocol::MAX_RUN_ADMISSION_TIMEOUT_SECS,
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.adjust_run_admission_timeout(5, cx);
                        })),
                )
                .into_any_element()
            }
            SettingsControl::AutoArchiveAgents => {
                Switch::new("auto-archive-completed-agents-toggle")
                    .checked(worker_config.auto_archive_completed_agents)
                    .disabled(!worker_ready)
                    .accessibility_label("Auto-archive completed sub agents")
                    .on_change(cx.listener(|view, checked: &bool, _, cx| {
                        view.set_auto_archive_completed_agents(*checked, cx);
                    }))
                    .into_any_element()
            }
            SettingsControl::AutoTitleProjects => Switch::new("auto-title-projects-toggle")
                .checked(worker_config.auto_title_projects)
                .disabled(!worker_ready)
                .accessibility_label("Automatic project titles")
                .on_change(cx.listener(|view, checked: &bool, _, cx| {
                    view.set_auto_title_projects(*checked, cx);
                }))
                .into_any_element(),
            SettingsControl::ShowReasoning => Switch::new("show-reasoning-toggle")
                .checked(self.show_reasoning)
                .accessibility_label("Show model reasoning")
                .on_change(cx.listener(|view, _: &bool, _, cx| {
                    view.toggle_show_reasoning(cx);
                }))
                .into_any_element(),
            SettingsControl::IssueLinks => Switch::new("show-issue-references-toggle")
                .checked(self.show_issue_references)
                .accessibility_label("Session issue links")
                .on_change(cx.listener(|view, checked: &bool, _, cx| {
                    view.set_show_issue_references(*checked, cx);
                }))
                .into_any_element(),
            SettingsControl::PullRequestLinks => Switch::new("show-pull-request-references-toggle")
                .checked(self.show_pull_request_references)
                .accessibility_label("Session pull request links")
                .on_change(cx.listener(|view, checked: &bool, _, cx| {
                    view.set_show_pull_request_references(*checked, cx);
                }))
                .into_any_element(),
            SettingsControl::OutputDetail => settings_choice_container(
                OutputDetail::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(index, detail)| {
                        settings_choice_chip(
                            ("output-detail", index),
                            detail.label(),
                            detail == self.output_detail,
                            cx.listener(move |view, _, _, cx| {
                                view.set_output_detail(detail, cx);
                            }),
                        )
                        .into_any_element()
                    })
                    .collect(),
            )
            .into_any_element(),
            SettingsControl::Notifications => Switch::new("notifications-toggle")
                .checked(self.notifications)
                .accessibility_label("Notifications")
                .on_change(cx.listener(|view, checked: &bool, _, cx| {
                    view.set_notifications(*checked, cx);
                }))
                .into_any_element(),
            SettingsControl::ClearTranscriptCache => Button::new("clear-transcript-cache")
                .label("Clear cache")
                .small()
                .on_click(cx.listener(|view, _, _, cx| view.clear_transcript_cache(cx)))
                .into_any_element(),
            SettingsControl::Theme => settings_choice_container(
                ThemeChoice::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        settings_choice_chip(
                            ("theme-choice", index),
                            choice.label(),
                            choice == self.theme_choice,
                            cx.listener(move |view, _, window, cx| {
                                view.select_theme(choice, window, cx);
                            }),
                        )
                        .into_any_element()
                    })
                    .collect(),
            )
            .into_any_element(),
            SettingsControl::FontScale => {
                let value = format!("{}%", self.font_scale_percent);
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("font-scale-decrease")
                            .label("-")
                            .accessibility_label("Decrease font size")
                            .small()
                            .disabled(self.font_scale_percent <= MIN_FONT_SCALE_PERCENT)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.adjust_font_scale(-FONT_SCALE_STEP_PERCENT, window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("font-scale-value")
                            .test_support()
                            .role(Role::Label)
                            .aria_value(value.clone())
                            .w(px(52.))
                            .text_center()
                            .text_sm()
                            .child(value),
                    )
                    .child(
                        Button::new("font-scale-increase")
                            .label("+")
                            .accessibility_label("Increase font size")
                            .small()
                            .disabled(self.font_scale_percent >= MAX_FONT_SCALE_PERCENT)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.adjust_font_scale(FONT_SCALE_STEP_PERCENT, window, cx);
                            })),
                    )
                    .child(
                        Button::new("font-scale-reset")
                            .label("Reset")
                            .accessibility_label("Reset font size")
                            .ghost()
                            .small()
                            .disabled(self.font_scale_percent == DEFAULT_FONT_SCALE_PERCENT)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.set_font_scale_percent(DEFAULT_FONT_SCALE_PERCENT, window, cx);
                            })),
                    )
                    .into_any_element()
            }
            SettingsControl::Copilot => div()
                .id("settings-github-copilot-title")
                .test_support()
                .aria_label("GitHub Copilot")
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(settings_status_pill(
                    if self.github_connected {
                        "connected"
                    } else {
                        "not connected"
                    },
                    self.github_connected,
                ))
                .when(self.login_enabled, |element| {
                    element.child(
                        Button::new("connect-github-account")
                            .label(if self.github_connected {
                                "Reconnect Copilot"
                            } else {
                                "Sign in to Copilot"
                            })
                            .small()
                            .on_click(cx.listener(Self::toggle_github_login)),
                    )
                })
                .into_any_element(),
            SettingsControl::RepositoryAccess => div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(settings_status_pill(
                    if self.github_repository_connected {
                        "authorized"
                    } else {
                        "not authorized"
                    },
                    self.github_repository_connected,
                ))
                .when(self.login_enabled, |element| {
                    element.child(
                        Button::new("connect-github-repository")
                            .label(if self.github_repository_connected {
                                "Re-authorize repository"
                            } else {
                                "Authorize repository"
                            })
                            .small()
                            .on_click(cx.listener(Self::authorize_github_repository)),
                    )
                })
                .into_any_element(),
            SettingsControl::GitHubWrites => Switch::new("github-write-access-toggle")
                .checked(self.github_write_access)
                .disabled(!self.github_repository_connected)
                .accessibility_label("Allow GitHub writes and pull requests")
                .on_change(cx.listener(|view, checked: &bool, _, cx| {
                    view.toggle_github_write_access(*checked, cx);
                }))
                .into_any_element(),
            SettingsControl::WorkerScope => {
                // GitHub access, providers and the worker's own settings are
                // configured on one worker at a
                // time, so every connected worker is offered here and the one in
                // scope is marked, instead of only the default being reachable.
                let scoped = self
                    .providers_node_id
                    .clone()
                    .unwrap_or_else(|| self.default_backend_node_id.clone());
                let choices = self.settings_scope_choices();
                let node_name = self
                    .node_names
                    .get(&scoped)
                    .map_or("this worker", String::as_str);
                div()
                    .id("settings-providers-worker")
                    .test_support()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::muted())
                            .child(format!("Configured on {node_name}")),
                    )
                    .when(choices.len() > 1, |element| {
                        element.child(div().flex().flex_wrap().gap_2().children(
                            choices.into_iter().map(|(id, node_id, name)| {
                                let selected = node_id == scoped;
                                Button::new(format!("settings-worker-{id}"))
                                    .label(name.clone())
                                    .accessibility_label(format!("Configure {name}"))
                                    .small()
                                    .when(selected, |button| button.primary())
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.select_settings_node(node_id.clone(), cx)
                                    }))
                            }),
                        ))
                    })
                    .into_any_element()
            }
            SettingsControl::ProviderList => self.render_providers(cx),
            SettingsControl::WorkerList => self.render_settings_worker_list(cx),
            SettingsControl::FleetActions => self.render_settings_fleet_actions(cx),
            SettingsControl::FleetDevices => self.render_settings_fleet_devices(cx),
            SettingsControl::WorkerConnect => self.render_settings_worker_connect(cx),
            SettingsControl::WorkerSignIn => self.render_worker_sign_in_row(cx).into_any_element(),
            SettingsControl::AboutHeader => {
                let subtitle = about_backend_label(
                    self.demo_workspace,
                    self.browser_client,
                    self.backend_endpoint.as_deref(),
                );
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .py_4()
                    .child(
                        div()
                            .text_lg()
                            .text_color(theme::foreground())
                            .child("Loom"),
                    )
                    .child(
                        div()
                            .id("about-subtitle")
                            .test_support()
                            .text_sm()
                            .text_color(theme::muted())
                            .child(subtitle),
                    )
                    .into_any_element()
            }
            SettingsControl::AboutVersion => about_value(
                "about-version",
                about_version_label(about_build_version(), about_git_revision()),
                theme::muted(),
            )
            .into_any_element(),
            SettingsControl::AboutPlatform => about_value(
                "about-platform",
                about_platform_label(
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                    self.browser_client,
                ),
                theme::muted(),
            )
            .into_any_element(),
            SettingsControl::AboutProtocol => {
                let protocol =
                    about_protocol(CURRENT_PROTOCOL_VERSION, self.server_protocol_version);
                let color = if protocol.mismatch {
                    theme::warning()
                } else {
                    theme::muted()
                };
                about_value("about-protocol", protocol.text, color).into_any_element()
            }
            SettingsControl::AboutLink(index) => {
                let Some(link) = about_links().into_iter().nth(index) else {
                    return div().into_any_element();
                };
                let url = link.url();
                let label = link.label;
                Button::new(link.id)
                    .label("Open")
                    .ghost()
                    .small()
                    .accessibility_label(format!("Open {label}"))
                    .tooltip(format!("Open {label}"))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Err(error) = open_external_url(&url) {
                            view.record_status(format!(
                                "Could not open {label} ({url}): {error}. The URL is shown above and can be copied."
                            ));
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            }
        }
    }

    /// The workers this client is connected to, one row each.
    fn render_settings_worker_list(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let mut list = div().w_full().flex().flex_col();
        if self.worker_nodes.is_empty() {
            let empty_message = "No worker connected. Add one below to load your sessions.";
            list = list.child(
                div()
                    .id("worker-nodes-empty")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(empty_message)
                    .py_1()
                    .text_sm()
                    .text_color(theme::muted())
                    .child(empty_message),
            );
        }
        list = list.children(self.worker_nodes.iter().enumerate().map(|(index, node)| {
            let id = node.id;
            let status = &node.status;
            let node_id = status.node_id.clone();
            let display_name = worker_node_display_name(node);
            let fleet_worker_id = self.fleet.state.as_ref().and_then(|fleet| {
                let active_count = fleet.active_workers().count();
                if active_count <= 1 {
                    return None;
                }
                if node.is_local {
                    return self.fleet.local_worker_id;
                }
                let node_url = node.url.as_deref()?;
                fleet
                    .active_workers()
                    .find(|w| w.endpoints.iter().any(|ep| ep.url == node_url))
                    .map(|w| w.worker_id)
            });
            let online = node.connection_state == WorkerConnectionState::Connected && status.online;
            let connection_label = match node.connection_state {
                WorkerConnectionState::Disconnected => "not connected",
                WorkerConnectionState::Connecting => "connecting",
                WorkerConnectionState::Connected if status.online => "connected · online",
                WorkerConnectionState::Connected => "connected · offline",
                WorkerConnectionState::Failed => "connection failed",
            };
            let status_heading = format!("{display_name} · {connection_label}");
            let resource_summary = format_worker_node_resources(&status.resources);
            let identity_summary = format!("Reported as {}", node.status.name);
            let failed = node.connection_state == WorkerConnectionState::Failed;
            div()
                .id(format!("worker-node-row-{id}"))
                .test_support()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .py_2()
                .when(index > 0, |element| {
                    element.border_t_1().border_color(theme::border())
                })
                .child(
                    div()
                        .w(px(8.))
                        .h(px(8.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(if online {
                            theme::success()
                        } else {
                            theme::muted()
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(160.))
                        .overflow_hidden()
                        .child(
                            div()
                                .id(format!("worker-node-status-{id}"))
                                .test_support()
                                .role(Role::Label)
                                .aria_label(status_heading.clone())
                                .text_sm()
                                .text_color(theme::foreground())
                                .child(status_heading),
                        )
                        .child(
                            div()
                                .id(format!("worker-node-resources-{id}"))
                                .test_support()
                                .role(Role::Label)
                                .aria_label(resource_summary.clone())
                                .text_xs()
                                .text_color(theme::muted())
                                .child(resource_summary),
                        )
                        .child(
                            div()
                                .id(format!("worker-node-identity-{id}"))
                                .test_support()
                                .role(Role::Label)
                                .aria_label(identity_summary.clone())
                                .text_xs()
                                .text_color(theme::muted())
                                .child(identity_summary),
                        )
                        .when_some(node.connection_detail.as_deref(), |element, detail| {
                            element.child(
                                div()
                                    .id(format!("worker-node-detail-{id}"))
                                    .test_support()
                                    .role(if failed { Role::Alert } else { Role::Status })
                                    .aria_label(detail.to_owned())
                                    .mt_1()
                                    .text_xs()
                                    .text_color(if failed {
                                        theme::danger()
                                    } else {
                                        theme::warning()
                                    })
                                    .child(detail.to_owned()),
                            )
                        }),
                )
                .when(self.node_backends.contains_key(&node_id), |element| {
                    element.child(
                        Button::new(format!("worker-node-providers-{id}"))
                            .label("Providers")
                            .accessibility_label(format!("Providers for {display_name}"))
                            .small()
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.open_providers_for_node(node_id.clone(), cx)
                            })),
                    )
                })
                .when(
                    self.node_backends.contains_key(&node.status.node_id)
                        && (!node.is_local || node.remote_startup),
                    |element| {
                        element.child(
                            Button::new(format!("worker-node-phone-{id}"))
                                .label("Phone")
                                .accessibility_label(format!("Connect a phone to {display_name}"))
                                .small()
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.open_phone_pairing(id, cx)
                                })),
                        )
                    },
                )
                .when_some(fleet_worker_id, |element, worker_id| {
                    element.child(
                        Button::new(format!("retire-fleet-worker-{id}"))
                            .label("Retire")
                            .accessibility_label(format!("Retire {display_name} from fleet"))
                            .ghost()
                            .small()
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.retire_fleet_worker(worker_id, cx)
                            })),
                    )
                })
                // The worker a browser page started with can be removed too:
                // otherwise a page whose worker is gone has no way to forget it.
                .when(
                    !node.is_local || self.startup_worker_removable(),
                    |element| {
                        element.child(
                            Button::new(format!("remove-worker-node-{id}"))
                                .label("Remove")
                                .accessibility_label(format!("Remove {display_name}"))
                                .ghost()
                                .small()
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.remove_worker_node(id, cx)
                                })),
                        )
                    },
                )
        }));
        list.into_any_element()
    }

    /// Fleet-wide actions: 1-scan QR device pairing, one-time worker join
    /// command generation, and any post-retirement secret rotation reminder.
    fn render_settings_fleet_actions(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let connected = self.is_connected() && !self.demo_workspace;
        div()
            .id("fleet-actions-section")
            .test_support()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("fleet-pair-device-btn")
                            .label("Pair a device (QR)")
                            .accessibility_label("Pair a device with a QR code")
                            .small()
                            .disabled(!connected)
                            .on_click(
                                cx.listener(|view, _, _, cx| view.open_fleet_device_pairing(cx)),
                            ),
                    )
                    .child(
                        Button::new("fleet-generate-join-btn")
                            .label("Generate worker join command")
                            .accessibility_label("Generate a one-time worker join command")
                            .small()
                            .disabled(!connected)
                            .on_click(
                                cx.listener(|view, _, _, cx| view.generate_worker_join_command(cx)),
                            ),
                    ),
            )
            .when_some(self.fleet.join_command.as_deref(), |element, command| {
                element.child(
                    div()
                        .id("fleet-join-command-box")
                        .test_support()
                        .w_full()
                        .p_2()
                        .rounded_md()
                        .bg(crate::theme::surface())
                        .border_1()
                        .border_color(crate::theme::border())
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_family(mono_font())
                                .text_color(crate::theme::foreground())
                                .child(command.to_owned()),
                        )
                        .child(
                            div().flex().justify_end().child(
                                Button::new("fleet-copy-join-btn")
                                    .label("Copy command")
                                    .small()
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.copy_worker_join_command(cx)
                                    })),
                            ),
                        ),
                )
            })
            .when_some(self.fleet.retire_notice.as_deref(), |element, notice| {
                element.child(
                    div()
                        .id("fleet-retire-notice")
                        .test_support()
                        .role(Role::Alert)
                        .aria_label(notice.to_owned())
                        .p_2()
                        .rounded_md()
                        .bg(crate::theme::warning_surface())
                        .border_1()
                        .border_color(crate::theme::warning())
                        .text_xs()
                        .text_color(crate::theme::warning())
                        .child(notice.to_owned()),
                )
            })
            .into_any_element()
    }

    /// Enrolled fleet devices with one-click fleet-wide revocation.
    fn render_settings_fleet_devices(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let active_devices: Vec<&loom_core::DeviceRecord> = self
            .fleet
            .devices
            .iter()
            .filter(|device| device.revoked_at.is_none())
            .collect();
        if active_devices.is_empty() {
            return div().id("fleet-devices-empty").into_any_element();
        }
        div()
            .id("fleet-devices-list")
            .test_support()
            .w_full()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(theme::muted())
                    .child("Enrolled devices"),
            )
            .children(active_devices.into_iter().map(|device| {
                let device_id = device.device_id;
                let name = device.name.clone();
                let role_label = match device.role {
                    loom_core::DeviceRole::Operator => "operator",
                    loom_core::DeviceRole::Participant { .. } => "participant",
                };
                div()
                    .id(format!("fleet-device-row-{device_id}"))
                    .test_support()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .py_1()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::foreground())
                            .child(format!("{name} ({role_label})")),
                    )
                    .child(
                        Button::new(format!("revoke-fleet-device-{device_id}"))
                            .label("Revoke")
                            .accessibility_label(format!("Revoke {name}"))
                            .ghost()
                            .small()
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.revoke_fleet_device(device_id, cx)
                            })),
                    )
            }))
            .into_any_element()
    }

    /// The form that reaches another worker by URL, or installs one over SSH.
    fn render_settings_worker_connect(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let connect_hint = if cfg!(target_family = "wasm") {
            "Enter a ws:// or wss:// worker URL, or pair this browser via a QR link from \
             an existing fleet client. Leave the access token empty to sign in with GitHub."
        } else {
            "Enter a ws:// or wss:// worker URL, or ssh://user@host to deploy and join a \
             new worker into your fleet over SSH. Leave the access token empty to sign in \
             with GitHub."
        };
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .when_some(self.browser_startup_error.as_deref(), |element, error| {
                element.child(
                    div()
                        .id("worker-browser-startup-error")
                        .test_support()
                        .role(Role::Alert)
                        .aria_label(error.to_owned())
                        .text_xs()
                        .text_color(theme::danger())
                        .child(error.to_owned()),
                )
            })
            .child(
                div()
                    .id("worker-connect-form")
                    .test_support()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when_some(self.node_input_state.as_ref(), |form, url_input| {
                        form.child(focusable_input(
                            url_input,
                            KitInput::new(url_input)
                                .id("worker-node-url-input")
                                .aria_label("Worker URL")
                                .small(),
                        ))
                    })
                    .when_some(self.node_token_input_state.as_ref(), |form, token_input| {
                        form.child(focusable_input(
                            token_input,
                            KitInput::new(token_input)
                                .id("worker-node-token-input")
                                .aria_label("Access token (optional)")
                                .content_type(InputContentType::Password)
                                .small(),
                        ))
                    })
                    .child(
                        div().flex().justify_end().child(
                            Button::new("connect-worker-node")
                                .label("Connect")
                                .primary()
                                .small()
                                .on_click(
                                    cx.listener(|view, _, _, cx| view.connect_worker_node(cx)),
                                ),
                        ),
                    )
                    .when_some(self.worker_connect_error.as_deref(), |form, error| {
                        form.child(
                            div()
                                .id("worker-connect-error")
                                .test_support()
                                .role(Role::Alert)
                                .aria_label(error.to_owned())
                                .text_xs()
                                .text_color(theme::danger())
                                .child(error.to_owned()),
                        )
                    }),
            )
            .child(
                div()
                    .id("worker-connect-hint")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(connect_hint)
                    .text_xs()
                    .text_color(theme::muted())
                    .child(connect_hint),
            )
            .into_any_element()
    }
}

/// A titled, described settings row whose control the view draws.
fn settings_item(
    view: &Entity<LoomView>,
    title: &str,
    description: &str,
    control: SettingsControl,
) -> SettingItem {
    let view = view.clone();
    let item = SettingItem::new(
        title.to_owned(),
        SettingField::render(move |_options, _window, cx| {
            view.update(cx, |view, cx| view.settings_control(control, cx))
        }),
    );
    if description.is_empty() {
        item
    } else {
        item.description(description.to_owned())
    }
}

/// A row that is a whole custom element, such as a list of workers. It has no
/// title of its own, so it matches a search through its keywords.
fn settings_element(view: &Entity<LoomView>, control: SettingsControl) -> SettingItem {
    let view = view.clone();
    SettingItem::render(move |_options, _window, cx| {
        view.update(cx, |view, cx| view.settings_control(control, cx))
    })
}
