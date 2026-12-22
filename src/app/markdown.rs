//! Lightweight Markdown and omp session transcript rendering.
//!
//! omp's RPC stream mixes streamed assistant text (Markdown) with structured
//! tool/thinking/usage events (and legacy bracketed lines from older runs).
//! This module parses both into session items and renders them as compact tool
//! cards, collapsible thinking sections, usage footers and Markdown replies.

use std::collections::HashSet;
use std::ops::Range;

use gpui::{
    AnyElement, Context, Div, ElementId, FontWeight, HighlightStyle, InteractiveText,
    SharedString, StyledText, UnderlineStyle, div, prelude::*, px, rgb, rgba,
};
use serde::Deserialize;

use super::OopsHelper;
use crate::changelog::{Inline, parse_inline};
use crate::forge::IssueNumber;
use crate::theme;

/// Maximum number of raw output lines kept in the rendered transcript tail.
pub(super) const MAX_SESSION_LINES: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MarkdownBlock {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph(String),
    ListItem {
        indent: usize,
        marker: String,
        text: String,
    },
    Quote(String),
    Code {
        lang: String,
        lines: Vec<String>,
    },
    Divider,
}

/// Parse the Markdown subset used by omp assistant replies: headings, bullets,
/// ordered lists, fenced code blocks, blockquotes, dividers and paragraphs.
pub(super) fn parse_markdown(text: &str) -> Vec<MarkdownBlock> {
    let lines: Vec<&str> = text.lines().collect();
    let mut blocks = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut index = 0;

    while index < lines.len() {
        let raw = lines[index];
        let trimmed = raw.trim();

        if let Some(fence) = trimmed.strip_prefix("```") {
            flush_paragraph(&mut blocks, &mut paragraph);
            let lang = fence.trim().to_string();
            let mut code_lines = Vec::new();
            index += 1;
            while index < lines.len() {
                if lines[index].trim().starts_with("```") {
                    index += 1;
                    break;
                }
                code_lines.push(lines[index].to_string());
                index += 1;
            }
            blocks.push(MarkdownBlock::Code {
                lang,
                lines: code_lines,
            });
            continue;
        }

        if trimmed.is_empty() {
            flush_paragraph(&mut blocks, &mut paragraph);
            index += 1;
            continue;
        }

        if is_divider(trimmed) {
            flush_paragraph(&mut blocks, &mut paragraph);
            blocks.push(MarkdownBlock::Divider);
            index += 1;
            continue;
        }

        if let Some((level, heading)) = parse_heading(trimmed) {
            flush_paragraph(&mut blocks, &mut paragraph);
            blocks.push(MarkdownBlock::Heading {
                level,
                text: heading.to_string(),
            });
            index += 1;
            continue;
        }

        if let Some(quote) = parse_quote(trimmed) {
            flush_paragraph(&mut blocks, &mut paragraph);
            blocks.push(MarkdownBlock::Quote(quote.to_string()));
            index += 1;
            continue;
        }

        if let Some(item) = parse_list_item(raw) {
            flush_paragraph(&mut blocks, &mut paragraph);
            blocks.push(item);
            index += 1;
            continue;
        }

        // Indented continuation line of the previous list item.
        if paragraph.is_empty() && (raw.starts_with(' ') || raw.starts_with('\t')) {
            if let Some(MarkdownBlock::ListItem { text, .. }) = blocks.last_mut() {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(trimmed);
                index += 1;
                continue;
            }
        }

        paragraph.push(trimmed);
        index += 1;
    }

    flush_paragraph(&mut blocks, &mut paragraph);
    blocks
}

fn flush_paragraph(blocks: &mut Vec<MarkdownBlock>, paragraph: &mut Vec<&str>) {
    if paragraph.is_empty() {
        return;
    }
    let text = paragraph.join("\n");
    paragraph.clear();
    blocks.push(MarkdownBlock::Paragraph(text));
}

fn parse_heading(trimmed: &str) -> Option<(u8, &str)> {
    let level = trimmed.bytes().take_while(|byte| *byte == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = trimmed.get(level..)?.strip_prefix(' ')?;
    let heading = rest.trim();
    if heading.is_empty() {
        None
    } else {
        Some((level as u8, heading))
    }
}

fn parse_quote(trimmed: &str) -> Option<&str> {
    if trimmed == ">" {
        return Some("");
    }
    trimmed.strip_prefix("> ").map(str::trim)
}

fn is_divider(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|ch| !ch.is_whitespace()).collect();
    if compact.len() < 3 {
        return false;
    }
    let mut chars = compact.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    matches!(first, '-' | '*' | '_') && chars.all(|ch| ch == first)
}

