use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// One-shot local HTTP server returning a canned response and recording the
/// request line + headers + body it received.
fn spawn_mock_with_headers(
    status: u16,
    headers: &'static str,
    body: &'static str,
) -> (String, Arc<Mutex<String>>) {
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
            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    });
    (format!("http://{addr}"), captured)
}

fn spawn_mock(status: u16, body: &'static str) -> (String, Arc<Mutex<String>>) {
    spawn_mock_with_headers(status, "", body)
}

#[test]
fn sniffs_image_mime_and_github_hosts() {
    use super::images::{is_github_host, sniff_mime};

    assert_eq!(sniff_mime(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
    assert_eq!(sniff_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
    assert_eq!(sniff_mime(b"GIF89a..."), Some("image/gif"));
    assert_eq!(
        sniff_mime(b"RIFF\x00\x00\x00\x00WEBPVP8 "),
        Some("image/webp")
    );
    assert_eq!(sniff_mime(b"<html>"), None);

    assert!(is_github_host(
        "https://github.com/user-attachments/assets/x"
    ));
    assert!(is_github_host(
        "https://private-user-images.githubusercontent.com/1/a.png"
    ));
    assert!(is_github_host("https://api.github.com/x"));
    assert!(!is_github_host("https://example.com/a.png"));
    assert!(!is_github_host("https://evilgithub.com/a.png"));
    assert!(!is_github_host(
        "https://github-production-user-asset-6210df.s3.amazonaws.com/x.png"
    ));
}

#[test]
fn download_image_follows_redirect_and_sniffs_png() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let png: &'static [u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRfake-body";
    std::thread::spawn(move || {
        for attempt in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if line == "\r\n" || line == "\n" {
                    break;
                }
            }
            let response = if attempt == 0 {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{addr}/real.png\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    png.len()
                )
            };
            let _ = stream.write_all(response.as_bytes());
            if attempt == 1 {
                let _ = stream.write_all(png);
            }
            let _ = stream.flush();
        }
    });

    let image = download_image_for(
        Platform::GitHub,
        &format!("http://{addr}/assets/1"),
        None,
    )
    .expect("download");
    assert_eq!(image.mime, "image/png");
    assert_eq!(image.bytes, png.len());
    use base64::Engine as _;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&image.base64)
        .unwrap();
    assert_eq!(decoded, png);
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

    assert_eq!(
        normalize_repo("https://gitlab.com/group/sub/repo/"),
        Some("gitlab.com/group/sub/repo".into())
    );
    assert_eq!(
        normalize_repo("gitlab.com/group/repo.git"),
        Some("gitlab.com/group/repo".into())
    );
    assert_eq!(
        normalize_repo("gitlab:group/repo"),
        Some("gitlab.com/group/repo".into())
    );
    assert_eq!(
        normalize_repo("https://gitlab.com/group/repo/-/issues"),
        Some("gitlab.com/group/repo".into())
    );
    assert_eq!(
        normalize_repo("https://gitee.com/owner/repo/"),
        Some("gitee.com/owner/repo".into())
    );
    assert_eq!(
        normalize_repo("gitee.com/owner/repo.git"),
        Some("gitee.com/owner/repo".into())
    );
    assert_eq!(
        normalize_repo("gitee:owner/repo"),
        Some("gitee.com/owner/repo".into())
    );
    assert_eq!(normalize_repo("https://example.com/owner/repo"), None);
    assert_eq!(normalize_repo("https://gitee.com/owner"), None);
    assert_eq!(normalize_repo("https://gitlab.com/owner"), None);

    // SSH / scp-like Git remote URLs.
    assert_eq!(
        normalize_repo("git@github.com:owner/repo.git"),
        Some("owner/repo".into())
    );
    assert_eq!(
        normalize_repo("ssh://git@github.com/owner/repo.git"),
        Some("owner/repo".into())
    );
    assert_eq!(
        normalize_repo("git@gitlab.com:group/sub/repo.git"),
        Some("gitlab.com/group/sub/repo".into())
    );
    assert_eq!(
        normalize_repo("ssh://git@gitlab.com/group/repo.git"),
        Some("gitlab.com/group/repo".into())
    );
    assert_eq!(
        normalize_repo("git@gitee.com:owner/repo.git"),
        Some("gitee.com/owner/repo".into())
    );
    assert_eq!(normalize_repo("git@example.com:owner/repo.git"), None);
}

