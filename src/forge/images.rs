//! Download images referenced by issue bodies so they can be attached to the
//! omp RPC `prompt` command (base64 image content blocks).

use base64::Engine as _;

use super::http::build_agent;
use super::Platform;

/// Maximum size for a single downloaded issue image.
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// A downloaded image ready to be sent to omp as `{type:"image", data, mimeType}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedImage {
    pub mime: String,
    pub base64: String,
    pub bytes: usize,
}

fn host_of(url: &str) -> String {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))
        .unwrap_or("");
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority
        .rsplit('@')
        .next()
        .unwrap_or(authority)
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// True when the URL host belongs to GitHub and may receive the GitHub token.
pub(super) fn is_github_host(url: &str) -> bool {
    let host = host_of(url);
    host == "github.com"
        || host.ends_with(".github.com")
        || host == "githubusercontent.com"
        || host.ends_with(".githubusercontent.com")
}

fn is_platform_host(platform: Platform, url: &str) -> bool {
    let host = host_of(url);
    match platform {
        Platform::GitHub => is_github_host(url),
        Platform::GitLab => host == "gitlab.com" || host.ends_with(".gitlab.com"),
        Platform::Gitee => host == "gitee.com" || host.ends_with(".gitee.com"),
    }
}

/// Sniff common web image formats from magic bytes.
pub(super) fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn resolve_mime(bytes: &[u8], content_type: &str) -> Option<String> {
    if let Some(mime) = sniff_mime(bytes) {
        return Some(mime.to_string());
    }
    let header = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    header.starts_with("image/").then_some(header)
}

/// Download one image (blocking; call from a background thread).
///
/// Only URLs hosted by `platform` receive the token as Bearer auth; ureq drops
/// the Authorization header on cross-host redirects (`RedirectAuthHeaders::Never`),
/// so signed CDN URLs work without leaking the token.
pub fn download_image_for(
    platform: Platform,
    url: &str,
    token: Option<&str>,
) -> Result<DownloadedImage, String> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(format!("不是 http(s) 图片地址：{url}"));
    }
    let agent = build_agent(true);
    let mut request = agent
        .get(url)
        .header("Accept", "image/*,*/*;q=0.8")
        .header("User-Agent", "OopsHelper");
    if let Some(token) = token.map(str::trim).filter(|token| !token.is_empty()) {
        if is_platform_host(platform, url) {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
    }
    let mut response = request
        .call()
        .map_err(|err| format!("网络请求失败：{err}"))?;
    let status = response.status().as_u16();
    if status != 200 {
        let hint = match status {
            404 => format!(
                "（图片不存在，或私有仓库附件需要有效的 {} Token）",
                platform.label()
            ),
            403 => "（无权访问该图片，或 Token 权限不足）".to_string(),
            _ => String::new(),
        };
        return Err(format!("HTTP {status}{hint}"));
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_IMAGE_BYTES as u64)
        .read_to_vec()
        .map_err(|err| format!("读取图片失败：{err}"))?;
    if bytes.is_empty() {
        return Err("图片内容为空".to_string());
    }
    let mime = resolve_mime(&bytes, &content_type).ok_or_else(|| {
        let shown = if content_type.trim().is_empty() {
            "未知"
        } else {
            content_type.trim()
        };
        format!("不是图片类型（Content-Type: {shown}）")
    })?;
    if !matches!(
        mime.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    ) {
        return Err(format!("不支持的图片类型：{mime}"));
    }
    let base64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(DownloadedImage {
        mime,
        base64,
        bytes: bytes.len(),
    })
}
