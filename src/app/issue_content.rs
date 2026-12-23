//! Issue description and reply content rendering.
//!
//! Parses Markdown and HTML `<img>` tags into Markdown text segments plus
//! image segments so issue bodies/replies can be rendered inline with
//! downloaded images instead of jumping to the hosting site.

use std::collections::HashMap;
use std::path::PathBuf;

use gpui::{
    AnyElement, Context, Div, ObjectFit, StyledImage, div, img, prelude::*, px, rgb,
};

use super::OopsHelper;
use super::markdown::render_markdown;
use crate::theme;

#[derive(Debug, Clone)]
pub(super) enum ImageState {
    Loading,
    Ready(PathBuf),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ContentSegment {
    Markdown(String),
    Image { url: String, alt: String },
}

fn decode_html_entities(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

/// Extract an HTML attribute value (case-insensitive name) from tag attributes.
fn extract_html_attr(attrs: &str, target: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if name_start == i {
            i += 1;
            continue;
        }
        let name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() {
                let value = if bytes[i] == b'"' || bytes[i] == b'\'' {
                    let quote = bytes[i];
                    i += 1;
                    let value_start = i;
                    while i < bytes.len() && bytes[i] != quote {
                        i += 1;
                    }
                    let value = attrs[value_start..i].to_string();
                    if i < bytes.len() {
                        i += 1;
                    }
                    value
                } else {
                    let value_start = i;
                    while i < bytes.len()
                        && !bytes[i].is_ascii_whitespace()
                        && bytes[i] != b'>'
                    {
                        i += 1;
                    }
                    attrs[value_start..i].to_string()
                };
                if name.eq_ignore_ascii_case(target) {
                    return Some(value);
                }
            }
        } else if name.eq_ignore_ascii_case(target) {
            return Some(String::new());
        }
    }
    None
}

/// Find the next HTML `<img ...>` tag, returning `(start, end, src, alt)`.
fn find_html_img(text: &str, from: usize) -> Option<(usize, usize, String, String)> {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut search = from;
    while search < lower.len() {
        let rel = lower[search..].find("<img")?;
        let start = search + rel;
        let after = start + 4;
        match bytes.get(after).copied() {
            Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/') => {}
            _ => {
                search = after;
                continue;
            }
        }
        let mut i = after;
        let mut quote: Option<u8> = None;
        let mut closed = None;
        while i < bytes.len() {
            let byte = bytes[i];
            match quote {
                Some(q) => {
                    if byte == q {
                        quote = None;
                    }
                }
                None => {
                    if byte == b'"' || byte == b'\'' {
                        quote = Some(byte);
                    } else if byte == b'>' {
                        closed = Some(i);
                        break;
                    }
                }
            }
            i += 1;
        }
        let close = closed?;
        let attrs = &text[after..close];
        let src = extract_html_attr(attrs, "src");
        let alt = extract_html_attr(attrs, "alt").unwrap_or_default();
        if let Some(src) = src {
            let src = decode_html_entities(src.trim());
            if !src.is_empty() {
                return Some((start, close + 1, src, decode_html_entities(alt.trim())));
            }
        }
        search = close + 1;
    }
    None
}

fn parse_markdown_image_url(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('<') {
        if let Some((url, _)) = rest.split_once('>') {
            return url.trim().to_string();
        }
    }
    raw.split_whitespace().next().unwrap_or("").to_string()
}

/// Find the next Markdown `![alt](url)` image, returning `(start, end, url, alt)`.
fn find_markdown_image(text: &str, from: usize) -> Option<(usize, usize, String, String)> {
    let mut search = from;
    while let Some(rel) = text[search..].find("![") {
        let start = search + rel;
        let after_alt = start + 2;
        let close_rel = text[after_alt..].find(']')?;
        let close = after_alt + close_rel;
        let after = close + 1;
        let Some(rest) = text[after..].strip_prefix('(') else {
            search = after;
            continue;
        };
        let paren_rel = rest.find(')')?;
        let raw_url = &rest[..paren_rel];
        let end = after + 1 + paren_rel + 1;
        let url = parse_markdown_image_url(raw_url);
        if !url.is_empty() {
            let alt = text[after_alt..close].trim().to_string();
            return Some((start, end, decode_html_entities(&url), alt));
        }
        search = end;
    }
    None
}

fn flush_markdown(segments: &mut Vec<ContentSegment>, markdown: &mut String) {
    if !markdown.trim().is_empty() {
        segments.push(ContentSegment::Markdown(std::mem::take(markdown)));
    } else {
        markdown.clear();
    }
}

/// Split issue/reply content into Markdown text and inline image segments.
/// Images inside fenced code blocks are left untouched as code.
pub(super) fn parse_content_segments(text: &str) -> Vec<ContentSegment> {
    let mut segments = Vec::new();
    let mut markdown = String::new();
    let mut in_fence = false;

    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            markdown.push_str(line);
            markdown.push('\n');
            continue;
        }
        if in_fence {
            markdown.push_str(line);
            markdown.push('\n');
            continue;
        }

        let mut rest = line;
        loop {
            let html = find_html_img(rest, 0);
            let md = find_markdown_image(rest, 0);
            let found = match (html, md) {
                (Some(h), Some(m)) => {
                    if h.0 <= m.0 {
                        Some(h)
                    } else {
                        Some(m)
                    }
                }
                (Some(h), None) => Some(h),
                (None, Some(m)) => Some(m),
                (None, None) => None,
            };
            let Some((start, end, url, alt)) = found else {
                markdown.push_str(rest);
                break;
            };
            markdown.push_str(&rest[..start]);
            flush_markdown(&mut segments, &mut markdown);
            segments.push(ContentSegment::Image { url, alt });
            rest = &rest[end..];
        }
        if !markdown.is_empty() {
            markdown.push('\n');
        }
    }
    flush_markdown(&mut segments, &mut markdown);
    segments
}

