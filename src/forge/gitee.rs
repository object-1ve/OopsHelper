//! Gitee OpenAPI v5 client.

use serde::Deserialize;

use super::http::{api_error, build_agent, encode_query, header_string};
use super::types::{
    CommentInfo, FetchResult, Issue, IssueComment, IssueNumber, Label, Platform, RepoRef, User,
};

const PLATFORM: Platform = Platform::Gitee;

#[derive(Debug, Deserialize)]
struct GiteeUser {
    #[serde(default)]
    login: String,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum GiteeLabel {
    Name(String),
    Object {
        name: String,
        #[serde(default)]
        color: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
struct GiteeIssue {
    id: u64,
    number: IssueNumber,
    title: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    user: Option<GiteeUser>,
    #[serde(default)]
    labels: Option<Vec<GiteeLabel>>,
    #[serde(default)]
    comments: Option<u32>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    html_url: String,
}

#[derive(Debug, Deserialize)]
struct GiteeNote {
    id: u64,
}

#[derive(Debug, Deserialize)]
struct GiteeComment {
    id: u64,
    #[serde(default)]
    body: String,
    #[serde(default)]
    user: Option<GiteeUser>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

fn normalize_state(state: &str) -> String {
    match state.to_ascii_lowercase().as_str() {
        "open" | "progressing" => "open".to_string(),
        "closed" | "rejected" => "closed".to_string(),
        other => other.to_string(),
    }
}

fn label_from_gitee(label: GiteeLabel) -> Label {
    match label {
        GiteeLabel::Name(name) => Label { name, color: None },
        GiteeLabel::Object { name, color } => Label {
            name,
            color: color.map(|color| color.trim_start_matches('#').to_string()),
        },
    }
}

fn to_issue(raw: GiteeIssue, repo: &RepoRef) -> Issue {
    let html_url = if raw.html_url.trim().is_empty() {
        repo.issue_url(&raw.number)
    } else {
        raw.html_url
    };
    Issue {
        id: raw.id,
        number: raw.number,
        title: raw.title,
        body: raw.body,
        state: normalize_state(&raw.state),
        user: raw.user.and_then(|user| {
            let login = if user.login.is_empty() {
                user.name
            } else {
                user.login
            };
            (!login.is_empty()).then_some(User { login })
        }),
        labels: raw
            .labels
            .unwrap_or_default()
            .into_iter()
            .map(label_from_gitee)
            .collect(),
        comments: raw.comments.unwrap_or(0),
        created_at: raw.created_at,
        updated_at: raw.updated_at,
        html_url,
        pull_request: None,
    }
}

fn with_token(url: String, token: Option<&str>) -> String {
    let Some(token) = token.map(str::trim).filter(|token| !token.is_empty()) else {
        return url;
    };
    let separator = if url.contains('?') { '&' } else { '?' };
    format!("{url}{separator}access_token={}", encode_query(token))
}

fn required_token<'a>(token: &'a str, action: &str) -> Result<&'a str, String> {
    let token = token.trim();
    if token.is_empty() {
        return Err(format!("缺少 Gitee Token，无法{action}"));
    }
    Ok(token)
}

pub(super) fn fetch_issues_at(
    base: &str,
    use_proxy: bool,
    repo: &RepoRef,
    state: &str,
    page: u32,
    per_page: u32,
    token: Option<&str>,
    _since: Option<&str>,
    etag: Option<&str>,
) -> Result<FetchResult, String> {
    let url = format!(
        "{base}/repos/{}/{}/issues?state={state}&sort=updated&direction=desc&per_page={per_page}&page={page}",
        repo.owner(),
        repo.name()
    );
    let url = with_token(url, token);
    let agent = build_agent(use_proxy);
    let mut request = agent
        .get(&url)
        .header("Accept", "application/json")
        .header("User-Agent", "OopsIssues");
    if let Some(etag) = etag.map(str::trim).filter(|value| !value.is_empty()) {
        request = request.header("If-None-Match", etag);
    }
    let mut response = request
        .call()
        .map_err(|err| format!("网络请求失败：{err}"))?;
    let status = response.status().as_u16();
    let response_etag = header_string(response.headers(), "etag");
    if status == 304 {
        return Ok(FetchResult {
            issues: Vec::new(),
            has_more: false,
            etag: response_etag.or_else(|| etag.map(str::to_string)),
            not_modified: true,
        });
    }
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("读取响应失败：{err}"))?;
    if status != 200 {
        return Err(api_error(PLATFORM, status, &text, false));
    }
    let raw: Vec<GiteeIssue> =
        serde_json::from_str(&text).map_err(|err| format!("解析响应失败：{err}"))?;
    let fetched = raw.len() as u32;
    let issues = raw.into_iter().map(|issue| to_issue(issue, repo)).collect();
    Ok(FetchResult {
        issues,
        has_more: fetched >= per_page,
        etag: response_etag,
        not_modified: false,
    })
}

pub(super) fn fetch_issue_comments_at(
    base: &str,
    use_proxy: bool,
    repo: &RepoRef,
    number: &IssueNumber,
    page: u32,
    per_page: u32,
    token: Option<&str>,
) -> Result<Vec<IssueComment>, String> {
    let url = format!(
        "{base}/repos/{}/{}/issues/{number}/comments?per_page={per_page}&page={page}",
        repo.owner(),
        repo.name()
    );
    let url = with_token(url, token);
    let agent = build_agent(use_proxy);
    let mut response = agent
        .get(&url)
        .header("Accept", "application/json")
        .header("User-Agent", "OopsHelper")
        .call()
        .map_err(|err| format!("网络请求失败：{err}"))?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("读取响应失败：{err}"))?;
    if status != 200 {
        return Err(api_error(PLATFORM, status, &text, false));
    }
    let raw: Vec<GiteeComment> =
        serde_json::from_str(&text).map_err(|err| format!("解析回复失败：{err}"))?;
    let html_base = repo.issue_url(number);
    Ok(raw
        .into_iter()
        .map(|comment| IssueComment {
            id: comment.id,
            body: comment.body,
            user: comment.user.and_then(|user| {
                let login = if user.login.is_empty() {
                    user.name
                } else {
                    user.login
                };
                (!login.is_empty()).then_some(User { login })
            }),
            created_at: comment.created_at,
            updated_at: comment.updated_at,
            html_url: format!("{html_base}#note-{}", comment.id),
        })
        .collect())
}