#[test]
fn repo_refs_build_provider_urls() {
    let github = RepoRef::parse("o/r").unwrap();
    assert_eq!(github.platform, Platform::GitHub);
    assert_eq!(github.commit_url("abc"), "https://github.com/o/r/commit/abc");
    assert_eq!(github.tag_url("v1"), "https://github.com/o/r/tree/v1");
    assert_eq!(github.git_host(), "github.com");
    assert_eq!(github.git_username(), "x-access-token");

    let gitlab = RepoRef::parse("gitlab.com/group/sub/repo").unwrap();
    assert_eq!(gitlab.platform, Platform::GitLab);
    assert_eq!(
        gitlab.commit_url("abc"),
        "https://gitlab.com/group/sub/repo/-/commit/abc"
    );
    assert_eq!(
        gitlab.tag_url("v1"),
        "https://gitlab.com/group/sub/repo/-/tree/v1"
    );
    assert_eq!(gitlab.issue_url(&IssueNumber::from(42)), "https://gitlab.com/group/sub/repo/-/issues/42");
    assert_eq!(gitlab.git_host(), "gitlab.com");
    assert_eq!(gitlab.git_username(), "oauth2");

    let gitee = RepoRef::parse("https://gitee.com/owner/repo").unwrap();
    assert_eq!(gitee.platform, Platform::Gitee);
    assert_eq!(gitee.commit_url("abc"), "https://gitee.com/owner/repo/commit/abc");
    assert_eq!(gitee.tag_url("v1"), "https://gitee.com/owner/repo/tree/v1");
    assert_eq!(gitee.git_host(), "gitee.com");
    assert_eq!(gitee.git_username(), "owner");
}

#[test]
fn issue_number_accepts_legacy_integers_and_gitee_strings() {
    let numeric: IssueNumber = serde_json::from_str("42").unwrap();
    assert_eq!(numeric.as_str(), "42");
    assert_eq!(numeric, 42);
    let string: IssueNumber = serde_json::from_str("\"I123ABC\"").unwrap();
    assert_eq!(string.as_str(), "I123ABC");
    assert_eq!(serde_json::to_string(&numeric).unwrap(), "\"42\"");

    let issue: Issue = serde_json::from_str(
        r#"{"id":1,"number":"I123ABC","title":"Bug","body":null,"state":"open","user":null,"created_at":"t","updated_at":"t","html_url":"https://gitee.com/o/r/issues/I123ABC"}"#,
    )
    .unwrap();
    assert_eq!(issue.number.as_str(), "I123ABC");
}

#[test]
fn github_fetch_filters_pull_requests_and_keeps_legacy_path() {
    let (base, captured) = spawn_mock(
        200,
        r#"[
            {"id":1,"number":42,"title":"Issue","body":"body","state":"open","user":{"login":"alice"},"labels":[{"name":"bug","color":"d73a4a"}],"comments":2,"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-02T00:00:00Z","html_url":"https://github.com/o/r/issues/42"},
            {"id":2,"number":43,"title":"PR","body":null,"state":"open","user":null,"labels":[],"comments":0,"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-02T00:00:00Z","html_url":"https://github.com/o/r/pull/43","pull_request":{}}
        ]"#,
    );
    let result =
        fetch_issues_at(&base, false, "o/r", "open", 1, 2, Some("tok"), None, None)
            .expect("fetch");
    assert_eq!(result.issues.len(), 1);
    assert_eq!(result.issues[0].number.as_str(), "42");
    assert!(result.has_more);
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with(
            "GET /repos/o/r/issues?state=open&sort=updated&direction=desc&per_page=2&page=1 "
        ),
        "{request}"
    );
    assert!(request.contains("authorization: Bearer tok"), "{request}");
}

