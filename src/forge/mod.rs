//! Issue hosting providers: GitHub, GitLab and Gitee.
//!
//! Each provider lives in its own module (`github`, `gitlab`, `gitee`) and
//! implements the same read/write contract over the shared issue model in
//! `types`. Repository keys are canonical strings:
//! - GitHub: `owner/repo` (legacy-compatible)
//! - GitLab: `gitlab.com/owner/repo` (nested groups allowed)
//! - Gitee: `gitee.com/owner/repo`

mod gitee;
mod github;
mod gitlab;
mod http;
mod images;
#[cfg(test)]
mod tests;
mod types;

pub use images::{DownloadedImage, download_image_file_for, download_image_for};
#[allow(unused_imports)]
pub use types::{
    CommentInfo, FetchResult, Issue, IssueComment, IssueNumber, Label, Platform, RepoRef, User,
};

pub(crate) use http::build_agent;

fn parse_repo(repo: &str) -> Result<RepoRef, String> {
    RepoRef::parse(repo).ok_or_else(|| format!("无效仓库：{repo}"))
}

/// Normalize a repository input: accepts `owner/repo`, `gitlab:owner/repo`,
/// `gitee:owner/repo`, full GitHub/GitLab/Gitee URLs, trailing slashes and
/// `.git` suffixes. Returns the canonical repository key.
pub fn normalize_repo(input: &str) -> Option<String> {
    RepoRef::parse(input).map(|repo| repo.key())
}

/// Platform inferred from a canonical repository key (defaults to GitHub).
pub fn platform_for_repo(repo: &str) -> Platform {
    Platform::from_repo(repo)
}

/// API endpoint for a canonical repository key.
pub fn api_base_for_repo(repo: &str) -> String {
    platform_for_repo(repo).api_base()
}

/// Fetch one page of issues for `repo`. Blocking; call from a background task,
/// never on the UI thread.
pub fn fetch_issues(
    repo: &str,
    state: &str,
    page: u32,
    per_page: u32,
    token: Option<&str>,
    since: Option<&str>,
    etag: Option<&str>,
) -> Result<FetchResult, String> {
    let repo_ref = parse_repo(repo)?;
    fetch_issues_at(
        &repo_ref.platform.api_base(),
        true,
        repo,
        state,
        page,
        per_page,
        token,
        since,
        etag,
    )
}

/// Fetch one page of issues against an explicit API base (tests/mock servers).
pub fn fetch_issues_at(
    base: &str,
    use_proxy: bool,
    repo: &str,
    state: &str,
    page: u32,
    per_page: u32,
    token: Option<&str>,
    since: Option<&str>,
    etag: Option<&str>,
) -> Result<FetchResult, String> {
    let repo_ref = parse_repo(repo)?;
    match repo_ref.platform {
        Platform::GitHub => github::fetch_issues_at(
            base, use_proxy, &repo_ref, state, page, per_page, token, since, etag,
        ),
        Platform::GitLab => gitlab::fetch_issues_at(
            base, use_proxy, &repo_ref, state, page, per_page, token, since, etag,
        ),
        Platform::Gitee => gitee::fetch_issues_at(
            base, use_proxy, &repo_ref, state, page, per_page, token, since, etag,
        ),
    }
}

/// Fetch one page of issue replies/comments. Blocking; call from a background task.
pub fn fetch_issue_comments_at(
    base: &str,
    use_proxy: bool,
    repo: &str,
    number: &IssueNumber,
    page: u32,
    per_page: u32,
    token: Option<&str>,
) -> Result<Vec<IssueComment>, String> {
    let repo_ref = parse_repo(repo)?;
    match repo_ref.platform {
        Platform::GitHub => github::fetch_issue_comments_at(
            base, use_proxy, &repo_ref, number, page, per_page, token,
        ),
        Platform::GitLab => gitlab::fetch_issue_comments_at(
            base, use_proxy, &repo_ref, number, page, per_page, token,
        ),
        Platform::Gitee => gitee::fetch_issue_comments_at(
            base, use_proxy, &repo_ref, number, page, per_page, token,
        ),
    }
}

/// Fetch all pages of issue replies/comments (up to 500) using the provider API.
pub fn fetch_issue_comments_all(
    repo: &str,
    number: &IssueNumber,
    token: Option<&str>,
) -> Result<Vec<IssueComment>, String> {
    let repo_ref = parse_repo(repo)?;
    fetch_issue_comments_all_at(
        &repo_ref.platform.api_base(),
        true,
        repo,
        number,
        token,
    )
}

/// Fetch all pages of issue replies/comments against an explicit API base.
pub fn fetch_issue_comments_all_at(
    base: &str,
    use_proxy: bool,
    repo: &str,
    number: &IssueNumber,
    token: Option<&str>,
) -> Result<Vec<IssueComment>, String> {
    const PER_PAGE: u32 = 100;
    const MAX_PAGES: u32 = 5;
    let mut comments = Vec::new();
    for page in 1..=MAX_PAGES {
        let mut batch =
            fetch_issue_comments_at(base, use_proxy, repo, number, page, PER_PAGE, token)?;
        let fetched = batch.len();
        comments.append(&mut batch);
        if fetched < PER_PAGE as usize {
            break;
        }
    }
    Ok(comments)
}

/// Create or update an issue comment against an explicit API base.
pub(crate) fn upsert_issue_comment_at(
    base: &str,
    use_proxy: bool,
    repo: &str,
    number: &IssueNumber,
    body: &str,
    existing_comment_id: Option<u64>,
    token: &str,
) -> Result<CommentInfo, String> {
    let repo_ref = parse_repo(repo)?;
    match repo_ref.platform {
        Platform::GitHub => github::upsert_issue_comment_at(
            base,
            use_proxy,
            &repo_ref,
            number,
            body,
            existing_comment_id,
            token,
        ),
        Platform::GitLab => gitlab::upsert_issue_comment_at(
            base,
            use_proxy,
            &repo_ref,
            number,
            body,
            existing_comment_id,
            token,
        ),
        Platform::Gitee => gitee::upsert_issue_comment_at(
            base,
            use_proxy,
            &repo_ref,
            number,
            body,
            existing_comment_id,
            token,
        ),
    }
}

/// Close an issue on the provider inferred from `repo`.
pub fn close_issue(repo: &str, number: &IssueNumber, token: &str) -> Result<(), String> {
    let base = api_base_for_repo(repo);
    close_issue_at(&base, true, repo, number, token)
}

/// Close an issue against an explicit API base.
pub(crate) fn close_issue_at(
    base: &str,
    use_proxy: bool,
    repo: &str,
    number: &IssueNumber,
    token: &str,
) -> Result<(), String> {
    let repo_ref = parse_repo(repo)?;
    match repo_ref.platform {
        Platform::GitHub => {
            github::close_issue_at(base, use_proxy, &repo_ref, number, token)
        }
        Platform::GitLab => {
            gitlab::close_issue_at(base, use_proxy, &repo_ref, number, token)
        }
        Platform::Gitee => gitee::close_issue_at(base, use_proxy, &repo_ref, number, token),
    }
}
