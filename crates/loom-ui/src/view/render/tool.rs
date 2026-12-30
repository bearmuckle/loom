use super::*;
use gpui_kit::base::Button as ChoiceButton;
use gpui_kit::relative;

impl LoomView {
    pub(crate) fn render_assistant_turn(
        &self,
        turn: &AssistantTurn,
        index: usize,
        layout: ResponsiveLayout,
        parent: &Entity<LoomView>,
    ) -> gpui_kit::AnyElement {
        // The reply follows its prompt directly, so the speaker is a quiet
        // label rather than a colored marker competing with the text.
        let role = div().flex().items_center().gap_2().child(
            div()
                .id(("timeline-speaker", index))
                .test_support()
                .role(Role::Label)
                .aria_value("Agent")
                .text_xs()
                .text_color(theme::muted())
                .child("Agent"),
        );
        let mut body = div().px_3().py_3().flex().flex_col().gap_2().child(role);

        // Every reasoning part in the response is gathered into one disclosure
        // at the top of the agent entry, so a tool-using model that thinks
        // before each call still reads as a single turn. Low hides reasoning
        // entirely, like tool activity; High starts the disclosure expanded.
        let reasoning = turn
            .parts
            .iter()
            .enumerate()
            .filter_map(|(part_index, part)| match part {
                AssistantPart::Reasoning(text) if !text.trim().is_empty() => {
                    Some((part_index, text.as_str()))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        if self.output_detail.shows_activity() && self.show_reasoning && !reasoning.is_empty() {
            let first_part_index = reasoning[0].0;
            let key = tool_element_id(index, first_part_index);
            let combined = reasoning
                .iter()
                .map(|(_, text)| text.trim())
                .collect::<Vec<_>>()
                .join("\n\n");
            body = body.child(Self::render_reasoning(
                index,
                first_part_index,
                &combined,
                disclosure_expanded(
                    &self.session.expanded_reasoning,
                    &key,
                    self.output_detail.expands_activity(),
                ),
                layout,
                parent,
            ));
        }

        let mut part_index = 0;
        while part_index < turn.parts.len() {
            match &turn.parts[part_index] {
                AssistantPart::Reasoning(_) => {
                    part_index += 1;
                }
                AssistantPart::Text(text) => {
                    if !text.trim().is_empty() {
                        let mut display = text.clone();
                        if turn.streaming && part_index + 1 == turn.parts.len() {
                            display.push('▮');
                        }
                        // The wrapper carries the part's id so a transcript test
                        // can tell which parts a detail level renders.
                        body = body.child(
                            div()
                                .id(("assistant-text", tool_element_id(index, part_index)))
                                .test_support()
                                .w_full()
                                .child(render_timeline_text(
                                    format!("transcript-assistant-{index}-{part_index}"),
                                    display,
                                    theme::foreground(),
                                )),
                        );
                    }
                    part_index += 1;
                }
                // An `ask_user` call is a question for the user to answer, not
                // tool activity, so it renders as its own component.
                AssistantPart::Tool(part) if part.name == ASK_USER_TOOL => {
                    body = body
                        .child(self.render_agent_question(part, index, part_index, layout, parent));
                    part_index += 1;
                }
                AssistantPart::Tool(_) => {
                    // All tool calls in a response collapse behind one usage
                    // summary line; expanding it reveals the existing per-tool
                    // presentation. Reasoning between calls is gathered at the
                    // top of the entry, so it does not split the run.
                    let mut end = part_index + 1;
                    while end < turn.parts.len() {
                        match &turn.parts[end] {
                            // A question is presented on its own, so it neither
                            // joins the run nor counts as one of its tools.
                            AssistantPart::Tool(part) if part.name == ASK_USER_TOOL => break,
                            AssistantPart::Tool(_) | AssistantPart::Reasoning(_) => end += 1,
                            _ => break,
                        }
                    }
                    let parts = &turn.parts[part_index..end];
                    // Low hides the agent's work, except for a run blocked on the
                    // user: its usage block holds the approval control, so it
                    // stays reachable at every level. A question is not part of
                    // this block, so it never hides with the work.
                    if self.output_detail.shows_activity()
                        || tool_needs_attention(&run_tool_parts(parts))
                    {
                        body = body.child(
                            self.render_tool_usage(parts, index, part_index, layout, parent),
                        );
                    }
                    part_index = end;
                }
                AssistantPart::Evidence(links) => {
                    body = body.child(Self::render_evidence(links, index, part_index));
                    part_index += 1;
                }
            }
        }
        let last_is_text = matches!(
            turn.parts.last(),
            Some(AssistantPart::Text(text)) if !text.trim().is_empty()
        );
        if turn.streaming && !last_is_text {
            body = body.child(streaming_caret(index));
        }
        body.into_any()
    }

    /// The gathered reasoning disclosure for one agent entry. The caller
    /// concatenates every reasoning part; the disclosure is keyed by the first
    /// reasoning part so its expansion state survives re-renders.
    fn render_reasoning(
        index: usize,
        first_part_index: usize,
        text: &str,
        expanded: bool,
        layout: ResponsiveLayout,
        parent: &Entity<LoomView>,
    ) -> gpui_kit::AnyElement {
        let key = tool_element_id(index, first_part_index);
        let parent_for_toggle = parent.clone();
        let mut block = div()
            .id(("reasoning", key))
            .test_support()
            .flex()
            .flex_col()
            .ml_1()
            .pl_3()
            .border_l_1()
            .border_color(theme::border())
            .child(
                Button::new(("reasoning-header", key))
                    .ghost()
                    .when(layout.touch, |button| button.min_h(px(40.)))
                    .when(!layout.touch, |button| button.small())
                    .w_full()
                    .accessibility_label("Reasoning")
                    .on_click(move |_, _, cx| {
                        parent_for_toggle.update(cx, |this, cx| {
                            this.set_reasoning_expanded(key, !expanded, cx)
                        });
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .child(disclosure_chevron(expanded, theme::muted()))
                            .child(div().text_color(theme::muted()).child("Reasoning"))
                            .when(!expanded, |element| {
                                element.child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .truncate()
                                        .text_color(theme::muted())
                                        .child(reasoning_preview(text)),
                                )
                            }),
                    ),
            );
        if expanded {
            // The wrapper carries the body's id so a transcript test can tell
            // whether the disclosure was open without clicking.
            block = block.child(
                div()
                    .id(("reasoning-body", key))
                    .test_support()
                    .mt_1()
                    .child(render_timeline_text(
                        format!("transcript-reasoning-{index}-{first_part_index}"),
                        text.to_owned(),
                        theme::muted(),
                    )),
            );
        }
        block.into_any()
    }

    /// One collapsed line for a run of tool calls, summarizing the tools by type
    /// and invocation count. Expanding it shows the existing per-tool
    /// presentation. A run that is blocked on an approval or an input decision
    /// opens automatically so the control stays reachable, and the High output
    /// detail level opens it because the level says so. Both are display
    /// defaults rather than a lock: a click records the user's own choice, which
    /// wins over them.
    pub(crate) fn render_tool_usage(
        &self,
        parts: &[AssistantPart],
        index: usize,
        first_part_index: usize,
        layout: ResponsiveLayout,
        parent: &Entity<LoomView>,
    ) -> gpui_kit::AnyElement {
        let tools = run_tool_parts(parts);
        if tools.is_empty() {
            return div().into_any();
        }
        let status = tool_group_status(&tools);
        let status_color = match status {
            ToolPartStatus::Failed => theme::danger(),
            ToolPartStatus::Denied => theme::warning(),
            ToolPartStatus::Running => theme::accent(),
            ToolPartStatus::Queued | ToolPartStatus::Cancelled => theme::muted(),
            ToolPartStatus::Completed
            | ToolPartStatus::AwaitingApproval
            | ToolPartStatus::AwaitingInput => theme::success(),
        };
        let status_label = status.label();
        let key = tool_element_id(index, first_part_index);
        let expanded = disclosure_expanded(
            &self.session.expanded_tool_usage,
            &key,
            tool_needs_attention(&tools) || self.output_detail.expands_activity(),
        );
        let total_ms = tools.iter().filter_map(|tool| tool.elapsed_ms).sum::<u64>();
        let duration = (total_ms > 0).then(|| format_duration(total_ms));
        let summary = tool_usage_summary(&tools);
        let notes = tool_outcome_notes(&tools, status);
        let accessibility_notes = notes
            .iter()
            .map(|(_, note)| format!(", {note}"))
            .collect::<String>();
        let parent_for_toggle = parent.clone();
        let mut block = div()
            .id(("tool-usage", key))
            .test_support()
            .w_full()
            .ml_1()
            .pl_3()
            .border_l_1()
            .border_color(theme::border())
            .flex()
            .flex_col()
            .child(
                Button::new(("tool-usage-header", key))
                    .ghost()
                    .when(layout.touch, |button| button.min_h(px(40.)))
                    .when(!layout.touch, |button| button.small())
                    .w_full()
                    .accessibility_label(format!(
                        "Tools used: {summary}, {status_label}{accessibility_notes}"
                    ))
                    .on_click(move |_, _, cx| {
                        parent_for_toggle.update(cx, |this, cx| {
                            this.set_tool_usage_expanded(key, !expanded, cx)
                        });
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            // A dot on the hairline marks the run, colored by
                            // its outcome, instead of a tool icon per row.
                            .child(
                                div()
                                    .w(px(7.))
                                    .h(px(7.))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(status_color),
                            )
                            .child(disclosure_chevron(expanded, theme::muted()))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_color(theme::muted())
                                    .child(summary),
                            )
                            .child(div().text_color(status_color).child(status_label))
                            .children(notes.into_iter().map(outcome_note))
                            .when_some(duration, |element, duration| {
                                element.child(div().text_color(theme::muted()).child(duration))
                            }),
                    ),
            );
        if expanded {
            block = block.child(div().mt_1().flex().flex_col().child(self.render_tool_run(
                parts,
                index,
                first_part_index,
                layout,
                parent,
            )));
        }
        block.into_any()
    }

    /// The per-tool presentation shown once the usage summary is expanded:
    /// same-kind runs of at least `TOOL_GROUP_THRESHOLD` collapse into one group
    /// row, everything else renders as an individual block, keeping the order in
    /// which the calls arrived.
    pub(crate) fn render_tool_run(
        &self,
        parts: &[AssistantPart],
        index: usize,
        first_part_index: usize,
        layout: ResponsiveLayout,
        parent: &Entity<LoomView>,
    ) -> gpui_kit::AnyElement {
        let mut run = div().flex().flex_col();
        let mut cursor = 0;
        while cursor < parts.len() {
            let Some(AssistantPart::Tool(part)) = parts.get(cursor) else {
                cursor += 1;
                continue;
            };
            let mut end = cursor + 1;
            while end < parts.len() {
                match &parts[end] {
                    AssistantPart::Tool(next) if next.name == part.name => end += 1,
                    _ => break,
                }
            }
            if end - cursor >= TOOL_GROUP_THRESHOLD {
                run = run.child(self.render_tool_group(
                    &parts[cursor..end],
                    index,
                    first_part_index + cursor,
                    layout,
                    parent,
                ));
            } else {
                for offset in cursor..end {
                    if let Some(AssistantPart::Tool(part)) = parts.get(offset) {
                        run = run.child(self.render_tool_part(
                            part,
                            index,
                            first_part_index + offset,
                            layout,
                            parent,
                        ));
                    }
                }
            }
            cursor = end;
        }
        run.into_any()
    }

    /// One collapsed row for a run of same-kind tool calls, expandable to the
    /// individual blocks.
    pub(crate) fn render_tool_group(
        &self,
        parts: &[AssistantPart],
        index: usize,
        first_part_index: usize,
        layout: ResponsiveLayout,
        parent: &Entity<LoomView>,
    ) -> gpui_kit::AnyElement {
        let tools = run_tool_parts(parts);
        let Some(first) = tools.first() else {
            return div().into_any();
        };
        let status = tool_group_status(&tools);
        let status_color = match status {
            ToolPartStatus::Failed => theme::danger(),
            ToolPartStatus::Denied => theme::warning(),
            ToolPartStatus::Running => theme::accent(),
            ToolPartStatus::Queued | ToolPartStatus::Cancelled => theme::muted(),
            ToolPartStatus::Completed
            | ToolPartStatus::AwaitingApproval
            | ToolPartStatus::AwaitingInput => theme::success(),
        };
        let status_label = status.label();
        let key = tool_element_id(index, first_part_index);
        // A group starts collapsed like the summary above it; only a call that
        // needs the user opens it, so a running group does not flicker open and
        // shut as each call settles. The High output detail level also opens it
        // because the level says so. Both are display defaults rather than a
        // lock: a click records the user's own choice, which wins over them.
        let expanded = disclosure_expanded(
            &self.session.expanded_tool_groups,
            &key,
            tool_needs_attention(&tools) || self.output_detail.expands_activity(),
        );
        let total_ms = tools.iter().filter_map(|tool| tool.elapsed_ms).sum::<u64>();
        let duration = (total_ms > 0).then(|| format_duration(total_ms));
        let label = tool_group_label(&first.name, tools.len());
        let notes = tool_outcome_notes(&tools, status);
        let accessibility_notes = notes
            .iter()
            .map(|(_, note)| format!(", {note}"))
            .collect::<String>();
        let parent_for_toggle = parent.clone();
        let mut group = div()
            .id(("tool-group", key))
            .test_support()
            .w_full()
            .ml_1()
            .pl_3()
            .border_l_1()
            .border_color(theme::border())
            .flex()
            .flex_col()
            .child(
                Button::new(("tool-group-header", key))
                    .ghost()
                    .when(layout.touch, |button| button.min_h(px(40.)))
                    .when(!layout.touch, |button| button.small())
                    .w_full()
                    .accessibility_label(format!("{label}, {status_label}{accessibility_notes}"))
                    .on_click(move |_, _, cx| {
                        parent_for_toggle.update(cx, |this, cx| {
                            this.set_tool_group_expanded(key, !expanded, cx)
                        });
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .child(
                                Icon::new(tool_icon(&first.name))
                                    .size_4()
                                    .flex_shrink_0()
                                    .text_color(status_color),
                            )
                            .child(disclosure_chevron(expanded, theme::muted()))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_color(theme::foreground())
                                    .child(label),
                            )
                            .child(div().text_color(status_color).child(status_label))
                            .children(notes.into_iter().map(outcome_note))
                            .when_some(duration, |element, duration| {
                                element.child(div().text_color(theme::muted()).child(duration))
                            }),
                    ),
            );
        if expanded {
            for offset in first_part_index..(first_part_index + tools.len()) {
                if let Some(AssistantPart::Tool(part)) = parts.get(offset - first_part_index) {
                    group = group.child(self.render_tool_part(part, index, offset, layout, parent));
                }
            }
        }
        group.into_any()
    }

    pub(crate) fn render_evidence(
        links: &[EvidenceText],
        index: usize,
        part_index: usize,
    ) -> gpui_kit::AnyElement {
        let mut list = div().flex().flex_col().gap_1().pt_1();
        for (link_index, link) in links.iter().enumerate() {
            let uri = link.uri.clone();
            let label = if link.label.trim().is_empty() {
                link.uri.clone()
            } else {
                link.label.clone()
            };
            list = list.child(
                Button::new((
                    "evidence",
                    ((index as u64) << 32) | ((part_index as u64) << 16) | link_index as u64,
                ))
                .ghost()
                .small()
                .accessibility_label(format!("Open evidence: {label}"))
                .on_click(move |_, _, _| {
                    let _ = open_external_url(&uri);
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .text_color(theme::accent())
                        .child(
                            Icon::new(AssetIconName::ExternalLink)
                                .size_3()
                                .text_color(theme::accent()),
                        )
                        .child(label),
                ),
            );
        }
        list.into_any()
    }

    pub(crate) fn render_tool_part(
        &self,
        part: &ToolPart,
        index: usize,
        part_index: usize,
        layout: ResponsiveLayout,
        parent: &Entity<LoomView>,
    ) -> gpui_kit::AnyElement {
        let part = self.detailed_tool_part(part);
        let part = part.as_ref();
        let status_color = match part.status {
            ToolPartStatus::Failed => theme::danger(),
            ToolPartStatus::Denied => theme::warning(),
            ToolPartStatus::Completed => theme::success(),
            ToolPartStatus::AwaitingApproval | ToolPartStatus::AwaitingInput => theme::warning(),
            ToolPartStatus::Running => theme::accent(),
            ToolPartStatus::Queued | ToolPartStatus::Cancelled => theme::muted(),
        };
        let duration = part.elapsed_ms.map(format_duration);
        // Active and approval-gated work starts open; finished successes collapse
        // so the transcript stays scannable. A failure is collapsed too, and a
        // block with nothing to reveal has no disclosure control at all. The
        // High output detail level opens every block because the level says so.
        // Every one of those is a display default rather than a lock: a click
        // records the user's own choice, which wins over them.
        let expandable = tool_has_body(part);
        let expanded = expandable
            && disclosure_expanded(
                &self.session.expanded_tools,
                &part.id,
                self.output_detail.expands_activity()
                    || matches!(
                        part.status,
                        ToolPartStatus::Running
                            | ToolPartStatus::AwaitingApproval
                            | ToolPartStatus::AwaitingInput
                    ),
            );
        let call_id = part.id;
        let parent_for_toggle = parent.clone();
        let awaiting = part.status == ToolPartStatus::AwaitingApproval
            && self.session_run_presentation().has_pending_approval
            && self
                .pending_approval
                .as_ref()
                .is_some_and(|call| call.id == part.id);
        let patch_summary = part.output.as_deref().and_then(syntax::patch_summary);
        let mut block = div()
            .id(("tool", tool_element_id(index, part_index)))
            .test_support()
            .w_full()
            .ml_1()
            .pl_3()
            .border_l_1()
            .border_color(theme::border())
            .flex()
            .flex_col()
            .child(
                Button::new(("tool-header", tool_element_id(index, part_index)))
                    .ghost()
                    .when(layout.touch, |button| button.min_h(px(40.)))
                    .when(!layout.touch, |button| button.small())
                    .w_full()
                    .accessibility_label(tool_header_accessible_name(part))
                    .on_click(move |_, _, cx| {
                        if expandable {
                            parent_for_toggle.update(cx, |this, cx| {
                                this.set_tool_expanded(call_id, !expanded, cx)
                            });
                        }
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .child(
                                Icon::new(tool_icon(&part.name))
                                    .size_4()
                                    .flex_shrink_0()
                                    .text_color(status_color),
                            )
                            .child(
                                div()
                                    .w(px(12.))
                                    .flex_shrink_0()
                                    .text_color(theme::muted())
                                    .when(expandable, |element| {
                                        element.child(disclosure_chevron(expanded, theme::muted()))
                                    }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .font_family(mono_font())
                                    .text_color(theme::foreground())
                                    .child(tool_display_title(part)),
                            )
                            // A decide call is Jev, the read-only decision
                            // model, so the row says so even when collapsed:
                            // otherwise it reads as an ordinary tool call.
                            .when(part.name == DECIDE_TOOL, |element| {
                                element.child(jev_badge((
                                    "jev-badge",
                                    tool_element_id(index, part_index),
                                )))
                            })
                            .when_some(patch_summary, |element, summary| {
                                element.child(
                                    div()
                                        .font_family(mono_font())
                                        .text_color(theme::muted())
                                        .child(summary),
                                )
                            })
                            .child(div().text_color(status_color).child(part.status.label()))
                            .when_some(duration, |element, duration| {
                                element.child(div().text_color(theme::muted()).child(duration))
                            }),
                    ),
            );
        if let Some(reason) = tool_failure_reason(part) {
            // The reason is the point of the row, so it is always visible
            // instead of sitting behind the disclosure that holds the whole
            // output.
            block = block.child(
                div()
                    .id(("tool-failure-note", tool_element_id(index, part_index)))
                    .test_support()
                    .role(Role::Label)
                    .aria_value(reason.clone())
                    .ml(px(20.))
                    .pt_1()
                    .text_xs()
                    .text_color(theme::danger())
                    .aria_label(reason.clone())
                    .child(reason),
            );
        }
        if let Some(note) = tool_policy_note(part) {
            // The decision is the point of the row, so the action kind and the
            // reason are always visible instead of sitting behind a disclosure.
            block = block.child(
                div()
                    .id(("tool-policy-note", tool_element_id(index, part_index)))
                    .test_support()
                    .role(Role::Label)
                    .aria_value(note.clone())
                    .ml(px(20.))
                    .pt_1()
                    .text_xs()
                    .text_color(theme::warning())
                    .aria_label(note.clone())
                    .child(note),
            );
        }
        if expanded {
            if let Some(detail) = tool_display_detail(part) {
                block = block.child(
                    div()
                        .ml(px(20.))
                        .pt_1()
                        .font_family(mono_font())
                        .text_size(gpui_kit::rems(mono_size() / BASE_FONT_SIZE))
                        .text_color(theme::muted())
                        .child(detail),
                );
            }
            if tool_shows_output(part) {
                let output = part.output.as_deref().unwrap_or_default();
                let output_id = tool_element_id(index, part_index);
                block = block.child(
                    div()
                        .ml(px(20.))
                        .mt_1()
                        .w_full()
                        .min_w(px(0.))
                        .border_l_1()
                        .border_color(theme::border())
                        .pl_2()
                        .text_color(theme::muted())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .py_1()
                                .child(
                                    div()
                                        .font_family(mono_font())
                                        .text_xs()
                                        .text_color(theme::muted())
                                        .child(tool_output_language(part).label()),
                                )
                                .child(
                                    Button::new(("copy-tool-output", output_id))
                                        .icon(Icon::new(AssetIconName::Copy))
                                        .ghost()
                                        .xsmall()
                                        .accessibility_label("Copy tool output")
                                        .tooltip("Copy output")
                                        .on_click({
                                            let output = output.to_owned();
                                            move |_, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    output.clone(),
                                                ));
                                            }
                                        }),
                                ),
                        )
                        .child(render_tool_output(("tool-output", output_id), part)),
                );
            }
        }
        if awaiting && !self.approval_request_in_flight && self.session_permissions().can_act {
            let parent_for_approve = parent.clone();
            let parent_for_reject = parent.clone();
            block = block.child(
                div()
                    .ml(px(20.))
                    .mt_1()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new(("approve-tool", tool_element_id(index, part_index)))
                            .label("Approve")
                            .success()
                            .when(layout.touch, |button| button.h(layout.control_size()))
                            .when(!layout.touch, |button| button.small())
                            .on_click(move |_, _, cx| {
                                parent_for_approve
                                    .update(cx, |this, cx| this.approve_pending_action(cx));
                            }),
                    )
                    .child(
                        Button::new(("reject-tool", tool_element_id(index, part_index)))
                            .label("Reject")
                            .danger()
                            .when(layout.touch, |button| button.h(layout.control_size()))
                            .when(!layout.touch, |button| button.small())
                            .on_click(move |_, _, cx| {
                                parent_for_reject
                                    .update(cx, |this, cx| this.reject_pending_action(cx));
                            }),
                    ),
            );
        } else if awaiting && self.approval_request_in_flight {
            block = block.child(
                div()
                    .ml(px(20.))
                    .mt_1()
                    .text_xs()
                    .text_color(theme::muted())
                    .child("Submitting approval..."),
            );
        }
        block.into_any()
    }

    pub(crate) fn render_timeline_item(
        &self,
        item: &TimelineItem,
        index: usize,
        layout: ResponsiveLayout,
        parent: &Entity<LoomView>,
    ) -> gpui_kit::AnyElement {
        match item {
            // A prompt is told apart from the reply by its container, not by
            // type size: a tinted card with an accent edge and an accent
            // speaker label, set in the same text size as the agent's reply.
            TimelineItem::User(text) => {
                // In a shared session the sender is named with their role, so
                // a direction reads "Name · Role -> Agent" rather than "You".
                let speaker = timeline::user_message_speaker(text, &self.collaboration);
                let accent = theme::accent();
                let tint = gpui_kit::Rgba { a: 0.09, ..accent };
                div()
                    .w_full()
                    .mt_4()
                    .mb_1()
                    .px_3()
                    .py_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded_md()
                    .bg(tint)
                    .border_l_2()
                    .border_color(accent)
                    .child(
                        div()
                            .id(("timeline-speaker", index))
                            .test_support()
                            .role(Role::Label)
                            .aria_value(speaker.clone())
                            .text_xs()
                            .text_color(accent)
                            .child(speaker),
                    )
                    .child(render_timeline_text(
                        format!("transcript-user-{index}"),
                        text.clone(),
                        theme::foreground(),
                    ))
                    .into_any()
            }
            TimelineItem::Assistant(turn) => {
                self.render_assistant_turn(turn, index, layout, parent)
            }
            TimelineItem::Collaboration(entry) => render_collaboration_entry(entry, index),
            TimelineItem::System(note) => {
                let (surface, accent) = match note.tone {
                    SystemTone::Error => (theme::surface(), theme::danger()),
                    SystemTone::Neutral => (theme::control(), theme::muted()),
                };
                let text_color = match note.tone {
                    SystemTone::Error => theme::foreground(),
                    SystemTone::Neutral => theme::muted(),
                };
                let mut card = div()
                    .id(("system-note", index))
                    .test_support()
                    .px_3()
                    .py_2()
                    .rounded_sm()
                    .bg(surface)
                    .text_color(text_color);
                if let Some(heading) = &note.heading {
                    card = card.child(
                        div()
                            .id(("timeline-speaker", index))
                            .test_support()
                            .role(Role::Label)
                            .aria_value(heading.clone())
                            .text_xs()
                            .text_color(accent)
                            .child(heading.clone()),
                    );
                }
                card = card.child(render_timeline_text(
                    format!("timeline-system-{index}"),
                    note.text.clone(),
                    text_color,
                ));
                if note.retryable {
                    card = card.child(
                        div()
                            .id(("system-note-retry", index))
                            .test_support()
                            .role(Role::Label)
                            .aria_value("Retry by sending another message.")
                            .mt_1()
                            .text_xs()
                            .text_color(accent)
                            // The note has no control to offer, so it names the
                            // one that does instead of promising a retry the
                            // user cannot start from here.
                            .child("Retry by sending another message."),
                    );
                }
                card.into_any()
            }
        }
    }

    /// The agent's clarification question, rendered as its own component instead
    /// of a row of tool activity.
    ///
    /// The question is the point of the entry, so it is never behind a
    /// disclosure: the whole text wraps to the available width and stays
    /// readable at phone sizes. A question that offers choices answers with one
    /// click, and an open question keeps the free-text route through the
    /// composer, which is where a typed answer is written. Each choice wraps
    /// like the question does, so a long option reads in full instead of being
    /// cut to its first line. The question comes from the call that asked it, so
    /// the prompt and its choices read the same when the run asks them, after a
    /// reload, and in history.
    fn render_agent_question(
        &self,
        part: &ToolPart,
        index: usize,
        part_index: usize,
        layout: ResponsiveLayout,
        parent: &Entity<LoomView>,
    ) -> gpui_kit::AnyElement {
        let Some(question) = self.question_for(part) else {
            return div().into_any();
        };
        let key = tool_element_id(index, part_index);
        // Only the question the run is still waiting on can be answered: the
        // choices of an answered question stay as a record of what it offered,
        // so they are shut instead of silently sending a stale answer.
        let open =
            self.session_run_presentation().has_pending_input && self.session_permissions().can_act;
        let mut card = div()
            .id(("agent-question", key))
            .test_support()
            .w_full()
            .min_w(px(0.))
            .px_4()
            .py_3()
            .rounded_md()
            .bg(theme::info_surface())
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .id(("agent-question-heading", key))
                    .test_support()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .child(div().w(px(3.)).h(px(13.)).rounded_full().bg(theme::info()))
                    .child(div().text_color(theme::info()).child("Agent asks")),
            )
            .child(
                // One wrapping text element, so the question reads in full
                // instead of being clipped at a fixed width.
                div()
                    .id(("agent-question-text", key))
                    .test_support()
                    .role(Role::Label)
                    .aria_value(question.prompt.clone())
                    .w_full()
                    .min_w(px(0.))
                    .aria_label(question.prompt.clone())
                    .text_sm()
                    .text_color(theme::info())
                    .child(question.prompt.clone()),
            );
        if !question.choices.is_empty() {
            let mut list = div().w_full().min_w(px(0.)).flex().flex_col().gap_2();
            for (choice_index, choice) in question.choices.iter().enumerate() {
                let answer = choice.clone();
                let parent_for_choice = parent.clone();
                let choice_id = question_choice_id(index, part_index, choice_index);
                // A choice carries the answer, so its whole text has to read in
                // the row: a one-line button clipped a long option into an
                // ellipsis. The base button keeps the interaction, focus,
                // keyboard activation and disabled behavior, while this row
                // supplies wrapping text and the padding around it.
                let mut button = ChoiceButton::new(("agent-question-choice", choice_id))
                    .accessibility_label(format!("Answer the agent question with {answer}"))
                    .disabled(!open)
                    .w_full()
                    .min_w(px(0.))
                    // The row grows past the minimum once the text wraps.
                    .min_h(layout.control_size())
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    // Every color comes from the active semantic theme palette.
                    .border_color(if open {
                        theme::info().alpha(0.45)
                    } else {
                        theme::border()
                    })
                    .bg(theme::info_surface())
                    .line_height(relative(1.25))
                    .text_sm()
                    .text_color(if open { theme::info() } else { theme::muted() })
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.))
                            .flex()
                            .items_start()
                            .gap_3()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(18.))
                                    .text_xs()
                                    .text_color(theme::info())
                                    .child(format!("{}", choice_index + 1)),
                            )
                            .child(
                                div()
                                    .id(("agent-question-choice-text", choice_id))
                                    .test_support()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_left()
                                    .child(choice.clone()),
                            ),
                    )
                    .on_click(move |_, _, cx| {
                        // The chosen text is the answer, so it is sent as one
                        // instead of being typed into the composer first.
                        let answer = answer.clone();
                        parent_for_choice.update(cx, |view, cx| {
                            view.answer_question(answer, cx);
                        });
                    });
                if open {
                    button = button
                        .cursor_pointer()
                        .hover(|row| row.bg(theme::control_hover()))
                        // Keyboard focus lands on the row rather than on a
                        // single line of text, so the whole choice shows it.
                        .focus(|row| row.border_color(theme::info()));
                }
                list = list.child(button);
            }
            card = card.child(list);
        }
        if open {
            let parent_for_answer = parent.clone();
            card = card.child(
                Button::new(("agent-question-answer", key))
                    .label(if question.choices.is_empty() {
                        "Answer"
                    } else {
                        "Answer in your own words"
                    })
                    .small()
                    .accessibility_label("Answer the agent question")
                    .when(layout.phone, |button| {
                        button.h(layout.control_size()).w_full()
                    })
                    .on_click(move |_, window, cx| {
                        parent_for_answer.update(cx, |view, cx| view.focus_composer(window, cx));
                    }),
            );
        }
        card.into_any()
    }

    pub(crate) fn timeline_entity(&mut self, cx: &mut Context<Self>) -> Entity<TimelineView> {
        if let Some(timeline_view) = &self.timeline_view {
            return timeline_view.clone();
        }

        let parent = cx.entity();
        let timeline_view = cx.new(|cx| {
            let scroller = cx.new(|cx| TimelineScrollerState::new(0, cx));
            TimelineView::new(parent, scroller)
        });
        self.timeline_view = Some(timeline_view.clone());
        timeline_view
    }

    /// The single line that carries run progress: the Loom mark, state,
    /// elapsed, and the interrupt hint. Run state lives here instead of the
    /// session header.
    pub(crate) fn render_run_status(&self, layout: ResponsiveLayout) -> gpui_kit::Div {
        let presentation = self.session_run_presentation();
        let mut row = div()
            .flex()
            .items_center()
            .gap_2()
            .mb_2()
            .min_h(px(16.))
            .text_xs();
        if presentation.show_mark {
            row = row.child(loom_mark(presentation.status_color));
        }
        row = row.child(
            div()
                .id("run-status-label")
                .test_support()
                .aria_label(presentation.status_label)
                .text_color(presentation.status_color)
                .child(presentation.status_label),
        );
        // A failed run names the reason it failed next to the state label,
        // so the status row describes the failure instead of only labeling
        // it. The reason is presentation state from the active run's
        // snapshot; no other state adds one.
        if presentation.run_state == Some(AgentRunState::Failed)
            && let Some(reason) = run_failure_reason(
                self.matched_active_run()
                    .and_then(|run| run.summary.as_deref()),
            )
        {
            row = row.child(
                div()
                    .id("run-failure-reason")
                    .test_support()
                    .text_color(presentation.status_color)
                    .child(reason),
            );
        }
        if let Some(elapsed) = presentation.elapsed_ms.map(format_duration) {
            row = row.child(
                div()
                    .id("run-status-elapsed")
                    .test_support()
                    .aria_label(elapsed.clone())
                    .font_family(mono_font())
                    .text_color(theme::muted())
                    .child(elapsed),
            );
        }
        row = row.child(div().flex_1());
        if presentation.show_interrupt_hint && !layout.phone {
            row = row.child(
                div()
                    .id("run-status-interrupt-hint")
                    .test_support()
                    .aria_label("esc to interrupt")
                    .text_color(theme::muted())
                    .child("esc to interrupt"),
            );
        }
        row
    }
}

