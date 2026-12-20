//! GitHub REST client: issue fetching (read) and issue comment/close (write).

mod images;
#[cfg(test)]
mod tests;
mod write;

use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use images::{DownloadedImage, download_image};
pub use write::{CommentInfo, close_issue};
pub(crate) use write::{close_issue_at, upsert_issue_comment_at};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Issue {
    pub id: u64,
    pub number: u64,
    pub title: String,
    pub body: Option<String>,
    pub state: String,
    pub user: Option<User>,
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub comments: u32,
    pub created_at: String,
    pub updated_at: String,
    pub html_url: String,
    /// Present when the item returned by the issues endpoint is actually a pull request.
    pub pull_request: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct User {
    pub login: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Label {
    pub name: String,
    pub color: Option<String>,
}

#[derive(Debug)]
pub struct FetchResult {
    pub issues: Vec<Issue>,
    pub has_more: bool,
    pub rate_remaining: Option<u32>,
    pub rate_limit: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct ApiError {
    message: Option<String>,
}

/// API endpoint; defaults to github.com and can be overridden with
/// `OOPSHELPER_GITHUB_API` (GitHub Enterprise or local mock server).
pub(crate) fn api_base() -> String {
    std::env::var("OOPSHELPER_GITHUB_API")
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "https://api.github.com".to_string())
}

pub(super) fn build_agent(use_proxy: bool) -> ureq::Agent {
    let mut config = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_body(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        );
    if use_proxy {
        if let Some(proxy) = ureq::Proxy::try_from_env() {
            config = config.proxy(Some(proxy));
        }
    }
    config.build().into()
}

pub(super) fn api_error(status: u16, text: &str, write: bool) -> String {
    let message = serde_json::from_str::<ApiError>(text)
        .ok()
        .and_then(|e| e.message)
        .unwrap_or_else(|| text.chars().take(300).collect());
    let hint = if write {
        match status {
            401 => "（Token 无效或已过期）",
            403 => "（Token 缺少 Issues 写权限，或触发了限流）",
            404 => "（仓库、Issue 或评论不存在，或 Token 无权访问）",
            410 => "（Issue 已锁定或已删除）",
            422 => "（请求内容无效，Issue 可能已锁定）",
            _ => "",
        }
    } else if status == 403 || status == 429 {
        "（可能触发了 GitHub 未认证限流，填写 Token 可提高配额）"
    } else if status == 404 {
        "（仓库不存在，或私有仓库需要 Token）"
    } else {
        ""
    };
    format!("GitHub API {status}：{message}{hint}")
}

/// Normalize a repository input: accept `owner/repo`, full GitHub URLs or
/// trailing slashes and `.git` suffixes.
pub fn normalize_repo(input: &str) -> Option<String> {
    let mut repo = input.trim();
    for prefix in ["https://github.com/", "http://github.com/", "github.com/"] {
        if let Some(rest) = repo.strip_prefix(prefix) {
            repo = rest;
            break;
        }
    }
    let repo = repo.trim_end_matches('/');
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let (owner, name) = repo.split_once('/')?;
    if owner.is_empty()
        || name.is_empty()
        || name.contains('/')
        || name.contains(char::is_whitespace)
        || owner.contains(char::is_whitespace)
    {
        return None;
    }
    Some(format!("{owner}/{name}"))
}

fn parse_rate(value: Option<&str>) -> Option<u32> {
    value.and_then(|v| v.trim().parse().ok())
}

/// Fetch one page of issues for `repo` via the GitHub REST API.
/// Blocking; call from a background task, never on the UI thread.
pub fn fetch_issues(
    repo: &str,
    state: &str,
    page: u32,
    per_page: u32,
    token: Option<&str>,
) -> Result<FetchResult, String> {
    let url = format!(
        "{}/repos/{repo}/issues?state={state}&sort=updated&direction=desc&per_page={per_page}&page={page}",
        api_base()
    );

    let agent = build_agent(true);

    let mut request = agent
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", "OopsIssues");
    if let Some(token) = token.map(str::trim).filter(|t| !t.is_empty()) {
        request = request.header("Authorization", format!("Bearer {token}"));
    }

    let mut response = request
        .call()
        .map_err(|err| format!("网络请求失败：{err}"))?;

    let status = response.status().as_u16();
    let rate_remaining = parse_rate(
        response
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok()),
    );
    let rate_limit = parse_rate(
        response
            .headers()
            .get("x-ratelimit-limit")
            .and_then(|v| v.to_str().ok()),
    );

    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("读取响应失败：{err}"))?;

    if status != 200 {
        return Err(api_error(status, &text, false));
    }

    let raw: Vec<Issue> =
        serde_json::from_str(&text).map_err(|err| format!("解析响应失败：{err}"))?;
    let fetched = raw.len() as u32;
    // The issues endpoint also returns pull requests; keep real issues only.
    let issues = raw
        .into_iter()
        .filter(|issue| issue.pull_request.is_none())
        .collect();

    Ok(FetchResult {
        issues,
        has_more: fetched >= per_page,
        rate_remaining,
        rate_limit,
    })
}
