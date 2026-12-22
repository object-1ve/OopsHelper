//! Changelog model and Markdown parser.
//!
//! Inspired by Winc's release notes (`## <version> · <date>` releases, newest
//! first, rendered as inert Markdown) and Magpie's "What's new" notes. The
//! repository-root `CHANGELOG.md` is the single source of truth and is bundled
//! into the binary; the settings modal opens the rendered notes.

/// Bundled changelog text (repository root `CHANGELOG.md`).
pub const CHANGELOG_MD: &str = include_str!("../CHANGELOG.md");

/// Running application version (from `Cargo.toml`).
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// One release entry, e.g. `## 0.1.7 · 2026-12-22`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub date: Option<String>,
    pub sections: Vec<Section>,
}

/// A `### heading` group of bullet items inside a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// Heading text without the leading `### `, e.g. `✨ 新功能`.
    pub heading: String,
    pub items: Vec<String>,
}

/// Inline Markdown supported in changelog bullets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    Bold(String),
    Code(String),
    Link { text: String, url: String },
}

/// The bundled changelog parsed into releases.
pub fn releases() -> Vec<Release> {
    parse(CHANGELOG_MD)
}

/// Parse a changelog document into releases (in document order).
///
/// Only the small Markdown subset used by the changelog is understood:
/// `## version · date` release headers, `### heading` sections, `- ` / `* `
/// bullets with continuation lines. A leading `# title` is ignored. Content
/// is never interpreted as HTML or images.
pub fn parse(text: &str) -> Vec<Release> {
    let mut releases: Vec<Release> = Vec::new();
    let mut section: Option<Section> = None;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(header) = trimmed.strip_prefix("## ") {
            if let Some((version, date)) = parse_release_header(header) {
                if let (Some(release), Some(pending)) = (releases.last_mut(), section.take()) {
                    push_section(release, pending);
                }
                releases.push(Release {
                    version,
                    date,
                    sections: Vec::new(),
                });
                continue;
            }
        }
        if trimmed.starts_with("# ") {
            // Document title before the first release.
            continue;
        }
        let Some(release) = releases.last_mut() else {
            continue;
        };
        if let Some(heading) = trimmed.strip_prefix("### ") {
            if let Some(pending) = section.take() {
                push_section(release, pending);
            }
            section = Some(Section {
                heading: heading.trim().to_string(),
                items: Vec::new(),
            });
            continue;
        }
        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let item = item.trim().to_string();
            match section.as_mut() {
                Some(current) => current.items.push(item),
                None => {
                    section = Some(Section {
                        heading: String::new(),
                        items: vec![item],
                    });
                }
            }
            continue;
        }
        // Continuation line: append to the last bullet, or start a paragraph.
        match section.as_mut() {
            Some(current) => match current.items.last_mut() {
                Some(last) => {
                    last.push(' ');
                    last.push_str(trimmed);
                }
                None => current.items.push(trimmed.to_string()),
            },
            None => {
                section = Some(Section {
                    heading: String::new(),
                    items: vec![trimmed.to_string()],
                });
            }
        }
    }

    if let (Some(release), Some(pending)) = (releases.last_mut(), section.take()) {
        push_section(release, pending);
    }
    releases
}

fn push_section(release: &mut Release, section: Section) {
    if section.items.is_empty() && section.heading.is_empty() {
        return;
    }
    release.sections.push(section);
}

/// Parse a release header body (`0.1.0 · 2026-12-21`, `0.1.0 - 2026-12-21` or
/// just `0.1.0`). The version must start with a digit and contain only ASCII
/// letters, digits, `.`, `-` and `+` (same rule as Winc's release notes).
fn parse_release_header(header: &str) -> Option<(String, Option<String>)> {
    let header = header.trim();
    let mut parts = header.splitn(2, char::is_whitespace);
    let version = parts.next()?.trim();
    let valid = version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'));
    if !valid {
        return None;
    }
    let rest = parts.next().unwrap_or("").trim();
    let date = if rest.is_empty() {
        None
    } else {
        Some(
            rest.strip_prefix('·')
                .or_else(|| rest.strip_prefix('—'))
                .or_else(|| rest.strip_prefix('-'))
                .unwrap_or(rest)
                .trim()
                .to_string(),
        )
    };
    Some((version.to_string(), date.filter(|date| !date.is_empty())))
}

