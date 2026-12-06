//! Leaf helpers extracted verbatim from `panels.rs` (PM-7A): pure display
//! builders with no socket, runtime, or settings-save dependencies. Call
//! sites in `panels.rs` resolve through the re-exports there; behaviour is
//! unchanged by the move.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, Hsla, SharedString};

use crate::theme::{Accent, Fonts, Radius, Space, Status, Text, Tone, Type, SHELL};
use crate::views::effects::{push_effect, SideEffect};
use crate::views::state::AppState;
use crate::views::widgets::numeric_font;

/// Converts normalized `[0.0, 1.0]` audio level to logarithmic dBFS (`[-60.0, 0.0]`).
pub fn audio_level_dbfs(audio_level: f32) -> f32 {
    let level = audio_level.clamp(0.0, 1.0);
    if level <= 1e-3 {
        -60.0
    } else {
        (20.0 * level.log10()).clamp(-60.0, 0.0)
    }
}

/// Logarithmic dBFS threshold for each of the 16 VU segments:
/// 10 green (-60..-12 dBFS), 4 amber (-12..-3 dBFS), 2 red (> -3 dBFS).
pub fn vu_segment_threshold_db(index: usize) -> f32 {
    if index < 10 {
        -60.0 + (index as f32 + 1.0) * (48.0 / 10.0)
    } else if index < 14 {
        -12.0 + ((index - 10) as f32 + 1.0) * (9.0 / 4.0)
    } else if index == 14 {
        -3.0
    } else {
        -1.0
    }
}

/// Real-time 16-segment logarithmic dBFS audio level meter (10 green / 4 amber / 2 red).
pub fn audio_vu_meter(audio_level: f32, audio_enabled: bool) -> AnyElement {
    let num_segments = 16;
    let db = audio_level_dbfs(audio_level);
    let mut meter = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .w_full()
        .h(px(12.0))
        .p(px(1.0))
        .rounded(px(Radius::SM))
        .bg(SHELL.recessed)
        .border_1()
        .border_color(SHELL.border.alpha(0.5));

    for i in 0..num_segments {
        let threshold_db = vu_segment_threshold_db(i);
        let active = audio_enabled && audio_level > 1e-3 && db >= threshold_db;
        let (lit_color, dim_color) = if i >= 14 {
            (Tone::Danger.dot(), Tone::Danger.dot().alpha(0.18))
        } else if i >= 10 {
            (Tone::Warn.dot(), Tone::Warn.dot().alpha(0.18))
        } else {
            (Tone::Ok.dot(), Tone::Ok.dot().alpha(0.18))
        };
        let seg_color = if active { lit_color } else { dim_color };
        meter = meter.child(div().flex_1().h_full().rounded(px(1.0)).bg(seg_color));
    }
    meter.into_any_element()
}

pub(crate) fn audio_vu_row(
    audio_level: f32,
    audio_enabled: bool,
    label: &'static str,
) -> AnyElement {
    let db = audio_level_dbfs(audio_level);
    let db_label = if !audio_enabled || audio_level <= 1e-3 {
        "-60 dBFS".to_string()
    } else {
        format!("{db:.0} dBFS")
    };

    div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(Space::SM))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .font(Fonts::sans())
                        .text_size(px(Type::TWO_XS))
                        .text_color(Text::MUTED)
                        .child(label),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font(numeric_font(Fonts::MONO))
                        .text_size(px(Type::TWO_XS))
                        .text_color(if audio_enabled && audio_level > 0.02 {
                            Text::PRIMARY
                        } else {
                            Text::MUTED
                        })
                        .child(db_label),
                ),
        )
        .child(audio_vu_meter(audio_level, audio_enabled))
        .into_any_element()
}

/// A modern metric card tile: rounded corners, dark recessed background, subtle border,
/// small label, and large prominent bold numeric value with unit.
pub(crate) fn metric_card_tile(label: &'static str, value: impl Into<SharedString>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .justify_between()
        .rounded(px(Radius::MD))
        .border_1()
        .border_color(SHELL.border)
        .bg(SHELL.recessed)
        .p(px(14.0))
        .gap(px(4.0))
        .child(
            div()
                .font(Fonts::sans())
                .text_size(px(Type::TWO_XS))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(Text::MUTED)
                .child(label),
        )
        .child(
            div()
                .truncate()
                .font(numeric_font(Fonts::DISPLAY))
                .text_size(px(Type::STATUS))
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(Text::PRIMARY)
                .child(value.into()),
        )
        .into_any_element()
}