#[test]
fn gitlab_fetch_maps_fields_and_uses_encoded_project_path() {
    let (base, captured) = spawn_mock(
        200,
        r##"[{
            "id":11,
            "iid":42,
            "title":"Crash",
            "description":"steps",
            "state":"opened",
            "author":{"username":"alice"},
            "labels":["bug",{"name":"urgent","color":"#ff0000"}],
            "user_notes_count":3,
            "created_at":"2026-01-01T00:00:00Z",
            "updated_at":"2026-01-02T00:00:00Z",
            "web_url":"https://gitlab.com/group/repo/-/issues/42"
        }]"##,
    );
    let result = fetch_issues_at(
        &base,
        false,
        "gitlab.com/group/repo",
        "open",
        1,
        1,
        Some("tok"),
        None,
        None,
    )
    .expect("fetch");
    assert_eq!(result.issues.len(), 1);
    let issue = &result.issues[0];
    assert_eq!(issue.id, 11);
    assert_eq!(issue.number.as_str(), "42");
    assert_eq!(issue.title, "Crash");
    assert_eq!(issue.body.as_deref(), Some("steps"));
    assert_eq!(issue.state, "open");
    assert_eq!(issue.user.as_ref().map(|user| user.login.as_str()), Some("alice"));
    assert_eq!(issue.labels.len(), 2);
    assert_eq!(issue.labels[0].name, "bug");
    assert_eq!(issue.labels[1].color.as_deref(), Some("ff0000"));
    assert_eq!(issue.comments, 3);
    assert_eq!(issue.html_url, "https://gitlab.com/group/repo/-/issues/42");
    assert!(result.has_more);

    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with(
            "GET /projects/group%2Frepo/issues?state=opened&order_by=updated_at&sort=desc&per_page=1&page=1 "
        ),
        "{request}"
    );
    assert!(request.contains("private-token: tok"), "{request}");
    assert!(request.contains("authorization: Bearer tok"), "{request}");
}

#[test]
fn gitee_fetch_maps_fields_and_passes_access_token() {
    let (base, captured) = spawn_mock(
        200,
        r##"[{
            "id":99,
            "number":"I123ABC",
            "title":"Bug",
            "body":"details",
            "state":"progressing",
            "user":{"login":"bob"},
            "labels":[{"name":"bug","color":"#ff0000"}],
            "comments":2,
            "created_at":"2026-01-01T00:00:00Z",
            "updated_at":"2026-01-02T00:00:00Z",
            "html_url":"https://gitee.com/o/r/issues/I123ABC"
        }]"##,
    );
    let result = fetch_issues_at(
        &base,
        false,
        "gitee.com/o/r",
        "open",
        1,
        1,
        Some("tok"),
        None,
        None,
    )
    .expect("fetch");
    assert_eq!(result.issues.len(), 1);
    let issue = &result.issues[0];
    assert_eq!(issue.id, 99);
    assert_eq!(issue.number.as_str(), "I123ABC");
    assert_eq!(issue.state, "open");
    assert_eq!(issue.user.as_ref().map(|user| user.login.as_str()), Some("bob"));
    assert_eq!(issue.labels[0].color.as_deref(), Some("ff0000"));
    assert_eq!(issue.comments, 2);
    assert!(result.has_more);

    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with(
            "GET /repos/o/r/issues?state=open&sort=updated&direction=desc&per_page=1&page=1&access_token=tok "
        ),
        "{request}"
    );
}

#[test]
fn github_fetch_sends_since_and_handles_not_modified() {
    let (base, captured) = spawn_mock_with_headers(304, "ETag: \"etag-1\"\r\n", "");
    let result = fetch_issues_at(
        &base,
        false,
        "o/r",
        "open",
        1,
        50,
        Some("tok"),
        Some("2026-01-01T23:59:00Z"),
        Some("\"etag-1\""),
    )
    .expect("fetch");
    assert!(result.not_modified);
    assert!(result.issues.is_empty());
    assert!(!result.has_more);
    assert_eq!(result.etag.as_deref(), Some("\"etag-1\""));
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with(
            "GET /repos/o/r/issues?state=open&sort=updated&direction=desc&per_page=50&page=1&since=2026-01-01T23%3A59%3A00Z "
        ),
        "{request}"
    );
    assert!(
        request
            .to_ascii_lowercase()
            .contains("if-none-match: \"etag-1\""),
        "{request}"
    );
}