/// The colour of a collapsed run's outcome note: a policy denial is amber like
/// the denied row, and an operational failure is the failure red.
fn outcome_note_color(condition: ToolPartStatus) -> Rgba {
    match condition {
        ToolPartStatus::Denied => theme::warning(),
        _ => theme::danger(),
    }
}

/// One note appended to a collapsed run's aggregate status.
fn outcome_note((condition, note): (ToolPartStatus, String)) -> gpui_kit::AnyElement {
    div()
        .text_color(outcome_note_color(condition))
        .child(note)
        .into_any()
}

/// An attributed history entry that is not a message to the agent.
///
/// Peer chat sits on a soft surface with a "Peer chat · not sent to the agent"
/// label, so it never reads as an agent turn or as a prompt, which have no
/// surface of their own. Run control and access changes are a compact
/// attributed line.
fn render_collaboration_entry(
    entry: &loom_core::CollaborationEntry,
    index: usize,
) -> gpui_kit::AnyElement {
    let heading = crate::collaboration::entry_heading(entry);
    let text = crate::collaboration::entry_text(entry);
    if matches!(
        entry.kind,
        loom_core::CollaborationEntryKind::PeerMessage { .. }
    ) {
        return div()
            .id(("peer-chat", index))
            .test_support()
            .w_full()
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(theme::surface())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id(("timeline-speaker", index))
                                    .test_support()
                                    .role(Role::Label)
                                    .aria_value(heading.clone())
                                    .text_xs()
                                    .text_color(theme::foreground())
                                    .child(heading),
                            )
                            .child(
                                div()
                                    .id(("peer-chat-disclaimer", index))
                                    .test_support()
                                    .role(Role::Label)
                                    .aria_value("Peer chat · not sent to the agent")
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .child("Peer chat · not sent to the agent"),
                            ),
                    )
                    .child(div().mt_1().child(render_timeline_text(
                        format!("transcript-peer-{index}"),
                        text,
                        theme::foreground(),
                    ))),
            )
            .into_any();
    }
    div()
        .id(("collaboration-entry", index))
        .test_support()
        .px_3()
        .py_1()
        .flex()
        .items_center()
        .gap_2()
        .text_xs()
        .child(
            div()
                .id(("timeline-speaker", index))
                .test_support()
                .role(Role::Label)
                .aria_value(heading.clone())
                .text_color(theme::accent())
                .child(heading),
        )
        .child(
            div()
                .id(("collaboration-entry-text", index))
                .test_support()
                .role(Role::Label)
                .aria_value(text.clone())
                .text_color(theme::muted())
                .child(text),
        )
        .into_any()
}