/// All image URLs referenced by a body or reply, in order and deduplicated.
pub(super) fn extract_image_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    for segment in parse_content_segments(text) {
        if let ContentSegment::Image { url, .. } = segment {
            if !urls.contains(&url) {
                urls.push(url);
            }
        }
    }
    urls
}

fn render_image(path: PathBuf) -> AnyElement {
    img(path)
        .w_full()
        .max_h(px(520.))
        .object_fit(ObjectFit::Contain)
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(theme::BORDER_SOFT))
        .into_any_element()
}

fn render_image_placeholder(message: &str, alt: &str, error: Option<&str>) -> AnyElement {
    let mut box_div = div()
        .w_full()
        .p(px(12.))
        .rounded(px(6.))
        .bg(rgb(theme::FRAME))
        .border_1()
        .border_color(rgb(theme::BORDER_SOFT))
        .flex()
        .flex_col()
        .gap(px(3.))
        .text_size(px(11.))
        .text_color(rgb(theme::TEXT_MUTED))
        .child(message.to_string());
    if !alt.trim().is_empty() {
        box_div = box_div.child(format!("图片：{}", alt.trim()));
    }
    if let Some(error) = error {
        box_div = box_div.child(div().text_color(rgb(theme::ERROR)).child(error.to_string()));
    }
    box_div.into_any_element()
}

fn render_failed_image(
    repo: &str,
    url: String,
    alt: String,
    error: String,
    id: u64,
    cx: &mut Context<OopsHelper>,
) -> AnyElement {
    let repo_for_click = repo.to_string();
    let url_for_click = url.clone();
    let label = if alt.trim().is_empty() {
        "图片加载失败".to_string()
    } else {
        format!("图片加载失败：{}", alt.trim())
    };
    let retry = div()
        .id(format!("retry-image-{id}"))
        .px(px(8.))
        .py(px(3.))
        .rounded(px(5.))
        .border_1()
        .border_color(rgb(theme::BORDER))
        .bg(rgb(theme::CARD))
        .text_size(px(11.))
        .text_color(rgb(theme::ACCENT))
        .cursor_pointer()
        .hover(|style| style.bg(rgb(theme::HOVER)))
        .child("重试")
        .on_click(cx.listener(move |this, _, _, cx| {
            this.retry_image(repo_for_click.clone(), url_for_click.clone(), cx)
        }));
    div()
        .w_full()
        .p(px(12.))
        .rounded(px(6.))
        .bg(rgb(theme::FRAME))
        .border_1()
        .border_color(rgb(theme::BORDER_SOFT))
        .flex()
        .flex_col()
        .gap(px(4.))
        .text_size(px(11.))
        .text_color(rgb(theme::TEXT_MUTED))
        .child(label)
        .child(div().text_color(rgb(theme::ERROR)).child(error))
        .child(
            div()
                .text_size(px(10.))
                .text_color(rgb(theme::TEXT_DIM))
                .child(url),
        )
        .child(div().flex().child(retry))
        .into_any_element()
}

/// Render issue description or reply content with Markdown and inline images.
pub(super) fn render_issue_content(
    repo: &str,
    text: &str,
    images: &HashMap<String, ImageState>,
    id_counter: &mut u64,
    base_size: f32,
    line_height: f32,
    cx: &mut Context<OopsHelper>,
) -> Div {
    let mut container = div().w_full().min_w(px(0.)).flex().flex_col().gap(px(8.));
    for segment in parse_content_segments(text) {
        let child = match segment {
            ContentSegment::Markdown(markdown) => {
                render_markdown(&markdown, id_counter, base_size, line_height).into_any_element()
            }
            ContentSegment::Image { url, alt } => match images.get(&url) {
                Some(ImageState::Ready(path)) => render_image(path.clone()),
                Some(ImageState::Failed(error)) => {
                    let id = *id_counter;
                    *id_counter += 1;
                    render_failed_image(repo, url, alt, error.clone(), id, cx)
                }
                Some(ImageState::Loading) | None => {
                    render_image_placeholder("正在加载图片…", &alt, None)
                }
            },
        };
        container = container.child(child);
    }
    container
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_html_and_markdown_image_urls() {
        let body = "before\n<img width=\"1967\" height=\"188\" alt=\"shot\" src=\"https://github.com/user-attachments/assets/a?x=1&amp;y=2\" />\n![alt text](https://example.com/b.png \"title\")\n```html\n<img src=\"https://ignored.example/c.png\">\n![ignored](https://ignored.example/d.png)\n```";
        assert_eq!(
            extract_image_urls(body),
            vec![
                "https://github.com/user-attachments/assets/a?x=1&y=2".to_string(),
                "https://example.com/b.png".to_string(),
            ]
        );
    }

    #[test]
    fn segments_keep_markdown_around_images() {
        let segments = parse_content_segments(
            "hello\n<img src='https://x/a.png' alt='A'>\nworld",
        );
        assert_eq!(
            segments,
            vec![
                ContentSegment::Markdown("hello\n".into()),
                ContentSegment::Image {
                    url: "https://x/a.png".into(),
                    alt: "A".into(),
                },
                ContentSegment::Markdown("world\n".into()),
            ]
        );
    }

    #[test]
    fn html_attributes_support_unquoted_and_uppercase_names() {
        let segments = parse_content_segments("<IMG ALT=Shot SRC=https://x/u.png >");
        assert_eq!(
            segments,
            vec![ContentSegment::Image {
                url: "https://x/u.png".into(),
                alt: "Shot".into(),
            }]
        );
    }
}