fn parse_list_item(raw: &str) -> Option<MarkdownBlock> {
    let trimmed = raw.trim_start();
    let indent = raw.len() - trimmed.len();
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
    {
        return Some(MarkdownBlock::ListItem {
            indent,
            marker: "•".to_string(),
            text: rest.trim().to_string(),
        });
    }
    let digits = trimmed
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits > 0 {
        let rest = &trimmed[digits..];
        if let Some(text) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some(MarkdownBlock::ListItem {
                indent,
                marker: format!("{}.", &trimmed[..digits]),
                text: text.trim().to_string(),
            });
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionTone {
    Muted,
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SessionEvent {
    pub text: String,
    pub tone: SessionTone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolStatus {
    Running,
    Done,
    Error,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ToolCallView {
    pub id: String,
    pub name: String,
    pub target: String,
    pub detail: String,
    pub intent: String,
    pub status: ToolStatus,
    pub duration_ms: Option<u64>,
    pub summary: String,
    pub output: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ThinkingBlock {
    pub text: String,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct UsageInfo {
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total: u64,
    pub cost: f64,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum SessionItem {
    Event(SessionEvent),
    Markdown(String),
    Thinking(ThinkingBlock),
    Tool(ToolCallView),
    Usage(UsageInfo),
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct SessionTranscript {
    pub items: Vec<SessionItem>,
    pub total_lines: usize,
    pub truncated: bool,
}

#[derive(Deserialize)]
struct ToolStartPayload {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    target: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    intent: String,
}

#[derive(Deserialize)]
struct ToolEndPayload {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    is_error: bool,
    #[serde(default)]
    duration_ms: Option<u64>,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    output: String,
}

#[derive(Deserialize)]
struct ThinkingPayload {
    #[serde(default)]
    text: String,
    #[serde(default)]
    duration_ms: Option<u64>,
}

#[derive(Deserialize)]
struct UsagePayload {
    #[serde(default)]
    model: String,
    #[serde(default)]
    input: u64,
    #[serde(default)]
    output: u64,
    #[serde(default)]
    cache_read: u64,
    #[serde(default)]
    cache_write: u64,
    #[serde(default)]
    total: u64,
    #[serde(default)]
    cost: f64,
    #[serde(default)]
    duration_ms: Option<u64>,
}

fn classify_event(line: &str) -> Option<SessionEvent> {
    let trimmed = line.trim();
    let tone = if trimmed.starts_with("[工具]")
        || trimmed.starts_with("[工具完成]")
        || trimmed.starts_with("[工具失败]")
    {
        return None;
    } else if trimmed.starts_with("[失败]")
        || trimmed.starts_with("[扩展错误]")
        || trimmed.starts_with("[stderr]")
        || trimmed.starts_with("[中止]")
        || trimmed.starts_with("[omp error")
    {
        SessionTone::Error
    } else if trimmed.starts_with("[omp warn") {
        SessionTone::Warning
    } else if trimmed.starts_with("[完成]") {
        SessionTone::Success
    } else if trimmed.starts_with("[RPC]")
        || trimmed.starts_with("[图片]")
        || trimmed.starts_with("[重试]")
        || trimmed.starts_with("[进展]")
        || trimmed.starts_with("[继续]")
    {
        SessionTone::Info
    } else if trimmed.starts_with("[已停止]")
        || trimmed.starts_with("[stdout]")
        || trimmed.starts_with("[omp ")
    {
        SessionTone::Muted
    } else {
        return None;
    };
    Some(SessionEvent {
        text: trimmed.to_string(),
        tone,
    })
}

fn flush_markdown(items: &mut Vec<SessionItem>, markdown: &mut Vec<&str>) {
    while markdown.last().is_some_and(|line| line.trim().is_empty()) {
        markdown.pop();
    }
    if !markdown.is_empty() {
        let text = markdown.join("\n");
        markdown.clear();
        items.push(SessionItem::Markdown(text));
    }
}

fn next_generated_tool_id(counter: &mut usize) -> String {
    let id = format!("legacy-{}", *counter);
    *counter += 1;
    id
}

fn apply_tool_end(
    items: &mut Vec<SessionItem>,
    payload: ToolEndPayload,
    generated_id: &mut usize,
) {
    let status = if payload.is_error {
        ToolStatus::Error
    } else {
        ToolStatus::Done
    };
    let index = if !payload.id.trim().is_empty() {
        items
            .iter()
            .rposition(|item| matches!(item, SessionItem::Tool(tool) if tool.id == payload.id))
    } else {
        items
            .iter()
            .rposition(|item| {
                matches!(item, SessionItem::Tool(tool)
                    if tool.status == ToolStatus::Running
                        && (payload.name.is_empty() || tool.name == payload.name))
            })
            .or_else(|| {
                items.iter().rposition(|item| {
                    matches!(item, SessionItem::Tool(tool) if tool.status == ToolStatus::Running)
                })
            })
    };
    if let Some(index) = index {
        if let Some(SessionItem::Tool(tool)) = items.get_mut(index) {
            tool.status = status;
            if payload.duration_ms.is_some() {
                tool.duration_ms = payload.duration_ms;
            }
            if !payload.summary.is_empty() {
                tool.summary = payload.summary;
            }
            if !payload.output.is_empty() {
                tool.output = payload.output;
            }
            if tool.name.is_empty() && !payload.name.is_empty() {
                tool.name = payload.name;
            }
            return;
        }
    }
    let id = if payload.id.trim().is_empty() {
        next_generated_tool_id(generated_id)
    } else {
        payload.id
    };
    items.push(SessionItem::Tool(ToolCallView {
        id,
        name: payload.name,
        target: String::new(),
        detail: String::new(),
        intent: String::new(),
        status,
        duration_ms: payload.duration_ms,
        summary: payload.summary,
        output: payload.output,
    }));
}

fn finish_legacy_tool(
    items: &mut Vec<SessionItem>,
    name: &str,
    status: ToolStatus,
    generated_id: &mut usize,
) {
    let name = name.trim();
    let index = items.iter().rposition(|item| {
        matches!(item, SessionItem::Tool(tool)
            if tool.status == ToolStatus::Running
                && (name.is_empty() || tool.name == name))
    });
    if let Some(index) = index {
        if let Some(SessionItem::Tool(tool)) = items.get_mut(index) {
            tool.status = status;
        }
        return;
    }
    let id = next_generated_tool_id(generated_id);
    items.push(SessionItem::Tool(ToolCallView {
        id,
        name: name.to_string(),
        target: String::new(),
        detail: String::new(),
        intent: String::new(),
        status,
        duration_ms: None,
        summary: String::new(),
        output: String::new(),
    }));
}

/// Split raw omp RPC output into structured session items (tool cards,
/// thinking sections, usage footers, notices) and contiguous assistant
/// Markdown chunks, keeping only the last `max_lines` raw lines.
pub(super) fn parse_session_output(output: &str, max_lines: usize) -> SessionTranscript {
    let all_lines: Vec<&str> = output.lines().collect();
    let total_lines = all_lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .count();
    let start = if max_lines > 0 && all_lines.len() > max_lines {
        all_lines.len() - max_lines
    } else {
        0
    };
    let truncated = start > 0;
    let mut items = Vec::new();
    let mut markdown: Vec<&str> = Vec::new();
    let mut generated_id = 0usize;

    for line in &all_lines[start..] {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("[工具开始] ") {
            flush_markdown(&mut items, &mut markdown);
            match serde_json::from_str::<ToolStartPayload>(rest) {
                Ok(payload) => {
                    let id = if payload.id.trim().is_empty() {
                        next_generated_tool_id(&mut generated_id)
                    } else {
                        payload.id
                    };
                    items.push(SessionItem::Tool(ToolCallView {
                        id,
                        name: payload.name,
                        target: payload.target,
                        detail: payload.detail,
                        intent: payload.intent,
                        status: ToolStatus::Running,
                        duration_ms: None,
                        summary: String::new(),
                        output: String::new(),
                    }));
                }
                Err(_) => items.push(SessionItem::Event(SessionEvent {
                    text: trimmed.to_string(),
                    tone: SessionTone::Muted,
                })),
            }
        } else if let Some(rest) = trimmed.strip_prefix("[工具结束] ") {
            flush_markdown(&mut items, &mut markdown);
            match serde_json::from_str::<ToolEndPayload>(rest) {
                Ok(payload) => apply_tool_end(&mut items, payload, &mut generated_id),
                Err(_) => items.push(SessionItem::Event(SessionEvent {
                    text: trimmed.to_string(),
                    tone: SessionTone::Muted,
                })),
            }
        } else if let Some(rest) = trimmed.strip_prefix("[思考] ") {
            flush_markdown(&mut items, &mut markdown);
            match serde_json::from_str::<ThinkingPayload>(rest) {
                Ok(payload) => {
                    if !payload.text.trim().is_empty() {
                        items.push(SessionItem::Thinking(ThinkingBlock {
                            text: payload.text,
                            duration_ms: payload.duration_ms,
                        }));
                    }
                }
                Err(_) => items.push(SessionItem::Event(SessionEvent {
                    text: trimmed.to_string(),
                    tone: SessionTone::Muted,
                })),
            }
        } else if let Some(rest) = trimmed.strip_prefix("[用量] ") {
            flush_markdown(&mut items, &mut markdown);
            match serde_json::from_str::<UsagePayload>(rest) {
                Ok(payload) => items.push(SessionItem::Usage(UsageInfo {
                    model: payload.model,
                    input: payload.input,
                    output: payload.output,
                    cache_read: payload.cache_read,
                    cache_write: payload.cache_write,
                    total: payload.total,
                    cost: payload.cost,
                    duration_ms: payload.duration_ms,
                })),
                Err(_) => items.push(SessionItem::Event(SessionEvent {
                    text: trimmed.to_string(),
                    tone: SessionTone::Muted,
                })),
            }
        } else if let Some(rest) = trimmed.strip_prefix("[工具] ") {
            flush_markdown(&mut items, &mut markdown);
            let (name, target) = rest
                .split_once(" · ")
                .map(|(name, target)| (name.trim().to_string(), target.trim().to_string()))
                .unwrap_or_else(|| (rest.trim().to_string(), String::new()));
            let id = next_generated_tool_id(&mut generated_id);
            items.push(SessionItem::Tool(ToolCallView {
                id,
                name,
                target,
                detail: String::new(),
                intent: String::new(),
                status: ToolStatus::Running,
                duration_ms: None,
                summary: String::new(),
                output: String::new(),
            }));
        } else if let Some(rest) = trimmed.strip_prefix("[工具完成] ") {
            flush_markdown(&mut items, &mut markdown);
            finish_legacy_tool(&mut items, rest, ToolStatus::Done, &mut generated_id);
        } else if let Some(rest) = trimmed.strip_prefix("[工具失败] ") {
            flush_markdown(&mut items, &mut markdown);
            finish_legacy_tool(&mut items, rest, ToolStatus::Error, &mut generated_id);
        } else if let Some(event) = classify_event(line) {
            flush_markdown(&mut items, &mut markdown);
            items.push(SessionItem::Event(event));
        } else if trimmed.is_empty() {
            if !markdown.is_empty() {
                markdown.push("");
            }
        } else {
            markdown.push(line);
        }
    }
    flush_markdown(&mut items, &mut markdown);

    SessionTranscript {
        items,
        total_lines,
        truncated,
    }
}

/// Drop the final assistant Markdown chunk when it duplicates the dedicated
/// summary card shown above the transcript.
pub(super) fn strip_trailing_answer(items: &mut Vec<SessionItem>, final_answer: &str) {
    let answer = final_answer.trim();
    if answer.is_empty() {
        return;
    }
    if let Some(index) = items
        .iter()
        .rposition(|item| matches!(item, SessionItem::Markdown(_)))
    {
        let duplicate = matches!(
            &items[index],
            SessionItem::Markdown(text) if text.trim() == answer
        );
        if duplicate {
            items.remove(index);
        }
    }
}

fn inline_text(text: &str, id: u64) -> InteractiveText {
    let mut plain = String::new();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut code_fonts: Vec<(Range<usize>, SharedString)> = Vec::new();
    let mut link_ranges: Vec<Range<usize>> = Vec::new();
    let mut link_urls: Vec<String> = Vec::new();

    for segment in parse_inline(text) {
        let start = plain.len();
        match segment {
            Inline::Text(value) => plain.push_str(&value),
            Inline::Bold(value) => {
                plain.push_str(&value);
                highlights.push((
                    start..plain.len(),
                    HighlightStyle {
                        color: Some(rgb(theme::TEXT_BRIGHT).into()),
                        font_weight: Some(FontWeight::SEMIBOLD),
                        ..Default::default()
                    },
                ));
            }
            Inline::Code(value) => {
                plain.push_str(&value);
                let end = plain.len();
                highlights.push((
                    start..end,
                    HighlightStyle {
                        color: Some(rgb(theme::TEXT).into()),
                        background_color: Some(rgb(theme::CARD).into()),
                        ..Default::default()
                    },
                ));
                code_fonts.push((start..end, SharedString::from("Consolas")));
            }
            Inline::Link { text: label, url } => {
                plain.push_str(&label);
                let end = plain.len();
                highlights.push((
                    start..end,
                    HighlightStyle {
                        color: Some(rgb(theme::ACCENT).into()),
                        underline: Some(UnderlineStyle {
                            thickness: px(1.),
                            color: Some(rgb(theme::ACCENT).into()),
                            wavy: false,
                        }),
                        ..Default::default()
                    },
                ));
                link_ranges.push(start..end);
                link_urls.push(url);
            }
        }
    }

    let styled = StyledText::new(plain)
        .with_highlights(highlights)
        .with_font_family_overrides(code_fonts);
    let mut interactive =
        InteractiveText::new(ElementId::NamedInteger("omp-md".into(), id), styled);
    if !link_ranges.is_empty() {
        interactive = interactive.on_click(link_ranges, move |index, _window, cx| {
            if let Some(url) = link_urls.get(index) {
                cx.open_url(url);
            }
        });
    }
    interactive
}

/// Render parsed Markdown as a vertically stacked GPUI container.
pub(super) fn render_markdown(
    text: &str,
    id_counter: &mut u64,
    base_size: f32,
    line_height: f32,
) -> Div {
    let blocks = parse_markdown(text);
    let mut container = div().w_full().min_w(px(0.)).flex().flex_col().gap(px(5.));

    for block in blocks {
        let id = *id_counter;
        *id_counter += 1;
        let child = match block {
            MarkdownBlock::Heading { level, text } => {
                let (size, height, color) = match level {
                    1 => (base_size + 3.0, line_height + 4.0, theme::TEXT_BRIGHT),
                    2 => (base_size + 2.0, line_height + 3.0, theme::TEXT_BRIGHT),
                    3 => (base_size + 1.0, line_height + 2.0, theme::TEXT),
                    _ => (base_size, line_height, theme::TEXT),
                };
                div()
                    .w_full()
                    .min_w(px(0.))
                    .text_size(px(size))
                    .line_height(px(height))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(color))
                    .child(inline_text(&text, id))
            }
            MarkdownBlock::Paragraph(text) => div()
                .w_full()
                .min_w(px(0.))
                .text_size(px(base_size))
                .line_height(px(line_height))
                .text_color(rgb(theme::TEXT))
                .child(inline_text(&text, id)),
            MarkdownBlock::ListItem {
                indent,
                marker,
                text,
            } => {
                let padding = 8.0 + (indent.min(16) as f32) * 2.0;
                div()
                    .w_full()
                    .min_w(px(0.))
                    .flex()
                    .items_start()
                    .gap(px(6.))
                    .pl(px(padding))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(base_size))
                            .line_height(px(line_height))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child(marker),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(base_size))
                            .line_height(px(line_height))
                            .text_color(rgb(theme::TEXT))
                            .child(inline_text(&text, id)),
                    )
            }
            MarkdownBlock::Quote(text) => div()
                .w_full()
                .min_w(px(0.))
                .pl(px(10.))
                .border_l_2()
                .border_color(rgb(theme::BORDER))
                .text_size(px(base_size))
                .line_height(px(line_height))
                .text_color(rgb(theme::TEXT_MUTED))
                .child(inline_text(&text, id)),
            MarkdownBlock::Code { lang: _, lines } => {
                let mut code = div()
                    .w_full()
                    .min_w(px(0.))
                    .p(px(8.))
                    .rounded(px(4.))
                    .bg(rgb(theme::CARD))
                    .border_1()
                    .border_color(rgb(theme::BORDER_SOFT))
                    .font_family("Consolas")
                    .text_size(px((base_size - 1.0).max(10.5)))
                    .line_height(px((line_height - 2.0).max(15.0)))
                    .text_color(rgb(theme::TEXT))
                    .flex()
                    .flex_col();
                if lines.is_empty() {
                    code = code.child(" ");
                } else {
                    code = code.children(lines.into_iter().map(|line| {
                        div().w_full().min_w(px(0.)).child(if line.is_empty() {
                            " ".to_string()
                        } else {
                            line
                        })
                    }));
                }
                code
            }
            MarkdownBlock::Divider => div()
                .w_full()
                .h(px(1.))
                .bg(rgb(theme::BORDER_SOFT))
                .my(px(2.)),
        };
        container = container.child(child);
    }

    container
}

fn format_tool_duration(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        format!("{}m{:02}s", ms / 60_000, (ms % 60_000) / 1_000)
    }
}

fn format_tokens(count: u64) -> String {
    if count >= 1_000_000 {
        format!("{:.2}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}k", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

fn tool_label(name: &str) -> String {
    match name {
        "bash" | "shell" => "Bash".into(),
        "edit" | "ast_edit" => "Edit".into(),
        "write" => "Write".into(),
        "read" => "Read".into(),
        "grep" => "Grep".into(),
        "glob" => "Glob".into(),
        "find" => "Find".into(),
        "web_search" => "WebSearch".into(),
        "web_fetch" => "WebFetch".into(),
        "todo" => "Todo".into(),
        "task" => "Task".into(),
        "think" => "Think".into(),
        other if other.is_empty() => "Tool".into(),
        other => other.to_string(),
    }
}

fn section_label(text: &str) -> Div {
    div()
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme::TEXT_DIM))
        .child(text.to_string())
}

fn code_lines(text: &str, color: u32) -> Vec<Div> {
    text.lines()
        .map(|line| {
            div()
                .w_full()
                .min_w(px(0.))
                .text_color(rgb(color))
                .child(if line.is_empty() {
                    " ".to_string()
                } else {
                    line.to_string()
                })
        })
        .collect()
}

fn code_block(text: &str, color: u32) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .p(px(8.))
        .rounded(px(4.))
        .bg(rgb(theme::FRAME))
        .border_1()
        .border_color(rgb(theme::BORDER_SOFT))
        .font_family("Consolas")
        .text_size(px(10.5))
        .line_height(px(16.))
        .flex()
        .flex_col()
        .children(code_lines(text, color))
}

fn muted_lines(text: &str) -> Vec<Div> {
    text.lines()
        .map(|line| {
            div()
                .w_full()
                .min_w(px(0.))
                .child(if line.is_empty() {
                    " ".to_string()
                } else {
                    line.to_string()
                })
        })
        .collect()
}

fn render_session_event(event: &SessionEvent) -> AnyElement {
    let (glyph, color) = match event.tone {
        SessionTone::Muted => ("·", theme::TEXT_DIM),
        SessionTone::Info => ("›", theme::ACCENT),
        SessionTone::Success => ("✓", theme::OPEN),
        SessionTone::Warning => ("!", theme::PAUSED),
        SessionTone::Error => ("✕", theme::ERROR),
    };
    let row = div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .items_start()
        .gap(px(6.))
        .child(
            div()
                .flex_none()
                .w(px(14.))
                .text_size(px(11.))
                .line_height(px(17.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(color))
                .child(glyph),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(11.))
                .line_height(px(17.))
                .text_color(rgb(color))
                .child(event.text.clone()),
        );
    if matches!(event.tone, SessionTone::Error | SessionTone::Warning) {
        row.px(px(8.))
            .py(px(5.))
            .rounded(px(5.))
            .bg(rgba((color << 8) | 0x14))
            .border_1()
            .border_color(rgba((color << 8) | 0x33))
            .into_any_element()
    } else {
        row.px(px(4.))
            .py(px(1.))
            .into_any_element()
    }
}

fn render_thinking_item(
    thinking: &ThinkingBlock,
    item_key: &str,
    expanded: bool,
    cx: &mut Context<OopsHelper>,
    run_key: &(String, IssueNumber),
) -> AnyElement {
    let duration = match thinking.duration_ms {
        Some(ms) if ms >= 1_000 => format!("{:.1}s", ms as f64 / 1_000.0),
        Some(ms) if ms > 0 => format!("{ms}ms"),
        _ => String::new(),
    };
    let toggle_key = item_key.to_string();
    let toggle_run = run_key.clone();
    let mut container = div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(5.))
        .child(
            div()
                .id(format!("session-toggle-{item_key}"))
                .w_full()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(4.))
                .py(px(3.))
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(theme::HOVER)))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.))
                        .text_color(rgb(theme::TEXT_DIM))
                        .child(if expanded { "▾" } else { "▸" }),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("思考"),
                )
                .when(!duration.is_empty(), |element| {
                    element.child(
                        div()
                            .flex_none()
                            .text_size(px(10.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child(duration),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_session_item(toggle_run.clone(), toggle_key.clone(), cx)
                })),
        );
    if expanded {
        container = container.child(
            div()
                .w_full()
                .min_w(px(0.))
                .pl(px(12.))
                .ml(px(5.))
                .border_l_1()
                .border_color(rgb(theme::BORDER))
                .flex()
                .flex_col()
                .gap(px(2.))
                .text_size(px(11.))
                .line_height(px(17.))
                .text_color(rgb(theme::TEXT_MUTED))
                .children(muted_lines(&thinking.text)),
        );
    }
    container.into_any_element()
}