/// The accessible name of a tool row's header button.
///
/// The button's own name is what screen readers announce for the row; the
/// badge inside it is flattened into the button and its own label is not
/// exposed, so a decide row names Jev here.
pub(crate) fn tool_header_accessible_name(part: &ToolPart) -> String {
    let name = format!("{}: {}", part.title, part.status.label());
    if part.name == DECIDE_TOOL {
        format!("{name} (Jev decision model)")
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AssistantPart;
    use loom_core::{ActivityId, RunId, Timestamp, ToolCallId};
    use loom_model::{MessageRole, ModelMessage, ToolCall};
    use loom_protocol::{
        AgentActivityData, AgentActivityKind, AgentActivityRecord, AgentActivityStatus, ToolResult,
    };

    /// A decide call the per-run budget refused is a failed tool result; the
    /// restored row must read as failed, not done, even though the transcript
    /// message for the result carries no success flag.
    #[test]
    fn a_refused_decide_call_renders_as_failed() {
        let refusal = "the decide budget of 1 calls per run is used up; decide without Jev";
        let call = ToolCall {
            id: ToolCallId::new(),
            name: DECIDE_TOOL.to_owned(),
            arguments: serde_json::json!({"state": "s", "questions": []}),
        };
        let mut asked = ModelMessage::new(MessageRole::Assistant, "");
        asked.tool_calls = vec![call.clone()];
        let mut answer = ModelMessage::new(MessageRole::Tool, refusal);
        answer.tool_call_id = Some(call.id);
        answer.name = Some(DECIDE_TOOL.to_owned());
        let activity = AgentActivityRecord {
            id: ActivityId::new(),
            run_id: RunId::new(),
            timeline_ordinal: 1,
            parent_id: None,
            step_id: None,
            kind: AgentActivityKind::ToolCall,
            status: AgentActivityStatus::Failed,
            started_at: Timestamp::from_unix_millis(0),
            completed_at: Some(Timestamp::from_unix_millis(0)),
            elapsed_ms: Some(0),
            data: AgentActivityData::ToolCall {
                call: call.clone(),
                result: Some(ToolResult {
                    tool_call_id: call.id,
                    name: call.name.clone(),
                    success: false,
                    output: refusal.to_owned(),
                }),
            },
        };
        let timeline =
            timeline_items_from_messages(vec![(0, 0, asked), (1, 2, answer)], vec![activity]);
        let part = timeline
            .iter()
            .find_map(|item| match item {
                TimelineItem::Assistant(turn) => turn.parts.iter().find_map(|part| match part {
                    AssistantPart::Tool(tool) if tool.id == call.id => Some(tool.clone()),
                    _ => None,
                }),
                _ => None,
            })
            .expect("the decide row is on the timeline");
        assert_eq!(part.status, ToolPartStatus::Failed);
        let name = tool_header_accessible_name(&part);
        assert!(name.contains("failed"), "{name}");
        assert!(!name.contains("done"), "{name}");
    }
}
