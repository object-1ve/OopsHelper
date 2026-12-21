//! Lightweight Markdown and omp session transcript rendering.
//!
//! omp's RPC stream mixes streamed assistant text (Markdown) with bracketed
//! tool/status lines. This module classifies those lines, parses the Markdown
//! subset used by assistant replies, and renders both as GPUI elements.

use std::ops::Range;

use gpui::{
    Div, ElementId, FontWeight, HighlightStyle, InteractiveText, SharedString, StyledText,
    UnderlineStyle, div, prelude::*, px, rgb,
};

use crate::changelog::{Inline, parse_inline};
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
    Tool,
    Muted,
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SessionEvent {
    pub text: String,
    pub tone: SessionTone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SessionItem {
    Event(SessionEvent),
    Markdown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SessionTranscript {
    pub items: Vec<SessionItem>,
    pub total_lines: usize,
    pub truncated: bool,
}

fn classify_event(line: &str) -> Option<SessionEvent> {
    let trimmed = line.trim();
    let tone = if trimmed.starts_with("[工具]") {
        SessionTone::Tool
    } else if trimmed.starts_with("[工具失败]")
        || trimmed.starts_with("[失败]")
        || trimmed.starts_with("[扩展错误]")
        || trimmed.starts_with("[stderr]")
        || trimmed.starts_with("[中止]")
    {
        SessionTone::Error
    } else if trimmed.starts_with("[完成]") {
        SessionTone::Success
    } else if trimmed.starts_with("[RPC]")
        || trimmed.starts_with("[图片]")
        || trimmed.starts_with("[重试]")
        || trimmed.starts_with("[进展]")
        || trimmed.starts_with("[继续]")
    {
        SessionTone::Info
    } else if trimmed.starts_with("[工具完成]")
        || trimmed.starts_with("[已停止]")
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

/// Split raw omp RPC output into status/tool events and contiguous assistant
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

    for line in &all_lines[start..] {
        if let Some(event) = classify_event(line) {
            flush_markdown(&mut items, &mut markdown);
            items.push(SessionItem::Event(event));
        } else if line.trim().is_empty() {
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

/// Render a classified session transcript into stacked rows.
pub(super) fn render_session_items(items: &[SessionItem], id_counter: &mut u64) -> Vec<Div> {
    items
        .iter()
        .map(|item| match item {
            SessionItem::Event(event) => {
                let color = match event.tone {
                    SessionTone::Tool => theme::TEXT_MUTED,
                    SessionTone::Muted => theme::TEXT_DIM,
                    SessionTone::Info => theme::ACCENT,
                    SessionTone::Success => theme::OPEN,
                    SessionTone::Error => theme::ERROR,
                };
                let line = div()
                    .w_full()
                    .min_w(px(0.))
                    .font_family("Consolas")
                    .text_size(px(11.))
                    .line_height(px(17.))
                    .text_color(rgb(color))
                    .child(event.text.clone());
                if event.tone == SessionTone::Tool {
                    line.truncate()
                } else {
                    line
                }
            }
            SessionItem::Markdown(text) => render_markdown(text, id_counter, 12.0, 19.0),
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
                SessionItem::Event(SessionEvent {
                    text: "[工具] bash · cargo test".into(),
                    tone: SessionTone::Tool
                }),
                SessionItem::Event(SessionEvent {
                    text: "[工具完成] bash".into(),
                    tone: SessionTone::Muted
                }),
                SessionItem::Markdown("**第一段**\n\n第二段".into()),
                SessionItem::Event(SessionEvent {
                    text: "[工具失败] edit".into(),
                    tone: SessionTone::Error
                }),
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
                text: "[工具完成] bash".into(),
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
                    text: "[工具完成] bash".into(),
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
