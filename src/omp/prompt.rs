//! Prompt templates handed to omp for fixing and resuming issues.

use crate::forge::{Issue, Platform};

/// Cap for the issue body embedded into the prompt (characters).
pub(super) const MAX_BODY_CHARS: usize = 60_000;

/// Cap for issue-body images attached to one omp prompt.
pub const MAX_ISSUE_IMAGES: usize = 8;

fn decode_html_entities(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

fn push_image_url(urls: &mut Vec<String>, raw: &str) {
    let decoded = decode_html_entities(raw.trim());
    let url = decoded.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return;
    }
    if urls.len() < MAX_ISSUE_IMAGES && !urls.iter().any(|existing| existing == url) {
        urls.push(url.to_string());
    }
}

/// Extract the value of an HTML attribute (case-insensitive name) from one tag.
fn html_attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut from = 0;
    while let Some(rel) = lower[from..].find(name) {
        let start = from + rel;
        from = start + name.len();
        if start > 0 && !bytes[start - 1].is_ascii_whitespace() {
            continue;
        }
        let mut idx = from;
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() || bytes[idx] != b'=' {
            continue;
        }
        idx += 1;
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() {
            return None;
        }
        let quote = bytes[idx];
        if quote == b'"' || quote == b'\'' {
            let rest = &tag[idx + 1..];
            let end = rest.find(quote as char)?;
            return Some(rest[..end].to_string());
        }
        let rest = &tag[idx..];
        let end = rest
            .find(|ch: char| ch.is_ascii_whitespace() || ch == '>')
            .unwrap_or(rest.len());
        return Some(rest[..end].to_string());
    }
    None
}

/// Extract image URLs referenced by an issue body: HTML `<img src="...">`
/// (as GitHub renders uploaded screenshots) and Markdown `![alt](url)`.
pub fn extract_image_urls(body: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let lower = body.to_ascii_lowercase();

    let mut search_from = 0;
    while search_from < lower.len() {
        let Some(rel) = lower[search_from..].find("<img") else {
            break;
        };
        let start = search_from + rel;
        let after_name = start + 4;
        let boundary = lower[after_name..].chars().next();
        if !matches!(boundary, Some(ch) if ch.is_ascii_whitespace() || ch == '>' || ch == '/') {
            search_from = after_name;
            continue;
        }
        let Some(end_rel) = lower[after_name..].find('>') else {
            break;
        };
        let tag_end = after_name + end_rel;
        let tag = &body[start..tag_end];
        if let Some(src) = html_attr(tag, "src") {
            push_image_url(&mut urls, &src);
        }
        search_from = tag_end + 1;
    }

    let mut idx = 0;
    while let Some(rel) = body[idx..].find("![") {
        let start = idx + rel;
        let rest = &body[start + 2..];
        let Some(close_rel) = rest.find(']') else {
            break;
        };
        let after = &rest[close_rel + 1..];
        if let Some(after_paren) = after.strip_prefix('(') {
            if let Some(end_rel) = after_paren.find(')') {
                let inner = after_paren[..end_rel].trim();
                let candidate = inner
                    .strip_prefix('<')
                    .and_then(|value| value.split_once('>').map(|(url, _)| url))
                    .unwrap_or_else(|| inner.split_whitespace().next().unwrap_or(""));
                push_image_url(&mut urls, candidate);
            }
        }
        idx = start + 2;
    }

    urls.truncate(MAX_ISSUE_IMAGES);
    urls
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max_chars).collect();
    clipped.push_str("\n\n…（正文过长，已截断）");
    clipped
}

fn issue_context(repo: &str, issue: &Issue) -> String {
    let author = issue
        .user
        .as_ref()
        .map(|user| user.login.as_str())
        .unwrap_or("unknown");
    let labels = if issue.labels.is_empty() {
        "无".to_string()
    } else {
        issue
            .labels
            .iter()
            .map(|label| label.name.as_str())
            .collect::<Vec<_>>()
            .join("、")
    };
    format!(
        "仓库：{repo}\nIssue：{repo}#{number} — {title}\n链接：{url}\n作者：@{author}\n标签：{labels}",
        number = issue.number,
        title = issue.title,
        url = issue.html_url,
    )
}

/// Build the initial prompt handed to omp: create a local branch, fix the issue,
/// verify and summarize; never push.
pub fn build_prompt(repo: &str, issue: &Issue) -> String {
    let raw_body = issue.body.as_deref().unwrap_or("").trim();
    let body = if raw_body.is_empty() {
        "（无正文）".to_string()
    } else {
        truncate_chars(raw_body, MAX_BODY_CHARS)
    };
    let image_count = extract_image_urls(raw_body).len();
    let platform = Platform::from_repo(repo);
    let image_note = if image_count > 0 {
        format!(
            "\n\n（提示：Issue 正文中的 {image_count} 张图片已作为附件随本条消息一并发送，请直接查看附件中的图片内容，不要尝试用命令行下载需要鉴权的图片链接。）"
        )
    } else {
        String::new()
    };

    format!(
        "你正在本地仓库中修复一个 {platform} issue：{repo}#{number} — {title}\n\n\
{context}\n\n\
## 任务要求\n\
1. 先运行 `git status` 确认工作区和当前分支状态；基于当前 HEAD 创建并切换到分支 `oopshelper/issue-{number}`（若该分支已存在则直接切换）。\n\
2. 阅读并理解 issue 描述，定位相关代码，做出最小且正确的修复。\n\
3. 运行仓库中相关的测试或检查命令验证修改。\n\
4. 完成后确保所有修改已在分支 `oopshelper/issue-{number}` 上提交（`git add` + `git commit`）。\n\
5. 不要执行 `git push`，不要向远端推送分支或创建 PR。\n\
6. 完成后用简洁中文总结：问题原因、修改的文件、验证结果。\n\n\
## Issue 正文\n{body}{image_note}\n",
        repo = repo,
        platform = platform.label(),
        number = issue.number,
        title = issue.title,
        context = issue_context(repo, issue),
        body = body,
        image_note = image_note,
    )
}

/// Prompt used when an interrupted session is resumed with `--session-id`.
pub fn build_resume_prompt(repo: &str, issue: &Issue) -> String {
    let platform = Platform::from_repo(repo);
    format!(
        "继续修复 {platform} issue：{repo}#{number} — {title}\n\n\
{context}\n\n\
此前的 omp 会话被暂停（OopsHelper 关闭），请不要从头重做：\n\
1. 先检查 `git status`、当前分支 `oopshelper/issue-{number}` 和已有修改，判断哪些步骤已经完成。\n\
2. 继续完成剩余的修复；如果已经修好，则补跑相关测试或检查确认。\n\
3. 完成后确保所有修改已在分支 `oopshelper/issue-{number}` 上提交。\n\
4. 仍然不要执行 `git push`，不要创建 PR。\n\
5. 完成后用简洁中文总结：问题原因、修改的文件、验证结果，以及仍未完成的事项（如果有）。\n",
        repo = repo,
        platform = platform.label(),
        number = issue.number,
        title = issue.title,
        context = issue_context(repo, issue),
    )
}
