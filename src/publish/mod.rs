//! Publish completed omp fixes: merge each issue branch into the base branch,
//! push once with a single new `v*` tag (which triggers the repo's
//! release/packaging Action), then reply to every issue and optionally close it.
//!
//! A batch publish produces exactly one tag for all merged branches.

mod git;
#[cfg(test)]
mod tests;

use std::fmt::Display;
use std::path::Path;

use crate::forge::{self, CommentInfo, IssueNumber, RepoRef};

use self::git::{detect_base_branch, git, git_net, resolve_tag};

/// One issue to include in a publish (single or batch).
pub struct PublishItem<'a> {
    pub number: IssueNumber,
    pub final_answer: &'a str,
    pub existing_comment_id: Option<u64>,
}

pub struct PublishBatchRequest<'a> {
    pub repo: &'a str,
    pub repo_dir: &'a Path,
    pub items: Vec<PublishItem<'a>>,
    pub token: &'a str,
    pub close_issues: bool,
}

/// Per-issue progress made before a failure, so the UI can persist partial
/// results (merged commit / posted comment / closed issue) and retry safely.
#[derive(Debug, Clone, Default)]
pub struct PublishItemProgress {
    pub number: IssueNumber,
    pub commit_hash: Option<String>,
    pub comment: Option<CommentInfo>,
    pub closed: bool,
}

/// Batch progress made before a failure (shared base branch + tag, per-item state).
#[derive(Debug, Clone, Default)]
pub struct PublishBatchProgress {
    pub base_branch: Option<String>,
    pub tag: Option<String>,
    pub items: Vec<PublishItemProgress>,
}

#[derive(Debug)]
pub struct PublishItemOutcome {
    pub number: IssueNumber,
    pub commit_hash: String,
    pub comment: CommentInfo,
    pub closed: bool,
}

#[derive(Debug)]
pub struct PublishBatchOutcome {
    pub base_branch: String,
    pub tag: String,
    pub items: Vec<PublishItemOutcome>,
}

#[derive(Debug)]
pub struct PublishBatchError {
    pub progress: PublishBatchProgress,
    pub message: String,
}

pub fn publish_batch(req: &PublishBatchRequest<'_>) -> Result<PublishBatchOutcome, PublishBatchError> {
    publish_batch_with_api(&forge::api_base_for_repo(req.repo), true, req)
}

