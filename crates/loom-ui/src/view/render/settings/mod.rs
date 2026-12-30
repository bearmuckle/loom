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

mod controls;
mod workers;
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