#[test]
fn github_fetch_returns_etag_for_next_poll() {
    let (base, _) = spawn_mock_with_headers(
        200,
        "ETag: W/\"etag-2\"\r\n",
        r#"[{"id":1,"number":42,"title":"Issue","body":null,"state":"open","user":null,"labels":[],"comments":0,"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-02T00:00:00Z","html_url":"https://github.com/o/r/issues/42"}]"#,
    );
    let result = fetch_issues_at(&base, false, "o/r", "open", 1, 50, None, None, None)
        .expect("fetch");
    assert!(!result.not_modified);
    assert_eq!(result.issues.len(), 1);
    assert_eq!(result.etag.as_deref(), Some("W/\"etag-2\""));
}

#[test]
fn gitlab_fetch_sends_updated_after_and_etag() {
    let (base, captured) = spawn_mock(200, "[]");
    let result = fetch_issues_at(
        &base,
        false,
        "gitlab.com/group/repo",
        "open",
        1,
        50,
        Some("tok"),
        Some("2026-01-01T23:59:00Z"),
        Some("\"gl-etag\""),
    )
    .expect("fetch");
    assert!(result.issues.is_empty());
    assert!(!result.not_modified);
    let request = captured.lock().unwrap().clone();
    assert!(
        request.contains("&updated_after=2026-01-01T23%3A59%3A00Z "),
        "{request}"
    );
    assert!(
        request
            .to_ascii_lowercase()
            .contains("if-none-match: \"gl-etag\""),
        "{request}"
    );
}

#[test]
fn github_fetch_comments_maps_fields_and_auth() {
    let (base, captured) = spawn_mock(
        200,
        r#"[{"id":77,"body":"已修复","user":{"login":"alice"},"created_at":"2026-01-02T00:00:00Z","updated_at":"2026-01-02T01:00:00Z","html_url":"https://github.com/o/r/issues/42#issuecomment-77"}]"#,
    );
    let comments = fetch_issue_comments_at(
        &base,
        false,
        "o/r",
        &IssueNumber::from(42),
        1,
        100,
        Some("tok"),
    )
    .expect("comments");
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].id, 77);
    assert_eq!(comments[0].body, "已修复");
    assert_eq!(
        comments[0].user.as_ref().map(|user| user.login.as_str()),
        Some("alice")
    );
    assert_eq!(
        comments[0].html_url,
        "https://github.com/o/r/issues/42#issuecomment-77"
    );
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with("GET /repos/o/r/issues/42/comments?per_page=100&page=1 "),
        "{request}"
    );
    assert!(request.contains("authorization: Bearer tok"), "{request}");
}

#[test]
fn gitlab_fetch_comments_filters_system_notes() {
    let (base, captured) = spawn_mock(
        200,
        r#"[{"id":1,"body":"system","system":true,"author":{"username":"bot"},"created_at":"t","updated_at":"t"},{"id":2,"body":"reply","system":false,"author":{"username":"bob"},"created_at":"2026-01-02T00:00:00Z","updated_at":"2026-01-02T00:00:00Z"}]"#,
    );
    let comments = fetch_issue_comments_at(
        &base,
        false,
        "gitlab.com/group/repo",
        &IssueNumber::from(42),
        1,
        100,
        Some("tok"),
    )
    .expect("comments");
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].id, 2);
    assert_eq!(comments[0].body, "reply");
    assert_eq!(
        comments[0].user.as_ref().map(|user| user.login.as_str()),
        Some("bob")
    );
    assert_eq!(
        comments[0].html_url,
        "https://gitlab.com/group/repo/-/issues/42#note_2"
    );
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with(
            "GET /projects/group%2Frepo/issues/42/notes?per_page=100&page=1&sort=asc&order_by=created_at "
        ),
        "{request}"
    );
    assert!(request.contains("private-token: tok"), "{request}");
}