fn render_tool_item(
    tool: &ToolCallView,
    item_key: &str,
    expanded: bool,
    run_active: bool,
    cx: &mut Context<OopsHelper>,
    run_key: &(String, IssueNumber),
) -> AnyElement {
    let status = if tool.status == ToolStatus::Running && !run_active {
        ToolStatus::Cancelled
    } else {
        tool.status
    };
    let expandable = !tool.detail.trim().is_empty() || !tool.output.trim().is_empty();
    let (icon, color) = match status {
        ToolStatus::Running => ("●", theme::ACCENT),
        ToolStatus::Done => ("✓", theme::OPEN),
        ToolStatus::Error => ("✕", theme::ERROR),
        ToolStatus::Cancelled => ("–", theme::TEXT_DIM),
    };
    let framed = !matches!(tool.name.as_str(), "read" | "grep" | "glob" | "find");
    let target = tool.target.trim();

    let mut head = div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .items_center()
        .gap(px(7.))
        .child(
            div()
                .flex_none()
                .w(px(12.))
                .text_size(px(11.))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(color))
                .child(icon),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(if status == ToolStatus::Cancelled {
                    theme::TEXT_MUTED
                } else {
                    theme::TEXT
                }))
                .child(tool_label(&tool.name)),
        );
    if !target.is_empty() {
        head = head.child(
            div()
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .font_family("Consolas")
                .text_size(px(11.))
                .text_color(rgb(theme::TEXT_MUTED))
                .child(target.to_string()),
        );
    } else {
        head = head.child(div().flex_1());
    }
    match status {
        ToolStatus::Running => {
            head = head.child(
                div()
                    .flex_none()
                    .text_size(px(10.))
                    .text_color(rgb(theme::ACCENT))
                    .child("运行中…"),
            );
        }
        ToolStatus::Cancelled => {
            head = head.child(
                div()
                    .flex_none()
                    .text_size(px(10.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child("已取消"),
            );
        }
        _ => {
            if let Some(ms) = tool.duration_ms {
                head = head.child(
                    div()
                        .flex_none()
                        .text_size(px(10.))
                        .text_color(rgb(theme::TEXT_DIM))
                        .child(format_tool_duration(ms)),
                );
            }
        }
    }
    if expandable {
        head = head.child(
            div()
                .flex_none()
                .text_size(px(10.))
                .text_color(rgb(theme::TEXT_DIM))
                .child(if expanded { "▾" } else { "▸" }),
        );
    }

    let mut body = div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(5.))
        .child(head);
    let summary = tool.summary.trim();
    if status == ToolStatus::Error && !summary.is_empty() {
        body = body.child(
            div()
                .pl(px(19.))
                .min_w(px(0.))
                .text_size(px(11.))
                .line_height(px(17.))
                .text_color(rgb(theme::ERROR))
                .child(summary.to_string()),
        );
    } else if status == ToolStatus::Done && !summary.is_empty() && !expanded {
        body = body.child(
            div()
                .pl(px(19.))
                .min_w(px(0.))
                .truncate()
                .text_size(px(10.5))
                .line_height(px(16.))
                .text_color(rgb(theme::TEXT_DIM))
                .child(summary.to_string()),
        );
    }
    if expanded {
        if !tool.intent.trim().is_empty() {
            body = body.child(
                div()
                    .pl(px(19.))
                    .text_size(px(10.5))
                    .line_height(px(16.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child(format!("意图：{}", tool.intent.trim())),
            );
        }
        if !tool.detail.trim().is_empty() {
            body = body.child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .pl(px(19.))
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(section_label("参数"))
                    .child(code_block(&tool.detail, theme::TEXT)),
            );
        }
        if !tool.output.trim().is_empty() {
            let output_color = if status == ToolStatus::Error {
                theme::ERROR
            } else {
                theme::TEXT_MUTED
            };
            body = body.child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .pl(px(19.))
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(section_label("输出"))
                    .child(code_block(&tool.output, output_color)),
            );
        }
    }

    let card: Div = if framed {
        let border = if status == ToolStatus::Error {
            rgba((theme::ERROR << 8) | 0x55)
        } else {
            rgb(theme::BORDER_SOFT)
        };
        div()
            .w_full()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .px(px(9.))
            .py(px(7.))
            .rounded(px(6.))
            .bg(rgb(theme::CARD))
            .border_1()
            .border_color(border)
            .child(body)
    } else {
        div()
            .w_full()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .px(px(4.))
            .py(px(3.))
            .child(body)
    };

    if expandable {
        let toggle_key = item_key.to_string();
        let toggle_run = run_key.clone();
        div()
            .id(format!("session-toggle-{item_key}"))
            .w_full()
            .min_w(px(0.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::HOVER)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_session_item(toggle_run.clone(), toggle_key.clone(), cx)
            }))
            .child(card)
            .into_any_element()
    } else {
        card.into_any_element()
    }
}

