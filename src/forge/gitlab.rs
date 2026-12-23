//! GitLab REST API v4 client.

use serde::Deserialize;

use super::http::{api_error, build_agent, encode_path, encode_query, header_string};
use super::types::{
    CommentInfo, FetchResult, Issue, IssueComment, IssueNumber, Label, Platform, RepoRef, User,
};

const PLATFORM: Platform = Platform::GitLab;

#[derive(Debug, Deserialize)]
struct GitLabUser {
    #[serde(default)]
    username: String,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum GitLabLabel {
    Name(String),
    Object {
        name: String,
        #[serde(default)]
        color: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
struct GitLabIssue {
    id: u64,
    iid: u64,
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    author: Option<GitLabUser>,
    #[serde(default)]
    labels: Option<Vec<GitLabLabel>>,
    #[serde(default)]
    user_notes_count: Option<u32>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    web_url: String,
}

#[derive(Debug, Deserialize)]
struct GitLabNote {
    id: u64,
}

#[derive(Debug, Deserialize)]
struct GitLabComment {
    id: u64,
    #[serde(default)]
    body: String,
    #[serde(default)]
    author: Option<GitLabUser>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    system: bool,
}

fn auth_headers(
    request: ureq::RequestBuilder<ureq::typestate::WithBody>,
    token: &str,
) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
    request
        .header("Accept", "application/json")
        .header("User-Agent", "OopsHelper")
        .header("PRIVATE-TOKEN", token)
        .header("Authorization", format!("Bearer {token}"))
}

fn state_query(state: &str) -> &str {
    match state {
        "open" => "opened",
        other => other,
    }
}

fn normalize_state(state: &str) -> String {
    match state {
        "opened" => "open".to_string(),
        other => other.to_string(),
    }
}

fn label_from_gitlab(label: GitLabLabel) -> Label {
    match label {
        GitLabLabel::Name(name) => Label { name, color: None },
        GitLabLabel::Object { name, color } => Label {
            name,
            color: color.map(|color| color.trim_start_matches('#').to_string()),
        },
    }
}

fn to_issue(raw: GitLabIssue, repo: &RepoRef) -> Issue {
    let number = IssueNumber::from(raw.iid);
    let html_url = if raw.web_url.trim().is_empty() {
        repo.issue_url(&number)
    } else {
        raw.web_url
    };
    Issue {
        id: raw.id,
        number,
        title: raw.title,
        body: raw.description,
        state: normalize_state(&raw.state),
        user: raw.author.and_then(|author| {
            let login = if author.username.is_empty() {
                author.name
            } else {
                author.username
            };
            (!login.is_empty()).then_some(User { login })
        }),
        labels: raw
            .labels
            .unwrap_or_default()
            .into_iter()
            .map(label_from_gitlab)
            .collect(),
        comments: raw.user_notes_count.unwrap_or(0),
        created_at: raw.created_at,
        updated_at: raw.updated_at,
        html_url,
        pull_request: None,
    }
}

pub(super) fn fetch_issues_at(
    base: &str,
    use_proxy: bool,
    repo: &RepoRef,
    state: &str,
    page: u32,
    per_page: u32,
    token: Option<&str>,
    since: Option<&str>,
    etag: Option<&str>,
) -> Result<FetchResult, String> {
    let project = encode_path(&repo.path);
    let mut url = format!(
        "{base}/projects/{project}/issues?state={}&order_by=updated_at&sort=desc&per_page={per_page}&page={page}",
        state_query(state)
    );
    if let Some(since) = since.map(str::trim).filter(|value| !value.is_empty()) {
        url.push_str("&updated_after=");
        url.push_str(&encode_query(since));
    }
    let agent = build_agent(use_proxy);
    let mut request = agent
        .get(&url)
        .header("Accept", "application/json")
        .header("User-Agent", "OopsIssues");
    if let Some(token) = token.map(str::trim).filter(|token| !token.is_empty()) {
        request = request
            .header("PRIVATE-TOKEN", token)
            .header("Authorization", format!("Bearer {token}"));
    }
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
    let raw: Vec<GitLabIssue> =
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
    let project = encode_path(&repo.path);
    let url = format!(
        "{base}/projects/{project}/issues/{number}/notes?per_page={per_page}&page={page}&sort=asc&order_by=created_at"
    );
    let agent = build_agent(use_proxy);
    let mut request = agent
        .get(&url)
        .header("Accept", "application/json")
        .header("User-Agent", "OopsHelper");
    if let Some(token) = token.map(str::trim).filter(|token| !token.is_empty()) {
        request = request
            .header("PRIVATE-TOKEN", token)
            .header("Authorization", format!("Bearer {token}"));
    }
    let mut response = request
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
    let raw: Vec<GitLabComment> =
        serde_json::from_str(&text).map_err(|err| format!("解析回复失败：{err}"))?;
    let html_base = repo.issue_url(number);
    Ok(raw
        .into_iter()
        .filter(|comment| !comment.system)
        .map(|comment| IssueComment {
            id: comment.id,
            body: comment.body,
            user: comment.author.and_then(|author| {
                let login = if author.username.is_empty() {
                    author.name
                } else {
                    author.username
                };
                (!login.is_empty()).then_some(User { login })
            }),
            created_at: comment.created_at,
            updated_at: comment.updated_at,
            html_url: format!("{html_base}#note_{}", comment.id),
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
    let token = token.trim();
    if token.is_empty() {
        return Err("缺少 GitLab Token，无法回复 issue".to_string());
    }
    let project = encode_path(&repo.path);
    let agent = build_agent(use_proxy);
    let payload = serde_json::json!({ "body": body });

    if let Some(comment_id) = existing_comment_id {
        let url = format!("{base}/projects/{project}/issues/{number}/notes/{comment_id}");
        let mut response = auth_headers(agent.put(&url), token)
            .send_json(&payload)
            .map_err(|err| format!("网络请求失败：{err}"))?;
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|err| format!("读取响应失败：{err}"))?;
        if status == 200 {
            let note: GitLabNote = serde_json::from_str(&text)
                .map_err(|err| format!("解析评论响应失败：{err}"))?;
            return Ok(CommentInfo {
                id: note.id,
                html_url: format!("{}#note_{}", repo.issue_url(number), note.id),
            });
        }
        if status != 404 {
            return Err(api_error(PLATFORM, status, &text, true));
        }
    }

    let url = format!("{base}/projects/{project}/issues/{number}/notes");
    let mut response = auth_headers(agent.post(&url), token)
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
    let note: GitLabNote =
        serde_json::from_str(&text).map_err(|err| format!("解析评论响应失败：{err}"))?;
    Ok(CommentInfo {
        id: note.id,
        html_url: format!("{}#note_{}", repo.issue_url(number), note.id),
    })
}

pub(super) fn close_issue_at(
    base: &str,
    use_proxy: bool,
    repo: &RepoRef,
    number: &IssueNumber,
    token: &str,
) -> Result<(), String> {
    let token = token.trim();
    if token.is_empty() {
        return Err("缺少 GitLab Token，无法关闭 issue".to_string());
    }
    let project = encode_path(&repo.path);
    let agent = build_agent(use_proxy);
    let url = format!("{base}/projects/{project}/issues/{number}");
    let payload = serde_json::json!({ "state_event": "close" });
    let mut response = auth_headers(agent.put(&url), token)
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