#[test]
fn gitee_fetch_comments_maps_fields() {
    let (base, captured) = spawn_mock(
        200,
        r#"[{"id":88,"body":"回复","user":{"login":"carol"},"created_at":"2026-01-02T00:00:00Z","updated_at":"2026-01-02T00:00:00Z"}]"#,
    );
    let comments = fetch_issue_comments_at(
        &base,
        false,
        "gitee.com/o/r",
        &IssueNumber::from("I123ABC"),
        1,
        100,
        Some("tok"),
    )
    .expect("comments");
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].id, 88);
    assert_eq!(comments[0].body, "回复");
    assert_eq!(
        comments[0].user.as_ref().map(|user| user.login.as_str()),
        Some("carol")
    );
    assert_eq!(
        comments[0].html_url,
        "https://gitee.com/o/r/issues/I123ABC#note-88"
    );
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with(
            "GET /repos/o/r/issues/I123ABC/comments?per_page=100&page=1&access_token=tok "
        ),
        "{request}"
    );
}

#[test]
fn fetch_comments_all_reads_single_short_page() {
    let (base, _) = spawn_mock(
        200,
        r#"[{"id":77,"body":"one","user":{"login":"alice"},"created_at":"t","updated_at":"t","html_url":"u"}]"#,
    );
    let comments =
        fetch_issue_comments_all_at(&base, false, "o/r", &IssueNumber::from(42), Some("tok"))
            .expect("comments");
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].body, "one");
}

#[test]
fn download_image_file_writes_and_reuses_cache() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let png: &'static [u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRfake-body";
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
                break;
            }
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            png.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.write_all(png);
        let _ = stream.flush();
    });
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "oopshelper-image-test-{}-{unique}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let url = format!("http://{addr}/a.png");
    let path = download_image_file_for(Platform::GitHub, &url, None, &dir).expect("download");
    assert_eq!(std::fs::read(&path).unwrap(), png);
    let cached = download_image_file_for(Platform::GitHub, &url, None, &dir).expect("cached");
    assert_eq!(cached, path);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn github_comment_and_close_writes() {
    let (base, captured) = spawn_mock(
        201,
        r#"{"id":77,"html_url":"https://github.com/o/r/issues/42#issuecomment-77"}"#,
    );
    let info = upsert_issue_comment_at(
        &base,
        false,
        "o/r",
        &IssueNumber::from(42),
        "已修复",
        None,
        "tok",
    )
    .expect("create comment");
    assert_eq!(info.id, 77);
    assert_eq!(
        info.html_url,
        "https://github.com/o/r/issues/42#issuecomment-77"
    );
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with("POST /repos/o/r/issues/42/comments "),
        "{request}"
    );
    assert!(request.contains("Bearer tok"), "{request}");
    assert!(request.contains("\"body\""), "{request}");
    assert!(request.contains("已修复"), "{request}");

    let (base, captured) = spawn_mock(
        200,
        r#"{"id":77,"html_url":"https://github.com/o/r/issues/42#issuecomment-77"}"#,
    );
    let info = upsert_issue_comment_at(
        &base,
        false,
        "o/r",
        &IssueNumber::from(42),
        "更新后的总结",
        Some(77),
        "tok",
    )
    .expect("update comment");
    assert_eq!(info.id, 77);
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with("PATCH /repos/o/r/issues/comments/77 "),
        "{request}"
    );
    assert!(request.contains("Bearer tok"), "{request}");
    assert!(request.contains("更新后的总结"), "{request}");

    let (base, captured) = spawn_mock(200, r#"{"state":"closed"}"#);
    close_issue_at(&base, false, "o/r", &IssueNumber::from(42), "tok").expect("close issue");
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with("PATCH /repos/o/r/issues/42 "),
        "{request}"
    );
    assert!(request.contains("Bearer tok"), "{request}");
    assert!(request.contains("\"state\""), "{request}");
    assert!(request.contains("\"closed\""), "{request}");
    assert!(request.contains("\"state_reason\""), "{request}");
    assert!(request.contains("\"completed\""), "{request}");
}

