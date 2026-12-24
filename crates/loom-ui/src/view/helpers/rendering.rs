use super::*;

pub(crate) fn tool_element_id(index: usize, part_index: usize) -> u64 {
    ((index as u64) << 32) | part_index as u64
}

/// The element id of one choice of a question, kept clear of the id the question
/// itself and its other parts carry so each choice is its own target.
pub(crate) fn question_choice_id(index: usize, part_index: usize, choice_index: usize) -> u64 {
    ((index as u64) << 48) | ((part_index as u64) << 16) | choice_index as u64
}

pub(crate) fn reasoning_preview(text: &str) -> String {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut preview = normalized.chars().take(96).collect::<String>();
    if normalized.chars().count() > 96 {
        preview.push('…');
    }
    preview
}

pub(crate) fn streaming_caret(index: usize) -> gpui_kit::AnyElement {
    div()
        .w(px(9.))
        .h(px(16.))
        .rounded_sm()
        .bg(theme::accent())
        .with_animation(
            ("assistant-streaming", index),
            Animation::new(Duration::from_millis(900))
                .repeat_synced()
                .with_max_fps(12.),
            |element, progress| element.opacity(0.2 + 0.8 * (1. - progress)),
        )
        .into_any()
}

pub(crate) fn assistant_turn_matches(
    timeline: &[TimelineItem],
    predicate: impl Fn(&AssistantPart) -> bool,
) -> bool {
    timeline.iter().any(
        |item| matches!(item, TimelineItem::Assistant(turn) if turn.parts.iter().any(&predicate)),
    )
}

pub(crate) fn render_timeline_text(
    id: String,
    text: String,
    color: gpui_kit::Rgba,
) -> gpui_kit::AnyElement {
    render_timeline_text_at(id, text, color, CONVERSATION_FONT_SIZE)
}

/// Transcript text at a given size in pixels.
pub(crate) fn render_timeline_text_at(
    id: String,
    text: String,
    color: gpui_kit::Rgba,
    size: f32,
) -> gpui_kit::AnyElement {
    let has_markdown = text.lines().any(|line| {
        let line = line.trim_start();
        (line.starts_with('#')
            && line
                .strip_prefix('#')
                .is_some_and(|rest| rest.trim_start_matches('#').starts_with(' ')))
            || line.starts_with("- ")
            || line.starts_with("* ")
            || line.starts_with("+ ")
            || line.starts_with("> ")
            || line.starts_with("```")
            || line.starts_with("~~~")
            || line.starts_with("1. ")
    }) || text.contains("**")
        || text.contains("__")
        || text.contains('`')
        || text.contains("~~")
        || text.contains("![")
        || text.contains("](");

    if !has_markdown {
        // TextView owns the copy/select-all key handlers as well as the
        // selection participant. SelectableText alone only paints and tracks
        // the selection; it does not install clipboard actions.
        TextView::markdown(id, text)
            .selectable(true)
            .w_full()
            .text_size(gpui_kit::rems(size / BASE_FONT_SIZE))
            .text_color(color)
            .into_any()
    } else {
        TextView::markdown(id, text)
            .style(
                gpui_kit::component::text::TextViewStyle::default().inline_code(HighlightStyle {
                    background_color: Some(theme::control().alpha(0.).into()),
                    ..Default::default()
                }),
            )
            .selectable(true)
            .w_full()
            .text_size(gpui_kit::rems(size / BASE_FONT_SIZE))
            .text_color(color)
            .into_any()
    }
}

/// A monospace code block with a line-number gutter and horizontal scrolling.
pub(crate) fn render_code_block(
    id: impl Into<gpui_kit::ElementId>,
    code: &str,
    language: Language,
    numbered: bool,
) -> gpui_kit::AnyElement {
    let spans = syntax::highlight(code, language);
    let mut lines = code.split('\n').collect::<Vec<_>>();
    if lines.len() > 1 && lines.last() == Some(&"") {
        lines.pop();
    }
    let mut column = div()
        .id(id)
        .w_full()
        .flex()
        .flex_col()
        .font_family(mono_font())
        .text_size(gpui_kit::rems(mono_size() / BASE_FONT_SIZE))
        .overflow_x_scroll();
    let mut offset = 0usize;
    for (index, line) in lines.iter().enumerate() {
        let line_start = offset;
        let line_end = line_start + line.len();
        let highlights = syntax::line_highlights(&spans, line_start..line_end);
        let mut row = div().flex().flex_row().items_start().whitespace_nowrap();
        if numbered {
            row = row.child(
                div()
                    .w(px(34.))
                    .flex_shrink_0()
                    .pr_2()
                    .text_right()
                    .text_color(theme::muted())
                    .child(format!("{}", index + 1)),
            );
        }
        column =
            column.child(row.child(StyledText::new(line.to_string()).with_highlights(highlights)));
        offset = line_end + 1;
    }
    column.into_any()
}

/// A diff rendered as colored, monospace lines.
pub(crate) fn render_patch_block(
    id: impl Into<gpui_kit::ElementId>,
    patch: &str,
) -> gpui_kit::AnyElement {
    let mut column = div()
        .id(id)
        .w_full()
        .flex()
        .flex_col()
        .font_family(mono_font())
        .text_size(gpui_kit::rems(mono_size() / BASE_FONT_SIZE))
        .overflow_x_scroll();
    for line in patch.split('\n') {
        let (background, foreground) = syntax::diff_line_style(syntax::classify_diff_line(line));
        column = column.child(
            div()
                .px_1()
                .whitespace_nowrap()
                .when_some(background, |element, background| element.bg(background))
                .text_color(foreground)
                .child(line.to_string()),
        );
    }
    column.into_any()
}

/// Picks a language for a tool result from its name and argument hint.
pub(crate) fn tool_output_language(part: &ToolPart) -> Language {
    match part.name.as_str() {
        "run_command" => Language::Bash,
        "glob" | "search_text" | "web_search" => Language::Text,
        _ => {
            let hint = part.detail.as_deref().unwrap_or(&part.title);
            let language = Language::from_path(hint);
            if language == Language::Text {
                Language::from_hint(&part.name)
            } else {
                language
            }
        }
    }
}

/// The chevron for a collapsible row: pointing down when expanded and right
/// when collapsed.
///
/// Drawn as an SVG icon rather than the Unicode down-arrowhead/angle glyphs
/// those rows used to show. The browser build has no system font fallback for
/// geometric symbols, and the bundled faces do not cover the down-arrowhead,
/// so the browser client rendered it blank.
pub(crate) fn disclosure_chevron(expanded: bool, color: Rgba) -> Icon {
    Icon::new(if expanded {
        AssetIconName::ChevronDown
    } else {
        AssetIconName::ChevronRight
    })
    .size_3()
    .flex_shrink_0()
    .text_color(color)
}