/// Parse inline Markdown: `**bold**`, `` `code` `` and `[text](url)`.
/// Unmatched markers and images (`![alt](url)`) stay plain text.
pub fn parse_inline(text: &str) -> Vec<Inline> {
    let mut out: Vec<Inline> = Vec::new();
    let mut plain = String::new();
    let mut rest = text;

    fn flush(out: &mut Vec<Inline>, plain: &mut String) {
        if !plain.is_empty() {
            out.push(Inline::Text(std::mem::take(plain)));
        }
    }

    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("![") {
            // Images are shown as literal text, never fetched.
            plain.push_str("![");
            rest = after;
            continue;
        }
        if let Some(after) = rest.strip_prefix("**") {
            if let Some(end) = after.find("**") {
                if end > 0 {
                    flush(&mut out, &mut plain);
                    out.push(Inline::Bold(after[..end].to_string()));
                    rest = &after[end + 2..];
                    continue;
                }
            }
            plain.push_str("**");
            rest = after;
            continue;
        }
        if let Some(after) = rest.strip_prefix('`') {
            if let Some(end) = after.find('`') {
                if end > 0 {
                    flush(&mut out, &mut plain);
                    out.push(Inline::Code(after[..end].to_string()));
                    rest = &after[end + 1..];
                    continue;
                }
            }
            plain.push('`');
            rest = after;
            continue;
        }
        if let Some(after) = rest.strip_prefix('[') {
            if let Some(close) = after.find(']') {
                let label = &after[..close];
                let after_label = &after[close + 1..];
                if let Some(after_paren) = after_label.strip_prefix('(') {
                    if let Some(end) = after_paren.find(')') {
                        let url = after_paren[..end].trim();
                        if url.starts_with("http://") || url.starts_with("https://") {
                            flush(&mut out, &mut plain);
                            out.push(Inline::Link {
                                text: label.to_string(),
                                url: url.to_string(),
                            });
                            rest = &after_paren[end + 1..];
                            continue;
                        }
                    }
                }
            }
            plain.push('[');
            rest = after;
            continue;
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        plain.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    flush(&mut out, &mut plain);
    if out.is_empty() {
        out.push(Inline::Text(String::new()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_changelog_lists_releases_newest_first() {
        let releases = releases();
        assert!(releases.len() >= 2);
        assert!(releases[0].date.is_some());
        // Release builds sync Cargo.toml from the tag before compiling, so the
        // running version must have an entry in the bundled changelog.
        assert!(
            releases
                .iter()
                .any(|release| release.version == current_version())
        );
        assert!(
            releases
                .windows(2)
                .all(|pair| version_tuple(&pair[0].version) > version_tuple(&pair[1].version))
        );
        // At least one bundled release exercises multi-section parsing,
        // including the localized "新功能" heading. Patch releases may only
        // contain a single 修复 section, so don't require it on the newest one.
        let rich = releases
            .iter()
            .max_by_key(|release| release.sections.len())
            .expect("releases is non-empty");
        assert!(rich.sections.len() >= 3, "{:?}", rich.sections);
        assert!(
            rich.sections
                .iter()
                .any(|section| section.heading.contains("新功能"))
        );
        for release in &releases {
            assert!(release.date.is_some(), "{}", release.version);
            assert!(!release.sections.is_empty(), "{}", release.version);
            assert!(
                release
                    .sections
                    .iter()
                    .all(|section| !section.items.is_empty()),
                "{}",
                release.version
            );
        }
    }

    fn version_tuple(version: &str) -> (u32, u32, u32) {
        let mut parts = version.split('.').map(|part| part.parse().unwrap_or(0));
        (
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
        )
    }

    #[test]
    fn parses_releases_sections_and_continuation_lines() {
        let text = "\
# 标题

## 0.2.0 · 2026-12-20

### ✨ 新功能
- 第一条
  续行内容
- 第二条

### 🐛 修复
* 星号列表

## 0.1.0 · 2026-12-01

- 无分节条目
";
        let releases = parse(text);
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].version, "0.2.0");
        assert_eq!(releases[0].date.as_deref(), Some("2026-12-20"));
        assert_eq!(releases[0].sections.len(), 2);
        assert_eq!(releases[0].sections[0].heading, "✨ 新功能");
        assert_eq!(
            releases[0].sections[0].items,
            vec!["第一条 续行内容".to_string(), "第二条".to_string()]
        );
        assert_eq!(releases[0].sections[1].items, vec!["星号列表".to_string()]);
        assert_eq!(releases[1].version, "0.1.0");
        assert_eq!(releases[1].sections[0].heading, "");
        assert_eq!(releases[1].sections[0].items, vec!["无分节条目".to_string()]);
    }

    #[test]
    fn ignores_non_version_headers_and_blank_text() {
        assert!(parse("").is_empty());
        assert!(parse("## 不是版本 · 2026-12-21\n- x").is_empty());
        assert!(parse("随便一段文字").is_empty());
    }

    #[test]
    fn release_header_accepts_date_separators() {
        assert_eq!(
            parse_release_header("1.2.3 · 2026-12-21"),
            Some(("1.2.3".into(), Some("2026-12-21".into())))
        );
        assert_eq!(
            parse_release_header("1.2.3 - 2026-12-21"),
            Some(("1.2.3".into(), Some("2026-12-21".into())))
        );
        assert_eq!(parse_release_header("1.2.3"), Some(("1.2.3".into(), None)));
        assert_eq!(parse_release_header("v1.2.3 · 2026-12-21"), None);
    }

    #[test]
    fn parses_inline_bold_code_links_and_literal_images() {
        let segments = parse_inline(
            "**发布**：合并 `oopshelper/issue-1` 到 [main](https://github.com/o/r)，见 ![图](https://x/y.png)",
        );
        assert_eq!(
            segments,
            vec![
                Inline::Bold("发布".into()),
                Inline::Text("：合并 ".into()),
                Inline::Code("oopshelper/issue-1".into()),
                Inline::Text(" 到 ".into()),
                Inline::Link {
                    text: "main".into(),
                    url: "https://github.com/o/r".into()
                },
                Inline::Text("，见 ![图](https://x/y.png)".into()),
            ]
        );
        // Unmatched markers and non-http links stay literal.
        assert_eq!(
            parse_inline("未闭合 **粗体 和 `代码"),
            vec![Inline::Text("未闭合 **粗体 和 `代码".into())]
        );
        assert_eq!(
            parse_inline("[x](javascript:alert(1))"),
            vec![Inline::Text("[x](javascript:alert(1))".into())]
        );
    }
}
