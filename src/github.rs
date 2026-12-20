use std::time::Duration;

use serde::{Deserialize, Serialize};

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

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CommentInfo {
    pub id: u64,
    pub html_url: String,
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

fn build_agent(use_proxy: bool) -> ureq::Agent {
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

fn api_error(status: u16, text: &str, write: bool) -> String {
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
    if owner.is_empty() || name.is_empty() || name.contains('/') || name.contains(char::is_whitespace) || owner.contains(char::is_whitespace) {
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

fn api_headers(request: ureq::RequestBuilder<ureq::typestate::WithBody>, token: &str) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
    request
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", "OopsHelper")
        .header("Authorization", format!("Bearer {token}"))
}

/// Create a new issue comment, or update `existing_comment_id` when it still
/// exists (a deleted comment falls back to creating a new one).
pub(crate) fn upsert_issue_comment_at(
    base: &str,
    use_proxy: bool,
    repo: &str,
    number: u64,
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
        let url = format!("{base}/repos/{repo}/issues/comments/{comment_id}");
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
            return Err(api_error(status, &text, true));
        }
    }

    let url = format!("{base}/repos/{repo}/issues/{number}/comments");
    let mut response = api_headers(agent.post(&url), token)
        .send_json(&payload)
        .map_err(|err| format!("网络请求失败：{err}"))?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("读取响应失败：{err}"))?;
    if status != 201 {
        return Err(api_error(status, &text, true));
    }
    serde_json::from_str::<CommentInfo>(&text).map_err(|err| format!("解析评论响应失败：{err}"))
}

pub(crate) fn close_issue_at(
    base: &str,
    use_proxy: bool,
    repo: &str,
    number: u64,
    token: &str,
) -> Result<(), String> {
    let token = token.trim();
    if token.is_empty() {
        return Err("缺少 GitHub Token，无法关闭 issue".to_string());
    }
    let agent = build_agent(use_proxy);
    let url = format!("{base}/repos/{repo}/issues/{number}");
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
        return Err(api_error(status, &text, true));
    }
    Ok(())
}

pub fn close_issue(repo: &str, number: u64, token: &str) -> Result<(), String> {
    close_issue_at(&api_base(), true, repo, number, token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// One-shot local HTTP server returning a canned response and recording the
    /// request line + body it received.
    fn spawn_mock(status: u16, body: &'static str) -> (String, Arc<Mutex<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(String::new()));
        let captured_for_thread = captured.clone();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut content_length = 0usize;
            let mut full = request_line.clone();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if line == "\r\n" || line == "\n" {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("content-length:") {
                    content_length = value.trim().parse().unwrap_or(0);
                }
                full.push_str(&line);
            }
            let mut body_bytes = vec![0u8; content_length];
            reader.read_exact(&mut body_bytes).unwrap();
            full.push_str(&String::from_utf8_lossy(&body_bytes));
            *captured_for_thread.lock().unwrap() = full;
            let response = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });
        (format!("http://{addr}"), captured)
    }

    #[test]
    fn normalizes_repo_inputs() {
        assert_eq!(normalize_repo(" owner/repo "), Some("owner/repo".into()));
        assert_eq!(
            normalize_repo("https://github.com/owner/repo/issues"),
            None
        );
        assert_eq!(
            normalize_repo("https://github.com/owner/repo/"),
            Some("owner/repo".into())
        );
        assert_eq!(
            normalize_repo("github.com/owner/repo.git"),
            Some("owner/repo".into())
        );
        assert_eq!(normalize_repo("not-a-repo"), None);
        assert_eq!(normalize_repo("a/b/c"), None);
    }

    #[test]
    fn upsert_comment_creates_then_updates() {
        let (base, captured) = spawn_mock(
            201,
            r#"{"id":77,"html_url":"https://github.com/o/r/issues/42#issuecomment-77"}"#,
        );
        let info = upsert_issue_comment_at(&base, false, "o/r", 42, "已修复", None, "tok")
            .expect("create comment");
        assert_eq!(info.id, 77);
        assert_eq!(info.html_url, "https://github.com/o/r/issues/42#issuecomment-77");
        let request = captured.lock().unwrap().clone();
        assert!(request.starts_with("POST /repos/o/r/issues/42/comments "), "{request}");
        assert!(request.contains("Bearer tok"), "{request}");
        assert!(request.contains("\"body\""), "{request}");
        assert!(request.contains("已修复"), "{request}");

        let (base, captured) = spawn_mock(
            200,
            r#"{"id":77,"html_url":"https://github.com/o/r/issues/42#issuecomment-77"}"#,
        );
        let info = upsert_issue_comment_at(&base, false, "o/r", 42, "更新后的总结", Some(77), "tok")
            .expect("update comment");
        assert_eq!(info.id, 77);
        let request = captured.lock().unwrap().clone();
        assert!(request.starts_with("PATCH /repos/o/r/issues/comments/77 "), "{request}");
        assert!(request.contains("Bearer tok"), "{request}");
        assert!(request.contains("\"body\""), "{request}");
        assert!(request.contains("更新后的总结"), "{request}");
    }

    #[test]
    fn close_issue_requests_completed_state() {
        let (base, captured) = spawn_mock(200, r#"{"state":"closed"}"#);
        close_issue_at(&base, false, "o/r", 42, "tok").expect("close issue");
        let request = captured.lock().unwrap().clone();
        assert!(request.starts_with("PATCH /repos/o/r/issues/42 "), "{request}");
        assert!(request.contains("Bearer tok"), "{request}");
        assert!(request.contains("\"state\""), "{request}");
        assert!(request.contains("\"closed\""), "{request}");
        assert!(request.contains("\"state_reason\""), "{request}");
        assert!(request.contains("\"completed\""), "{request}");
    }

    #[test]
    fn write_errors_include_github_message_and_hint() {
        let (base, _) = spawn_mock(
            403,
            r#"{"message":"Resource not accessible by integration"}"#,
        );
        let err = upsert_issue_comment_at(&base, false, "o/r", 42, "x", None, "tok")
            .expect_err("403 must fail");
        assert!(err.contains("403"), "{err}");
        assert!(err.contains("Resource not accessible by integration"), "{err}");
        assert!(err.contains("Issues 写权限"), "{err}");
    }
}