/// A structured info card container: rounded corners, subtle border, recessed background.
pub(crate) fn info_card(rows: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .rounded(px(Radius::MD))
        .border_1()
        .border_color(SHELL.border)
        .bg(SHELL.recessed)
        .px(px(16.0))
        .py(px(6.0))
        .children(rows)
        .into_any_element()
}

/// A key-value row inside a structured card, with subtle row divider if not last.
pub(crate) fn card_kv_row(
    label: impl Into<SharedString>,
    value_el: AnyElement,
    is_last: bool,
) -> AnyElement {
    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(Space::PAD))
        .py(px(Space::SM))
        .child(
            div()
                .flex_shrink_0()
                .font(Fonts::sans())
                .text_size(px(Type::XS))
                .text_color(Text::MUTED)
                .child(label.into()),
        )
        .child(value_el);

    if !is_last {
        row = row.border_b_1().border_color(SHELL.border.alpha(0.25));
    }

    row.into_any_element()
}

/// Formats a value as text for a card row.
pub(crate) fn card_text_val(text: impl Into<SharedString>, mono: bool) -> AnyElement {
    div()
        .flex_shrink()
        .min_w(px(0.0))
        .truncate()
        .text_right()
        .font(numeric_font(if mono { Fonts::MONO } else { Fonts::SANS }))
        .text_size(px(if mono { Type::XS } else { Type::TWO_SM }))
        .text_color(Text::HEADING)
        .child(text.into())
        .into_any_element()
}

/// Builds an info card from a list of (label, value_element) pairs.
pub(crate) fn info_card_from_rows(rows: Vec<(SharedString, AnyElement)>) -> AnyElement {
    let len = rows.len();
    let row_elements = rows
        .into_iter()
        .enumerate()
        .map(|(idx, (label, val))| card_kv_row(label, val, idx + 1 == len))
        .collect();
    info_card(row_elements)
}

/// A fixed-width level badge with distinct background, border, and text styling.
pub(crate) fn log_level_badge(level: phonecam_protocol::LogLevel) -> AnyElement {
    let (bg, border) = match level {
        phonecam_protocol::LogLevel::Error => {
            (Status::DANGER.alpha(0.15), Status::DANGER.alpha(0.4))
        }
        phonecam_protocol::LogLevel::Warn => (Status::WARN.alpha(0.15), Status::WARN.alpha(0.4)),
        phonecam_protocol::LogLevel::Info => {
            (Accent::DEFAULT.alpha(0.12), Accent::DEFAULT.alpha(0.3))
        }
        phonecam_protocol::LogLevel::Debug => (SHELL.border.alpha(0.2), SHELL.border.alpha(0.4)),
        phonecam_protocol::LogLevel::Trace => (SHELL.border.alpha(0.1), SHELL.border.alpha(0.3)),
    };
    let text = log_level_colour(level);

    div()
        .flex_shrink_0()
        .w(px(46.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(Radius::SM))
        .border_1()
        .border_color(border)
        .bg(bg)
        .py(px(1.0))
        .font(Fonts::mono())
        .text_size(px(Type::TWO_XS))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(text)
        .child(level_label(level))
        .into_any_element()
}

pub(crate) fn log_level_rank(level: phonecam_protocol::LogLevel) -> u8 {
    match level {
        phonecam_protocol::LogLevel::Error => 0,
        phonecam_protocol::LogLevel::Warn => 1,
        phonecam_protocol::LogLevel::Info => 2,
        phonecam_protocol::LogLevel::Debug => 3,
        phonecam_protocol::LogLevel::Trace => 4,
    }
}

pub(crate) fn filtered_logs(state: &AppState) -> Vec<&crate::views::state::LogLine> {
    state
        .logs
        .iter()
        .rev()
        .filter(|line| {
            state
                .log_filter_source
                .map(|src| line.source == src)
                .unwrap_or(true)
        })
        .filter(|line| {
            state
                .log_filter_level
                .map(|max| log_level_rank(line.level) <= log_level_rank(max))
                .unwrap_or(true)
        })
        .take(200)
        .collect()
}

pub(crate) fn level_label(level: phonecam_protocol::LogLevel) -> &'static str {
    match level {
        phonecam_protocol::LogLevel::Error => "ERROR",
        phonecam_protocol::LogLevel::Warn => "WARN",
        phonecam_protocol::LogLevel::Info => "INFO",
        phonecam_protocol::LogLevel::Debug => "DEBUG",
        phonecam_protocol::LogLevel::Trace => "TRACE",
    }
}