fn publish_batch_with_api(
    api_base: &str,
    use_proxy: bool,
    req: &PublishBatchRequest<'_>,
) -> Result<PublishBatchOutcome, PublishBatchError> {
    let mut progress = PublishBatchProgress {
        items: req
            .items
            .iter()
            .map(|item| PublishItemProgress {
                number: item.number.clone(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let fail = |progress: PublishBatchProgress, message: String| PublishBatchError { progress, message };

    if req.items.is_empty() {
        return Err(fail(progress, "没有可发布的 issue".to_string()));
    }
    let Some(repo_ref) = RepoRef::parse(req.repo) else {
        return Err(fail(progress, format!("无效仓库：{}", req.repo)));
    };

    let repo_dir = req.repo_dir;
    if !repo_dir.is_dir() || !repo_dir.join(".git").exists() {
        return Err(fail(
            progress,
            format!("本地仓库路径无效：{}", repo_dir.display()),
        ));
    }
    let dirty = match git(repo_dir, &["status", "--porcelain"]) {
        Ok(out) => out,
        Err(err) => return Err(fail(progress, err)),
    };
    if !dirty.trim().is_empty() {
        return Err(fail(
            progress,
            "本地仓库有未提交的修改，请先提交或还原后再发布。".to_string(),
        ));
    }

    // Validate every fix branch before touching the working tree.
    let mut fix_branches = Vec::with_capacity(req.items.len());
    for item in &req.items {
        let fix_branch = format!("oopshelper/issue-{}", item.number);
        if let Err(err) = git(
            repo_dir,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{fix_branch}"),
            ],
        ) {
            return Err(fail(
                progress,
                format!("未找到本地修复分支 {fix_branch}：{err}"),
            ));
        }
        fix_branches.push(fix_branch);
    }

    let base_branch = match detect_base_branch(repo_dir) {
        Ok(branch) => branch,
        Err(message) => return Err(fail(progress, message)),
    };
    progress.base_branch = Some(base_branch.clone());

    if let Err(message) = git_net(repo_dir, &["fetch", "origin", "--tags"], &repo_ref, req.token) {
        return Err(fail(progress, format!("同步远端失败：{message}")));
    }

    if let Err(message) = git(repo_dir, &["checkout", &base_branch]) {
        return Err(fail(
            progress,
            format!("切换到 {base_branch} 失败：{message}"),
        ));
    }

    let origin_base = format!("origin/{base_branch}");
    if git(
        repo_dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/remotes/{origin_base}"),
        ],
    )
    .is_ok()
    {
        if let Err(message) = git(repo_dir, &["merge", "--ff-only", &origin_base]) {
            return Err(fail(
                progress,
                format!("本地 {base_branch} 无法快进到 {origin_base}（可能已分叉）：{message}"),
            ));
        }
    }

    // Merge every fix branch into the base branch; each issue's comment points
    // at that branch's own tip commit (stable across retries), while the single
    // release tag points at the final base HEAD below.
    for (index, fix_branch) in fix_branches.iter().enumerate() {
        if git(repo_dir, &["merge", "--ff-only", fix_branch]).is_err() {
            if let Err(message) = git(repo_dir, &["merge", "--no-edit", fix_branch]) {
                let _ = git(repo_dir, &["merge", "--abort"]);
                return Err(fail(
                    progress,
                    format!("合并 {fix_branch} 到 {base_branch} 失败：{message}"),
                ));
            }
        }
        let commit_hash = match git(repo_dir, &["rev-parse", &format!("refs/heads/{fix_branch}")]) {
            Ok(hash) => hash,
            Err(message) => return Err(fail(progress, message)),
        };
        progress.items[index].commit_hash = Some(commit_hash);
    }

    let final_head = match git(repo_dir, &["rev-parse", "HEAD"]) {
        Ok(hash) => hash,
        Err(message) => return Err(fail(progress, message)),
    };

    // One release tag for the whole batch, pointing at the final base HEAD.
    let tag = match resolve_tag(repo_dir, &final_head, &repo_ref, req.token) {
        Ok(tag) => tag,
        Err(message) => return Err(fail(progress, message)),
    };
    progress.tag = Some(tag.clone());

    if let Err(message) = git_net(
        repo_dir,
        &["push", "origin", &format!("refs/heads/{base_branch}")],
        &repo_ref,
        req.token,
    ) {
        return Err(fail(
            progress,
            format!("推送 {base_branch} 失败：{message}"),
        ));
    }
    if let Err(message) = git_net(
        repo_dir,
        &["push", "origin", &format!("refs/tags/{tag}")],
        &repo_ref,
        req.token,
    ) {
        return Err(fail(progress, format!("推送标签 {tag} 失败：{message}")));
    }

    let mut outcomes = Vec::with_capacity(req.items.len());
    for (index, item) in req.items.iter().enumerate() {
        let commit_hash = progress.items[index]
            .commit_hash
            .clone()
            .unwrap_or_default();
        let comment_body = build_comment(
            req.repo,
            &item.number,
            &base_branch,
            &commit_hash,
            &tag,
            item.final_answer,
        );
        let comment = match forge::upsert_issue_comment_at(
            api_base,
            use_proxy,
            req.repo,
            &item.number,
            &comment_body,
            item.existing_comment_id,
            req.token,
        ) {
            Ok(comment) => comment,
            Err(message) => {
                return Err(fail(
                    progress,
                    format!("回复 issue 失败（#{}）：{message}", item.number),
                ));
            }
        };
        progress.items[index].comment = Some(comment.clone());

        let mut closed = false;
        if req.close_issues {
            if let Err(message) =
                forge::close_issue_at(api_base, use_proxy, req.repo, &item.number, req.token)
            {
                return Err(fail(
                    progress,
                    format!("关闭 issue 失败（#{}）：{message}", item.number),
                ));
            }
            progress.items[index].closed = true;
            closed = true;
        }

        outcomes.push(PublishItemOutcome {
            number: item.number.clone(),
            commit_hash,
            comment,
            closed,
        });
    }

    Ok(PublishBatchOutcome {
        base_branch,
        tag,
        items: outcomes,
    })
}

pub fn build_comment(
    repo: &str,
    number: impl Display,
    base_branch: &str,
    commit_hash: &str,
    tag: &str,
    final_answer: &str,
) -> String {
    let short = &commit_hash[..commit_hash.len().min(7)];
    let summary = final_answer.trim();
    let summary = if summary.is_empty() {
        "omp 已完成修复，但未返回文本总结，请查看对应提交的改动。"
    } else {
        summary
    };
    let number = number.to_string();
    let repo_ref = RepoRef::parse(repo);
    let commit_url = repo_ref
        .as_ref()
        .map(|repo| repo.commit_url(commit_hash))
        .unwrap_or_else(|| format!("https://github.com/{repo}/commit/{commit_hash}"));
    let tag_url = repo_ref
        .as_ref()
        .map(|repo| repo.tag_url(tag))
        .unwrap_or_else(|| format!("https://github.com/{repo}/tree/{tag}"));
    format!(
        "已通过 OopsHelper + omp 完成修复并合并到 `{base_branch}`。\n\n\
- 提交：`{short}`（<{commit_url}>）\n\
- 标签：`{tag}`（<{tag_url}>）\n\
- 分支：`oopshelper/issue-{number}`\n\n\
### 修复总结\n\n{summary}\n"
    )
}