fn render_usage_item(usage: &UsageInfo) -> AnyElement {
    let mut parts: Vec<String> = Vec::new();
    if !usage.model.trim().is_empty() {
        parts.push(usage.model.trim().to_string());
    }
    if usage.input > 0 || usage.output > 0 {
        parts.push(format!(
            "输入 {} · 输出 {}",
            format_tokens(usage.input),
            format_tokens(usage.output)
        ));
    }
    if usage.cache_read > 0 {
        parts.push(format!("缓存读 {}", format_tokens(usage.cache_read)));
    }
    if usage.cost > 0.0 {
        parts.push(format!("${:.4}", usage.cost));
    }
    if let Some(ms) = usage.duration_ms.filter(|ms| *ms > 0) {
        let mut text = format_tool_duration(ms);
        if usage.output > 0 {
            let rate = usage.output as f64 / (ms as f64 / 1_000.0);
            if rate.is_finite() && rate > 0.0 {
                text.push_str(&format!(" · {:.1} tok/s", rate));
            }
        }
        parts.push(text);
    }
    if parts.is_empty() {
        return div().into_any_element();
    }
    div()
        .w_full()
        .flex()
        .justify_end()
        .pt(px(2.))
        .text_size(px(10.))
        .line_height(px(15.))
        .text_color(rgb(theme::TEXT_DIM))
        .child(parts.join(" · "))
        .into_any_element()
}

