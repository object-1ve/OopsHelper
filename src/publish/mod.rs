//! Publish a completed omp fix: merge the issue branch into the base branch,
//! push it with a new `v*` tag (which triggers the repo's release/packaging
//! Action), then reply to the GitHub issue and optionally close it.

mod git;
#[cfg(test)]
mod tests;

use std::path::Path;

use crate::github::{self, CommentInfo};

use self::git::{detect_base_branch, git, git_net, resolve_tag};

pub struct PublishRequest<'a> {
    pub repo: &'a str,
    pub number: u64,
    pub repo_dir: &'a Path,
    pub final_answer: &'a str,
    pub token: &'a str,
    pub existing_comment_id: Option<u64>,
    pub close_issue: bool,
}

/// Progress made before a failure, so the UI can persist partial results
/// (merged commit / pushed tag / posted comment) and retry safely.
#[derive(Debug, Clone, Default)]
pub struct PublishProgress {
    pub base_branch: Option<String>,
    pub commit_hash: Option<String>,
    pub tag: Option<String>,
    pub comment: Option<CommentInfo>,
    pub closed: bool,
}

#[derive(Debug)]
pub struct PublishOutcome {
    pub base_branch: String,
    pub commit_hash: String,
    pub tag: String,
    pub comment: CommentInfo,
    pub closed: bool,
}

#[derive(Debug)]
pub struct PublishError {
    pub progress: PublishProgress,
    pub message: String,
}

pub fn publish(req: &PublishRequest<'_>) -> Result<PublishOutcome, PublishError> {
    publish_with_api(&github::api_base(), true, req)
}

fn publish_with_api(
    api_base: &str,
    use_proxy: bool,
    req: &PublishRequest<'_>,
) -> Result<PublishOutcome, PublishError> {
    let mut progress = PublishProgress::default();
    let fail = |progress: PublishProgress, message: String| PublishError { progress, message };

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

    let fix_branch = format!("oopshelper/issue-{}", req.number);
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

    let base_branch = match detect_base_branch(repo_dir) {
        Ok(branch) => branch,
        Err(message) => return Err(fail(progress, message)),
    };
    progress.base_branch = Some(base_branch.clone());

    if let Err(message) = git_net(repo_dir, &["fetch", "origin", "--tags"], req.token) {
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

    if git(repo_dir, &["merge", "--ff-only", &fix_branch]).is_err() {
        if let Err(message) = git(repo_dir, &["merge", "--no-edit", &fix_branch]) {
            let _ = git(repo_dir, &["merge", "--abort"]);
            return Err(fail(
                progress,
                format!("合并 {fix_branch} 到 {base_branch} 失败：{message}"),
            ));
        }
    }

    let commit_hash = match git(repo_dir, &["rev-parse", "HEAD"]) {
        Ok(hash) => hash,
        Err(message) => return Err(fail(progress, message)),
    };
    progress.commit_hash = Some(commit_hash.clone());

    let tag = match resolve_tag(repo_dir, &commit_hash, req.token) {
        Ok(tag) => tag,
        Err(message) => return Err(fail(progress, message)),
    };
    progress.tag = Some(tag.clone());

    if let Err(message) = git_net(
        repo_dir,
        &["push", "origin", &format!("refs/heads/{base_branch}")],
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
        req.token,
    ) {
        return Err(fail(progress, format!("推送标签 {tag} 失败：{message}")));
    }

    let comment_body = build_comment(
        req.repo,
        req.number,
        &base_branch,
        &commit_hash,
        &tag,
        req.final_answer,
    );
    let comment = match github::upsert_issue_comment_at(
        api_base,
        use_proxy,
        req.repo,
        req.number,
        &comment_body,
        req.existing_comment_id,
        req.token,
    ) {
        Ok(comment) => comment,
        Err(message) => return Err(fail(progress, format!("回复 issue 失败：{message}"))),
    };
    progress.comment = Some(comment.clone());

    let mut closed = false;
    if req.close_issue {
        if let Err(message) =
            github::close_issue_at(api_base, use_proxy, req.repo, req.number, req.token)
        {
            return Err(fail(progress, format!("关闭 issue 失败：{message}")));
        }
        progress.closed = true;
        closed = true;
    }

    Ok(PublishOutcome {
        base_branch,
        commit_hash,
        tag,
        comment,
        closed,
    })
}

pub fn build_comment(
    repo: &str,
    number: u64,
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
    format!(
        "已通过 OopsHelper + omp 完成修复并合并到 `{base_branch}`。\n\n\
- 提交：`{short}`（https://github.com/{repo}/commit/{commit_hash}）\n\
- 标签：`{tag}`（https://github.com/{repo}/tree/{tag}）\n\
- 分支：`oopshelper/issue-{number}`\n\n\
### 修复总结\n\n{summary}\n"
    )
}