pub(super) fn upsert_issue_comment_at(
    base: &str,
    use_proxy: bool,
    repo: &RepoRef,
    number: &IssueNumber,
    body: &str,
    existing_comment_id: Option<u64>,
    token: &str,
) -> Result<CommentInfo, String> {
    let token = required_token(token, "回复 issue")?;
    let agent = build_agent(use_proxy);
    let payload = serde_json::json!({ "body": body });

    if let Some(comment_id) = existing_comment_id {
        let url = format!(
            "{base}/repos/{}/{}/issues/comments/{comment_id}",
            repo.owner(),
            repo.name()
        );
        let url = with_token(url, Some(token));
        let mut response = agent
            .patch(&url)
            .header("Accept", "application/json")
            .header("User-Agent", "OopsHelper")
            .send_json(&payload)
            .map_err(|err| format!("网络请求失败：{err}"))?;
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|err| format!("读取响应失败：{err}"))?;
        if status == 200 {
            let note: GiteeNote = serde_json::from_str(&text)
                .map_err(|err| format!("解析评论响应失败：{err}"))?;
            return Ok(CommentInfo {
                id: note.id,
                html_url: format!("{}#note-{}", repo.issue_url(number), note.id),
            });
        }
        if status != 404 {
            return Err(api_error(PLATFORM, status, &text, true));
        }
    }

    let url = format!(
        "{base}/repos/{}/{}/issues/{number}/comments",
        repo.owner(),
        repo.name()
    );
    let url = with_token(url, Some(token));
    let mut response = agent
        .post(&url)
        .header("Accept", "application/json")
        .header("User-Agent", "OopsHelper")
        .send_json(&payload)
        .map_err(|err| format!("网络请求失败：{err}"))?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("读取响应失败：{err}"))?;
    if status != 201 {
        return Err(api_error(PLATFORM, status, &text, true));
    }
    let note: GiteeNote =
        serde_json::from_str(&text).map_err(|err| format!("解析评论响应失败：{err}"))?;
    Ok(CommentInfo {
        id: note.id,
        html_url: format!("{}#note-{}", repo.issue_url(number), note.id),
    })
}

pub(super) fn close_issue_at(
    base: &str,
    use_proxy: bool,
    repo: &RepoRef,
    number: &IssueNumber,
    token: &str,
) -> Result<(), String> {
    let token = required_token(token, "关闭 issue")?;
    let agent = build_agent(use_proxy);
    // Gitee updates an issue via `/repos/{owner}/issues/{number}` and requires
    // the repository name in the body.
    let url = format!("{base}/repos/{}/issues/{number}", repo.owner());
    let url = with_token(url, Some(token));
    let payload = serde_json::json!({ "repo": repo.name(), "state": "closed" });
    let mut response = agent
        .patch(&url)
        .header("Accept", "application/json")
        .header("User-Agent", "OopsHelper")
        .send_json(&payload)
        .map_err(|err| format!("网络请求失败：{err}"))?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("读取响应失败：{err}"))?;
    if status != 200 {
        return Err(api_error(PLATFORM, status, &text, true));
    }
    Ok(())
}