#[test]
fn gitlab_comment_and_close_writes() {
    let (base, captured) = spawn_mock(201, r#"{"id":77}"#);
    let info = upsert_issue_comment_at(
        &base,
        false,
        "gitlab.com/o/r",
        &IssueNumber::from(42),
        "已修复",
        None,
        "tok",
    )
    .expect("create note");
    assert_eq!(info.id, 77);
    assert_eq!(info.html_url, "https://gitlab.com/o/r/-/issues/42#note_77");
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with("POST /projects/o%2Fr/issues/42/notes "),
        "{request}"
    );
    assert!(request.contains("private-token: tok"), "{request}");
    assert!(request.contains("已修复"), "{request}");

    let (base, captured) = spawn_mock(200, r#"{"id":77}"#);
    let info = upsert_issue_comment_at(
        &base,
        false,
        "gitlab.com/o/r",
        &IssueNumber::from(42),
        "更新",
        Some(77),
        "tok",
    )
    .expect("update note");
    assert_eq!(info.id, 77);
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with("PUT /projects/o%2Fr/issues/42/notes/77 "),
        "{request}"
    );
    assert!(request.contains("更新"), "{request}");

    let (base, captured) = spawn_mock(200, r#"{"state":"closed"}"#);
    close_issue_at(
        &base,
        false,
        "gitlab.com/o/r",
        &IssueNumber::from(42),
        "tok",
    )
    .expect("close issue");
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with("PUT /projects/o%2Fr/issues/42 "),
        "{request}"
    );
    assert!(request.contains("\"state_event\""), "{request}");
    assert!(request.contains("\"close\""), "{request}");
}

#[test]
fn gitee_comment_and_close_writes() {
    let (base, captured) = spawn_mock(201, r#"{"id":88}"#);
    let info = upsert_issue_comment_at(
        &base,
        false,
        "gitee.com/o/r",
        &IssueNumber::from("I123ABC"),
        "已修复",
        None,
        "tok",
    )
    .expect("create comment");
    assert_eq!(info.id, 88);
    assert_eq!(
        info.html_url,
        "https://gitee.com/o/r/issues/I123ABC#note-88"
    );
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with("POST /repos/o/r/issues/I123ABC/comments?access_token=tok "),
        "{request}"
    );
    assert!(request.contains("已修复"), "{request}");

    let (base, captured) = spawn_mock(200, r#"{"id":88}"#);
    let info = upsert_issue_comment_at(
        &base,
        false,
        "gitee.com/o/r",
        &IssueNumber::from("I123ABC"),
        "更新",
        Some(88),
        "tok",
    )
    .expect("update comment");
    assert_eq!(info.id, 88);
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with("PATCH /repos/o/r/issues/comments/88?access_token=tok "),
        "{request}"
    );
    assert!(request.contains("更新"), "{request}");

    let (base, captured) = spawn_mock(200, r#"{"state":"closed"}"#);
    close_issue_at(
        &base,
        false,
        "gitee.com/o/r",
        &IssueNumber::from("I123ABC"),
        "tok",
    )
    .expect("close issue");
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with("PATCH /repos/o/issues/I123ABC?access_token=tok "),
        "{request}"
    );
    assert!(request.contains("\"repo\""), "{request}");
    assert!(request.contains("\"r\""), "{request}");
    assert!(request.contains("\"state\""), "{request}");
    assert!(request.contains("\"closed\""), "{request}");
}

#[test]
fn write_errors_include_provider_message_and_hint() {
    let (base, _) = spawn_mock(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    let err = upsert_issue_comment_at(
        &base,
        false,
        "o/r",
        &IssueNumber::from(42),
        "x",
        None,
        "tok",
    )
    .expect_err("403 must fail");
    assert!(err.contains("GitHub API 403"), "{err}");
    assert!(
        err.contains("Resource not accessible by integration"),
        "{err}"
    );
    assert!(err.contains("Issues 写权限"), "{err}");

    let (base, _) = spawn_mock(404, r#"{"message":"404 Not Found"}"#);
    let err = close_issue_at(
        &base,
        false,
        "gitee.com/o/r",
        &IssueNumber::from("I1"),
        "tok",
    )
    .expect_err("404 must fail");
    assert!(err.contains("Gitee API 404"), "{err}");
}
