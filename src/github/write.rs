//! GitHub REST write operations: issue comments and closing issues.

use serde::{Deserialize, Serialize};

use super::{api_base, api_error, build_agent};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CommentInfo {
    pub id: u64,
    pub html_url: String,
}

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
