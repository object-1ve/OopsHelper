//! Prompt templates handed to omp for fixing and resuming GitHub issues.

use crate::github::Issue;

/// Cap for the issue body embedded into the prompt (characters).
pub(super) const MAX_BODY_CHARS: usize = 60_000;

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

    format!(
        "你正在本地仓库中修复一个 GitHub issue：{repo}#{number} — {title}\n\n\
{context}\n\n\
## 任务要求\n\
1. 先运行 `git status` 确认工作区和当前分支状态；基于当前 HEAD 创建并切换到分支 `oopshelper/issue-{number}`（若该分支已存在则直接切换）。\n\
2. 阅读并理解 issue 描述，定位相关代码，做出最小且正确的修复。\n\
3. 运行仓库中相关的测试或检查命令验证修改。\n\
4. 完成后确保所有修改已在分支 `oopshelper/issue-{number}` 上提交（`git add` + `git commit`）。\n\
5. 不要执行 `git push`，不要向远端推送分支或创建 PR。\n\
6. 完成后用简洁中文总结：问题原因、修改的文件、验证结果。\n\n\
## Issue 正文\n{body}\n",
        repo = repo,
        number = issue.number,
        title = issue.title,
        context = issue_context(repo, issue),
        body = body,
    )
}

/// Prompt used when an interrupted session is resumed with `--session-id`.
pub fn build_resume_prompt(repo: &str, issue: &Issue) -> String {
    format!(
        "继续修复 GitHub issue：{repo}#{number} — {title}\n\n\
{context}\n\n\
此前的 omp 会话被暂停（OopsHelper 关闭），请不要从头重做：\n\
1. 先检查 `git status`、当前分支 `oopshelper/issue-{number}` 和已有修改，判断哪些步骤已经完成。\n\
2. 继续完成剩余的修复；如果已经修好，则补跑相关测试或检查确认。\n\
3. 完成后确保所有修改已在分支 `oopshelper/issue-{number}` 上提交。\n\
4. 仍然不要执行 `git push`，不要创建 PR。\n\
5. 完成后用简洁中文总结：问题原因、修改的文件、验证结果，以及仍未完成的事项（如果有）。\n",
        repo = repo,
        number = issue.number,
        title = issue.title,
        context = issue_context(repo, issue),
    )
}
