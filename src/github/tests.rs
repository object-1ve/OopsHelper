use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// One-shot local HTTP server returning a canned response and recording the
/// request line + headers + body it received.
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
    let info = upsert_issue_comment_at(&base, false, "o/r", 42, "更新后的总结", Some(77), "tok")
        .expect("update comment");
    assert_eq!(info.id, 77);
    let request = captured.lock().unwrap().clone();
    assert!(
        request.starts_with("PATCH /repos/o/r/issues/comments/77 "),
        "{request}"
    );
    assert!(request.contains("Bearer tok"), "{request}");
    assert!(request.contains("\"body\""), "{request}");
    assert!(request.contains("更新后的总结"), "{request}");
}

#[test]
fn close_issue_requests_completed_state() {
    let (base, captured) = spawn_mock(200, r#"{"state":"closed"}"#);
    close_issue_at(&base, false, "o/r", 42, "tok").expect("close issue");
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
fn write_errors_include_github_message_and_hint() {
    let (base, _) = spawn_mock(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    let err = upsert_issue_comment_at(&base, false, "o/r", 42, "x", None, "tok")
        .expect_err("403 must fail");
    assert!(err.contains("403"), "{err}");
    assert!(
        err.contains("Resource not accessible by integration"),
        "{err}"
    );
    assert!(err.contains("Issues 写权限"), "{err}");
}
