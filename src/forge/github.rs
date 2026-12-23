//! GitHub REST API v3 client.


use super::http::{api_error, build_agent, encode_query, header_string};
use super::types::{
    CommentInfo, FetchResult, Issue, IssueComment, IssueNumber, Platform, RepoRef,
};

const PLATFORM: Platform = Platform::GitHub;

fn api_headers(
    request: ureq::RequestBuilder<ureq::typestate::WithBody>,
    token: &str,
) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
    request
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", "OopsHelper")
        .header("Authorization", format!("Bearer {token}"))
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
    let mut url = format!(
        "{base}/repos/{}/issues?state={state}&sort=updated&direction=desc&per_page={per_page}&page={page}",
        repo.path
    );
    if let Some(since) = since.map(str::trim).filter(|value| !value.is_empty()) {
        url.push_str("&since=");
        url.push_str(&encode_query(since));
    }
    let agent = build_agent(use_proxy);
    let mut request = agent
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", "OopsIssues");
    if let Some(token) = token.map(str::trim).filter(|token| !token.is_empty()) {
        request = request.header("Authorization", format!("Bearer {token}"));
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
    let raw: Vec<Issue> =
        serde_json::from_str(&text).map_err(|err| format!("解析响应失败：{err}"))?;
    let fetched = raw.len() as u32;
    let issues = raw
        .into_iter()
        .filter(|issue| issue.pull_request.is_none())
        .collect();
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
        "{base}/repos/{}/issues/{number}/comments?per_page={per_page}&page={page}",
        repo.path
    );
    let agent = build_agent(use_proxy);
    let mut request = agent
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", "OopsHelper");
    if let Some(token) = token.map(str::trim).filter(|token| !token.is_empty()) {
        request = request.header("Authorization", format!("Bearer {token}"));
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
    serde_json::from_str(&text).map_err(|err| format!("解析回复失败：{err}"))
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
        return Err("缺少 GitHub Token，无法回复 issue".to_string());
    }
    let agent = build_agent(use_proxy);
    let payload = serde_json::json!({ "body": body });

    if let Some(comment_id) = existing_comment_id {
        let url = format!("{base}/repos/{}/issues/comments/{comment_id}", repo.path);
        let mut response = api_headers(agent.patch(&url), token)
            .send_json(&payload)
            .map_err(|err| format!("网络请求失败：{err}"))?;
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|err| format!("读取响应失败：{err}"))?;
        if status == 200 {
            return serde_json::from_str::<CommentInfo>(&text)
                .map_err(|err| format!("解析评论响应失败：{err}"));
        }
        if status != 404 {
            return Err(api_error(PLATFORM, status, &text, true));
        }
    }

    let url = format!("{base}/repos/{}/issues/{number}/comments", repo.path);
    let mut response = api_headers(agent.post(&url), token)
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
    serde_json::from_str::<CommentInfo>(&text).map_err(|err| format!("解析评论响应失败：{err}"))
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
        return Err("缺少 GitHub Token，无法关闭 issue".to_string());
    }
    let agent = build_agent(use_proxy);
    let url = format!("{base}/repos/{}/issues/{number}", repo.path);
    let payload = serde_json::json!({ "state": "closed", "state_reason": "completed" });
    let mut response = api_headers(agent.patch(&url), token)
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