pub(crate) fn log_level_colour(level: phonecam_protocol::LogLevel) -> Hsla {
    match level {
        phonecam_protocol::LogLevel::Error => Status::DANGER_TEXT,
        phonecam_protocol::LogLevel::Warn => Status::WARN,
        phonecam_protocol::LogLevel::Info => Accent::HOVER,
        _ => Text::MUTED,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InlineMdKind {
    Bold,
    Code,
    Link(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InlineMdSpan {
    pub range: std::ops::Range<usize>,
    pub kind: InlineMdKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedInlineMarkdown {
    pub plain: String,
    pub spans: Vec<InlineMdSpan>,
}

fn open_markdown_url_effect(url: &str) -> SideEffect {
    if url.starts_with("https://github.com/primahagantha/phonecam") {
        SideEffect::OpenUpdateUrl(url.to_string())
    } else {
        SideEffect::OpenExternalUrl(url.to_string())
    }
}

/// Parses inline Markdown (`**bold**`, `` `code` ``, `[text](url)`, and bare `https://...` URLs)
/// into plain text plus sorted, non-overlapping byte-range spans compatible with GPUI `StyledText`.
pub(crate) fn parse_inline_markdown(text: &str) -> ParsedInlineMarkdown {
    let mut plain = String::with_capacity(text.len());
    let mut spans = Vec::new();
    let mut i = 0usize;

    while i < text.len() {
        let rest = &text[i..];

        // 1. Markdown link: [label](https://...)
        if let Some(after_open_bracket) = rest.strip_prefix('[') {
            if let Some(close_bracket) = after_open_bracket.find(']') {
                let after_bracket = &after_open_bracket[close_bracket + 1..];
                if let Some(after_open_paren) = after_bracket.strip_prefix('(') {
                    if let Some(close_paren) = after_open_paren.find(')') {
                        let label = &after_open_bracket[..close_bracket];
                        let url = after_open_paren[..close_paren].trim();
                        if !label.is_empty()
                            && (url.starts_with("https://") || url.starts_with("http://"))
                        {
                            let start = plain.len();
                            plain.push_str(label);
                            let end = plain.len();
                            spans.push(InlineMdSpan {
                                range: start..end,
                                kind: InlineMdKind::Link(url.to_string()),
                            });
                            i += 1 + close_bracket + 1 + 1 + close_paren + 1;
                            continue;
                        }
                    }
                }
            }
        }

        // 2. Inline code: `code`
        if let Some(after_open_tick) = rest.strip_prefix('`') {
            if let Some(end_tick) = after_open_tick.find('`') {
                let code_part = &after_open_tick[..end_tick];
                if !code_part.is_empty() {
                    let start = plain.len();
                    plain.push_str(code_part);
                    let end = plain.len();
                    spans.push(InlineMdSpan {
                        range: start..end,
                        kind: InlineMdKind::Code,
                    });
                    i += 1 + end_tick + 1;
                    continue;
                }
            }
        }

        // 3. Bold: **text**
        if let Some(after_open_bold) = rest.strip_prefix("**") {
            if let Some(end_bold) = after_open_bold.find("**") {
                let bold_part = &after_open_bold[..end_bold];
                if !bold_part.is_empty() {
                    let start = plain.len();
                    plain.push_str(bold_part);
                    let end = plain.len();
                    spans.push(InlineMdSpan {
                        range: start..end,
                        kind: InlineMdKind::Bold,
                    });
                    i += 2 + end_bold + 2;
                    continue;
                }
            }
        }

        // 4. Bare URL: https://... or http://...
        let prev_is_alnum = i > 0
            && text[..i]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric());
        if !prev_is_alnum && (rest.starts_with("https://") || rest.starts_with("http://")) {
            let raw_len = rest
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | ')' | ']')
                })
                .unwrap_or(rest.len());
            let raw_url = &rest[..raw_len];
            let trimmed_url = raw_url.trim_end_matches(['.', ',', ';', ':', '!', '?']);
            let min_len = if trimmed_url.starts_with("https://") {
                "https://".len()
            } else {
                "http://".len()
            };
            if trimmed_url.len() > min_len {
                let start = plain.len();
                plain.push_str(trimmed_url);
                let end = plain.len();
                spans.push(InlineMdSpan {
                    range: start..end,
                    kind: InlineMdKind::Link(trimmed_url.to_string()),
                });
                i += trimmed_url.len();
                continue;
            }
        }

        if let Some(ch) = rest.chars().next() {
            plain.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    ParsedInlineMarkdown { plain, spans }
}

/// Parses inline `**bold**` spans into `(text, is_bold)` segments.
#[allow(dead_code)]
pub(crate) fn parse_inline_bold(text: &str) -> Vec<(String, bool)> {
    let mut spans = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("**") {
        let before = &rest[..start];
        if !before.is_empty() {
            spans.push((before.to_string(), false));
        }
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find("**") {
            let bold_part = &after_open[..end];
            if !bold_part.is_empty() {
                spans.push((bold_part.to_string(), true));
            }
            rest = &after_open[end + 2..];
        } else {
            spans.push((rest[start..].to_string(), false));
            rest = "";
            break;
        }
    }
    if !rest.is_empty() {
        spans.push((rest.to_string(), false));
    }
    spans
}

fn render_inline_markdown_with_style(
    text: &str,
    base_color: Hsla,
    text_size: f32,
    line_height: f32,
    base_weight: gpui::FontWeight,
    elem_id: String,
) -> AnyElement {
    let parsed = parse_inline_markdown(text);
    if parsed.spans.is_empty() {
        return div()
            .w_full()
            .min_w(px(0.0))
            .font(Fonts::sans())
            .text_size(px(text_size))
            .line_height(px(line_height))
            .font_weight(base_weight)
            .text_color(base_color)
            .child(parsed.plain)
            .into_any_element();
    }

    let mut highlights: Vec<(std::ops::Range<usize>, gpui::HighlightStyle)> =
        Vec::with_capacity(parsed.spans.len());
    let mut link_ranges: Vec<std::ops::Range<usize>> = Vec::new();
    let mut link_urls: Vec<String> = Vec::new();

    for span in parsed.spans {
        let style = match span.kind {
            InlineMdKind::Bold => gpui::HighlightStyle {
                color: Some(Text::PRIMARY),
                font_weight: Some(gpui::FontWeight::SEMIBOLD),
                ..Default::default()
            },
            InlineMdKind::Code => gpui::HighlightStyle {
                color: Some(Accent::HOVER),
                font_weight: Some(gpui::FontWeight::MEDIUM),
                background_color: Some(SHELL.panel_elevated),
                ..Default::default()
            },
            InlineMdKind::Link(url) => {
                link_ranges.push(span.range.clone());
                link_urls.push(url);
                gpui::HighlightStyle {
                    color: Some(Accent::HOVER),
                    underline: Some(gpui::UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(Accent::HOVER),
                        wavy: false,
                    }),
                    ..Default::default()
                }
            }
        };
        highlights.push((span.range, style));
    }

    let styled = gpui::StyledText::new(parsed.plain).with_highlights(highlights);
    let inner: AnyElement = if link_ranges.is_empty() {
        styled.into_any_element()
    } else {
        gpui::InteractiveText::new(gpui::ElementId::Name(SharedString::from(elem_id)), styled)
            .on_click(link_ranges, move |idx, _window, _cx| {
                if let Some(url) = link_urls.get(idx) {
                    push_effect(open_markdown_url_effect(url));
                }
            })
            .into_any_element()
    };

    div()
        .w_full()
        .min_w(px(0.0))
        .font(Fonts::sans())
        .text_size(px(text_size))
        .line_height(px(line_height))
        .font_weight(base_weight)
        .text_color(base_color)
        .child(inner)
        .into_any_element()
}

/// Renders one line of GitHub Release Markdown (`#`..`####`, indented `-`/`*`/`•`,
/// numbered lists `1.`, `---` dividers, `**bold**`, `` `code` ``, and clickable links).
#[allow(dead_code)]
pub(crate) fn render_markdown_changelog_line(line: &str) -> AnyElement {
    render_markdown_changelog_line_indexed(0, line)
}

pub(crate) fn render_markdown_changelog_line_indexed(line_idx: usize, line: &str) -> AnyElement {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return div().h(px(4.0)).into_any_element();
    }

    // Horizontal rule (`---`, `***`, `___`)
    let no_spaces: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if no_spaces.len() >= 3
        && (no_spaces.chars().all(|c| c == '-')
            || no_spaces.chars().all(|c| c == '*')
            || no_spaces.chars().all(|c| c == '_'))
    {
        return div()
            .w_full()
            .h(px(1.0))
            .my(px(4.0))
            .bg(SHELL.border.alpha(0.65))
            .into_any_element();
    }

    // Headings (`#` .. `####`, with or without a space after `#`)
    let hash_count = trimmed.chars().take_while(|&c| c == '#').count();
    if (1..=4).contains(&hash_count) {
        let heading_body = trimmed[hash_count..].trim();
        if !heading_body.is_empty() {
            let (text_size, line_height, weight, color, top_pad) = match hash_count {
                1 => (
                    Type::TITLE,
                    Type::LINE_TITLE,
                    gpui::FontWeight::BOLD,
                    Text::PRIMARY,
                    6.0,
                ),
                2 => (
                    Type::TWO_SM,
                    Type::LINE_TWO_SM,
                    gpui::FontWeight::SEMIBOLD,
                    Text::PRIMARY,
                    5.0,
                ),
                3 => (
                    Type::TWO_SM,
                    Type::LINE_TWO_SM,
                    gpui::FontWeight::SEMIBOLD,
                    Text::HEADING,
                    4.0,
                ),
                _ => (
                    Type::XS,
                    Type::LINE_XS,
                    gpui::FontWeight::SEMIBOLD,
                    Text::HEADING,
                    3.0,
                ),
            };
            return div()
                .w_full()
                .min_w(px(0.0))
                .pt(px(top_pad))
                .child(render_inline_markdown_with_style(
                    heading_body,
                    color,
                    text_size,
                    line_height,
                    weight,
                    format!("changelog-h-{line_idx}"),
                ))
                .into_any_element();
        }
    }

    let leading_cols = line
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| if c == '\t' { 2 } else { 1 })
        .sum::<usize>();
    let indent_level = (leading_cols / 2).min(3);
    let indent_px = 4.0 + (indent_level as f32) * 14.0;

    // Bulleted list (`- `, `* `, `• `)
    if let Some(bullet) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("• "))
    {
        return div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_row()
            .items_start()
            .gap(px(Space::SM))
            .pl(px(indent_px))
            .child(
                div()
                    .flex_shrink_0()
                    .font(Fonts::sans())
                    .text_size(px(Type::XS))
                    .line_height(px(Type::LINE_XS))
                    .text_color(Accent::HOVER)
                    .child(if indent_level == 0 { "•" } else { "◦" }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(render_inline_markdown_with_style(
                        bullet.trim(),
                        Text::BODY,
                        Type::XS,
                        Type::LINE_XS,
                        gpui::FontWeight::NORMAL,
                        format!("changelog-li-{line_idx}"),
                    )),
            )
            .into_any_element();
    }

    // Numbered list (`1. `, `2. `, ...)
    let digit_len = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
    if digit_len > 0 && trimmed[digit_len..].starts_with(". ") {
        let num_marker = &trimmed[..digit_len + 1];
        let item_body = trimmed[digit_len + 2..].trim();
        return div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_row()
            .items_start()
            .gap(px(Space::SM))
            .pl(px(indent_px))
            .child(
                div()
                    .flex_shrink_0()
                    .font(numeric_font(Fonts::SANS))
                    .text_size(px(Type::XS))
                    .line_height(px(Type::LINE_XS))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(Accent::HOVER)
                    .child(num_marker.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(render_inline_markdown_with_style(
                        item_body,
                        Text::BODY,
                        Type::XS,
                        Type::LINE_XS,
                        gpui::FontWeight::NORMAL,
                        format!("changelog-ol-{line_idx}"),
                    )),
            )
            .into_any_element();
    }

    render_inline_markdown_with_style(
        trimmed,
        Text::BODY,
        Type::XS,
        Type::LINE_XS,
        gpui::FontWeight::NORMAL,
        format!("changelog-p-{line_idx}"),
    )
}