/// Render parsed session items into stacked rows.
pub(super) fn render_session_items(
    items: &[SessionItem],
    id_counter: &mut u64,
    expanded: &HashSet<String>,
    run_active: bool,
    cx: &mut Context<OopsHelper>,
    run_key: &(String, IssueNumber),
) -> Vec<AnyElement> {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| match item {
            SessionItem::Event(event) => render_session_event(event),
            SessionItem::Markdown(text) => render_markdown(text, id_counter, 12.0, 19.0)
                .into_any_element(),
            SessionItem::Thinking(thinking) => {
                let item_key = format!("think:{index}");
                let is_expanded = expanded.contains(&item_key);
                render_thinking_item(thinking, &item_key, is_expanded, cx, run_key)
            }
            SessionItem::Tool(tool) => {
                let item_key = format!("tool:{}", tool.id);
                let is_expanded = expanded.contains(&item_key);
                render_tool_item(tool, &item_key, is_expanded, run_active, cx, run_key)
            }
            SessionItem::Usage(usage) => render_usage_item(usage),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_blocks_parse_headings_lists_code_and_quotes() {
        let blocks = parse_markdown(
            "# 标题\n\n**问题原因**：`foo`\n\n- 第一项\n  - 嵌套\n1. 编号\n\n> 引用\n\n```rust\nfn main() {}\n```\n\n---",
        );
        assert_eq!(
            blocks,
            vec![
                MarkdownBlock::Heading {
                    level: 1,
                    text: "标题".into()
                },
                MarkdownBlock::Paragraph("**问题原因**：`foo`".into()),
                MarkdownBlock::ListItem {
                    indent: 0,
                    marker: "•".into(),
                    text: "第一项".into()
                },
                MarkdownBlock::ListItem {
                    indent: 2,
                    marker: "•".into(),
                    text: "嵌套".into()
                },
                MarkdownBlock::ListItem {
                    indent: 0,
                    marker: "1.".into(),
                    text: "编号".into()
                },
                MarkdownBlock::Quote("引用".into()),
                MarkdownBlock::Code {
                    lang: "rust".into(),
                    lines: vec!["fn main() {}".into()]
                },
                MarkdownBlock::Divider,
            ]
        );
    }

    #[test]
    fn markdown_paragraphs_and_list_continuations_stay_together() {
        let blocks = parse_markdown("第一行\n第二行\n\n第二段\n- 第一项\n  续行\n- 第二项");
        assert_eq!(
            blocks,
            vec![
                MarkdownBlock::Paragraph("第一行\n第二行".into()),
                MarkdownBlock::Paragraph("第二段".into()),
                MarkdownBlock::ListItem {
                    indent: 0,
                    marker: "•".into(),
                    text: "第一项 续行".into()
                },
                MarkdownBlock::ListItem {
                    indent: 0,
                    marker: "•".into(),
                    text: "第二项".into()
                },
            ]
        );
    }

    #[test]
    fn unclosed_code_fence_keeps_remaining_lines() {
        let blocks = parse_markdown("```\nline 1\nline 2");
        assert_eq!(
            blocks,
            vec![MarkdownBlock::Code {
                lang: String::new(),
                lines: vec!["line 1".into(), "line 2".into()]
            }]
        );
    }

    fn legacy_tool(id: &str, name: &str, target: &str, status: ToolStatus) -> SessionItem {
        SessionItem::Tool(ToolCallView {
            id: id.into(),
            name: name.into(),
            target: target.into(),
            detail: String::new(),
            intent: String::new(),
            status,
            duration_ms: None,
            summary: String::new(),
            output: String::new(),
        })
    }

    #[test]
    fn session_output_classifies_events_and_groups_markdown() {
        let output = "\
[RPC] omp 已就绪
[工具] bash · cargo test
[工具完成] bash
**第一段**

第二段
[工具失败] edit
[完成] omp 修复结束
[omp info] notice";
        let transcript = parse_session_output(output, MAX_SESSION_LINES);
        assert_eq!(transcript.total_lines, 8);
        assert!(!transcript.truncated);
        assert_eq!(
            transcript.items,
            vec![
                SessionItem::Event(SessionEvent {
                    text: "[RPC] omp 已就绪".into(),
                    tone: SessionTone::Info
                }),
                legacy_tool("legacy-0", "bash", "cargo test", ToolStatus::Done),
                SessionItem::Markdown("**第一段**\n\n第二段".into()),
                legacy_tool("legacy-1", "edit", "", ToolStatus::Error),
                SessionItem::Event(SessionEvent {
                    text: "[完成] omp 修复结束".into(),
                    tone: SessionTone::Success
                }),
                SessionItem::Event(SessionEvent {
                    text: "[omp info] notice".into(),
                    tone: SessionTone::Muted
                }),
            ]
        );
    }

    #[test]
    fn session_output_parses_structured_tools_thinking_and_usage() {
        let start = serde_json::json!({
            "id": "call_1",
            "name": "bash",
            "target": "cargo test",
            "detail": "cargo test",
            "intent": "run tests"
        });
        let end = serde_json::json!({
            "id": "call_1",
            "name": "bash",
            "is_error": false,
            "duration_ms": 1234,
            "summary": "all passed",
            "output": "all passed\n2 tests"
        });
        let failed = serde_json::json!({
            "id": "call_2",
            "name": "edit",
            "is_error": true,
            "duration_ms": 12,
            "summary": "old text not found",
            "output": "old text not found"
        });
        let think = serde_json::json!({"text": "先看代码", "duration_ms": 800});
        let usage = serde_json::json!({
            "model": "claude-sonnet",
            "input": 100,
            "output": 20,
            "cache_read": 50,
            "cache_write": 5,
            "total": 175,
            "cost": 0.0123,
            "duration_ms": 1500
        });
        let output = format!(
            "[工具开始] {start}\n[思考] {think}\n[工具结束] {end}\n[工具结束] {failed}\n[用量] {usage}\n最终答案"
        );
        let transcript = parse_session_output(&output, MAX_SESSION_LINES);
        assert_eq!(transcript.items.len(), 5);
        match &transcript.items[0] {
            SessionItem::Tool(tool) => {
                assert_eq!(tool.id, "call_1");
                assert_eq!(tool.name, "bash");
                assert_eq!(tool.target, "cargo test");
                assert_eq!(tool.detail, "cargo test");
                assert_eq!(tool.intent, "run tests");
                assert_eq!(tool.status, ToolStatus::Done);
                assert_eq!(tool.duration_ms, Some(1234));
                assert_eq!(tool.summary, "all passed");
                assert_eq!(tool.output, "all passed\n2 tests");
            }
            other => panic!("expected tool, got {other:?}"),
        }
        assert_eq!(
            transcript.items[1],
            SessionItem::Thinking(ThinkingBlock {
                text: "先看代码".into(),
                duration_ms: Some(800),
            })
        );
        match &transcript.items[2] {
            SessionItem::Tool(tool) => {
                assert_eq!(tool.id, "call_2");
                assert_eq!(tool.name, "edit");
                assert_eq!(tool.status, ToolStatus::Error);
                assert_eq!(tool.duration_ms, Some(12));
                assert_eq!(tool.summary, "old text not found");
            }
            other => panic!("expected failed tool, got {other:?}"),
        }
        match &transcript.items[3] {
            SessionItem::Usage(usage) => {
                assert_eq!(usage.model, "claude-sonnet");
                assert_eq!(usage.input, 100);
                assert_eq!(usage.output, 20);
                assert_eq!(usage.cache_read, 50);
                assert_eq!(usage.cache_write, 5);
                assert_eq!(usage.total, 175);
                assert!((usage.cost - 0.0123).abs() < 1e-9);
                assert_eq!(usage.duration_ms, Some(1500));
            }
            other => panic!("expected usage, got {other:?}"),
        }
        assert_eq!(
            transcript.items[4],
            SessionItem::Markdown("最终答案".into())
        );
    }

    #[test]
    fn session_output_keeps_only_bounded_tail() {
        let output = (0..10)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let transcript = parse_session_output(&output, 4);
        assert!(transcript.truncated);
        assert_eq!(transcript.total_lines, 10);
        assert_eq!(
            transcript.items,
            vec![SessionItem::Markdown(
                "line 6\nline 7\nline 8\nline 9".into()
            )]
        );
    }

    #[test]
    fn strip_trailing_answer_removes_duplicate_summary() {
        let mut items = vec![
            SessionItem::Event(SessionEvent {
                text: "[omp info] notice".into(),
                tone: SessionTone::Muted,
            }),
            SessionItem::Markdown("**问题原因**：A".into()),
            SessionItem::Event(SessionEvent {
                text: "[完成] omp 修复结束".into(),
                tone: SessionTone::Success,
            }),
        ];
        strip_trailing_answer(&mut items, "**问题原因**：A\n");
        assert_eq!(
            items,
            vec![
                SessionItem::Event(SessionEvent {
                    text: "[omp info] notice".into(),
                    tone: SessionTone::Muted,
                }),
                SessionItem::Event(SessionEvent {
                    text: "[完成] omp 修复结束".into(),
                    tone: SessionTone::Success,
                }),
            ]
        );

        let mut untouched = vec![SessionItem::Markdown("不同的总结".into())];
        strip_trailing_answer(&mut untouched, "最终总结");
        assert_eq!(untouched, vec![SessionItem::Markdown("不同的总结".into())]);
    }
}
