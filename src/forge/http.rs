//! Shared HTTP helpers for forge API clients.

use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use super::Platform;

pub(crate) fn build_agent(use_proxy: bool) -> ureq::Agent {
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

pub(super) fn parse_rate(value: Option<&str>) -> Option<u32> {
    value.and_then(|v| v.trim().parse().ok())
}

pub(super) fn rate_from_headers(
    headers: &ureq::http::HeaderMap,
    names: &[&str],
) -> Option<u32> {
    names
        .iter()
        .find_map(|name| parse_rate(headers.get(*name).and_then(|v| v.to_str().ok())))
}

/// Trimmed response header value, or `None` when absent/blank.
pub(super) fn header_string(headers: &ureq::http::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[derive(Debug, Deserialize)]
struct ApiError {
    message: Option<Value>,
    error: Option<Value>,
}

fn flatten_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(flatten_value).collect();
            (!parts.is_empty()).then(|| parts.join("; "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map.values().filter_map(flatten_value).collect();
            (!parts.is_empty()).then(|| parts.join("; "))
        }
        _ => None,
    }
}

pub(super) fn error_message(text: &str) -> String {
    serde_json::from_str::<ApiError>(text)
        .ok()
        .and_then(|error| {
            error
                .message
                .as_ref()
                .and_then(flatten_value)
                .or_else(|| error.error.as_ref().and_then(flatten_value))
        })
        .unwrap_or_else(|| text.chars().take(300).collect())
}

pub(super) fn api_error(platform: Platform, status: u16, text: &str, write: bool) -> String {
    let message = error_message(text);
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
        return format!(
            "{} API {status}：{message}（可能触发了 {} 未认证限流，填写 Token 可提高配额）",
            platform.label(),
            platform.label()
        );
    } else if status == 404 {
        "（仓库不存在，或私有仓库需要 Token）"
    } else {
        ""
    };
    format!("{} API {status}：{message}{hint}", platform.label())
}

/// Percent-encode a path segment (GitLab project IDs encode `/` as `%2F`).
pub(super) fn encode_path(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            output.push(byte as char);
        } else {
            output.push('%');
            output.push_str(&format!("{byte:02X}"));
        }
    }
    output
}

pub(super) fn encode_query(input: &str) -> String {
    encode_path(input)
}
