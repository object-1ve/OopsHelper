use super::prompt::{MAX_BODY_CHARS, MAX_ISSUE_IMAGES};
use super::rpc::{MAX_OUTPUT_BYTES, append_bounded, handle_frame, strip_ansi};
use super::*;
use crate::forge::{Issue, IssueNumber, Label, User};

fn sample_issue(body: Option<&str>) -> Issue {
    Issue {
        id: 7,
        number: IssueNumber::from(42),
        title: "Crash on startup".into(),
        body: body.map(str::to_string),
        state: "open".into(),
        user: Some(User {
            login: "alice".into(),
        }),
        labels: vec![Label {
            name: "bug".into(),
            color: Some("d73a4a".into()),
        }],
        comments: 1,
        created_at: "2026-01-01T00:00:00Z".into(),
        updated_at: "2026-01-02T00:00:00Z".into(),
        html_url: "https://github.com/o/r/issues/42".into(),
        pull_request: None,
    }
}

#[test]
fn extracts_image_urls_from_html_and_markdown_bodies() {
    let body = r#"**操作系统**
Windows 10 22H2

<img width="1200" height="800" alt="图片" src="https://github.com/user-attachments/assets/cdf49fdc-4a53-4e77-b4c9-d16c18ce3189" />

![第二张](https://example.com/a.png "title")
<IMG SRC='https://example.com/b.png?x=1&amp;y=2'>
<img src="https://github.com/user-attachments/assets/cdf49fdc-4a53-4e77-b4c9-d16c18ce3189">
<img src="/relative.png">
![bad](not-a-url)
"#;
    let urls = extract_image_urls(body);
    // HTML <img> tags are collected first, then Markdown images; duplicates dropped.
    assert_eq!(
        urls,
        vec![
            "https://github.com/user-attachments/assets/cdf49fdc-4a53-4e77-b4c9-d16c18ce3189"
                .to_string(),
            "https://example.com/b.png?x=1&y=2".to_string(),
            "https://example.com/a.png".to_string(),
        ]
    );
}

#[test]
fn image_urls_are_capped() {
    let body = (0..12)
        .map(|index| format!("![img{index}](https://example.com/{index}.png)"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(extract_image_urls(&body).len(), MAX_ISSUE_IMAGES);
}

#[test]
fn prompt_mentions_attached_images() {
    let prompt = build_prompt(
        "o/r",
        &sample_issue(Some(
            "see <img src=\"https://github.com/user-attachments/assets/abc\">",
        )),
    );
    assert!(prompt.contains("1 张图片已作为附件"), "{prompt}");
    let plain = build_prompt("o/r", &sample_issue(Some("no images")));
    assert!(!plain.contains("作为附件"));
}

#[test]
fn prompt_frame_attaches_images_as_base64_blocks() {
    let image = crate::forge::DownloadedImage {
        mime: "image/png".into(),
        base64: "aGVsbG8=".into(),
        bytes: 5,
    };
    let frame: Value = serde_json::from_str(&prompt_frame("hi", &[image])).unwrap();
    assert_eq!(frame["type"], "prompt");
    assert_eq!(frame["message"], "hi");
    assert_eq!(frame["images"][0]["type"], "image");
    assert_eq!(frame["images"][0]["data"], "aGVsbG8=");
    assert_eq!(frame["images"][0]["mimeType"], "image/png");

    let plain: Value = serde_json::from_str(&prompt_frame("hi", &[])).unwrap();
    assert!(plain.get("images").is_none());
}

#[test]
fn prompt_contains_issue_context_and_branch_rules() {
    let prompt = build_prompt("o/r", &sample_issue(Some("Steps to reproduce")));
    assert!(prompt.contains("o/r#42"));
    assert!(prompt.contains("Crash on startup"));
    assert!(prompt.contains("oopshelper/issue-42"));
    assert!(prompt.contains("Steps to reproduce"));
    assert!(prompt.contains("不要执行 `git push`"));
    assert!(prompt.contains("@alice"));
    assert!(prompt.contains("bug"));
}

#[test]
fn resume_prompt_continues_existing_session() {
    let prompt = build_resume_prompt("o/r", &sample_issue(Some("Steps")));
    assert!(prompt.contains("继续修复"));
    assert!(prompt.contains("oopshelper/issue-42"));
    assert!(prompt.contains("git status"));
    assert!(prompt.contains("不要执行 `git push`"));
}

#[test]
fn prompt_handles_missing_body_and_truncates_large_body() {
    let empty = build_prompt("o/r", &sample_issue(None));
    assert!(empty.contains("（无正文）"));

    let huge = "x".repeat(MAX_BODY_CHARS + 10);
    let truncated = build_prompt("o/r", &sample_issue(Some(&huge)));
    assert!(truncated.contains("已截断"));
    assert!(!truncated.contains(&huge));
}

#[test]
fn ansi_sequences_are_stripped() {
    assert_eq!(strip_ansi("\u{1b}[32mhello\u{1b}[0m world"), "hello world");
    assert_eq!(strip_ansi("plain text"), "plain text");
}

#[test]
fn append_bounded_keeps_tail_on_char_boundary() {
    let mut output = String::new();
    for index in 0..5000 {
        append_bounded(&mut output, &format!("第{index}行 some log text"));
    }
    assert!(output.len() <= MAX_OUTPUT_BYTES + 64);
    assert!(output.contains("第4999行"));
    assert!(output.is_char_boundary(0));
}

#[test]
fn session_ids_are_uuid_v4_shaped() {
    let id = new_session_id();
    assert_eq!(id.len(), 36);
    let parts: Vec<&str> = id.split('-').collect();
    assert_eq!(
        parts.iter().map(|part| part.len()).collect::<Vec<_>>(),
        vec![8, 4, 4, 4, 12]
    );
    assert!(parts[2].starts_with('4'));
    assert!(matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'));
    assert!(id.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '-'));
    assert_eq!(id, id.to_lowercase());
}

fn frame(value: Value) -> Value {
    value
}

#[test]
fn rpc_text_and_tool_events_are_rendered() {
    let shared = RunShared::new(RunStatus::Running, None, None);
    let stdin = Arc::new(Mutex::new(None));
    let cancelled = Arc::new(AtomicBool::new(false));
    handle_frame(
        &shared,
        &stdin,
        &cancelled,
        &frame(serde_json::json!({
            "type": "message_update",
            "assistantMessageEvent": {"type": "text_delta", "delta": "你好"}
        })),
    );
    handle_frame(
        &shared,
        &stdin,
        &cancelled,
        &frame(serde_json::json!({
            "type": "tool_execution_start",
            "toolName": "bash",
            "args": {"command": "cargo test"}
        })),
    );
    handle_frame(
        &shared,
        &stdin,
        &cancelled,
        &frame(serde_json::json!({
            "type": "tool_execution_end",
            "toolName": "bash",
            "isError": false
        })),
    );
    let output = shared.snapshot().output;
    assert!(output.contains("你好"));
    assert!(output.contains("[工具] bash · cargo test"));
    assert!(output.contains("[工具完成] bash"));
}

#[test]
fn rpc_tool_summary_uses_readable_args() {
    let shared = RunShared::new(RunStatus::Running, None, None);
    let stdin = Arc::new(Mutex::new(None));
    let cancelled = Arc::new(AtomicBool::new(false));
    handle_frame(
        &shared,
        &stdin,
        &cancelled,
        &frame(serde_json::json!({
            "type": "tool_execution_start",
            "toolName": "edit",
            "args": {"input": "@@:open src/publish/mod.rs\n@@:find\nold\n@@:rep\nnew"}
        })),
    );
    handle_frame(
        &shared,
        &stdin,
        &cancelled,
        &frame(serde_json::json!({
            "type": "tool_execution_start",
            "toolName": "grep",
            "args": {"pattern": "build_comment", "path": "src"}
        })),
    );
    let output = shared.snapshot().output;
    assert!(output.contains("[工具] edit · src/publish/mod.rs"), "{output}");
    assert!(output.contains("[工具] grep · build_comment · src"), "{output}");
    assert!(!output.contains("@@:find"), "{output}");
}

#[test]
fn rpc_prompt_result_completes_or_fails_run() {
    let shared = RunShared::new(RunStatus::Running, None, None);
    let stdin = Arc::new(Mutex::new(None));
    let cancelled = Arc::new(AtomicBool::new(false));
    handle_frame(
        &shared,
        &stdin,
        &cancelled,
        &frame(serde_json::json!({
            "type": "prompt_result",
            "status": "completed",
            "sessionSettled": true
        })),
    );
    assert_eq!(shared.snapshot().status, RunStatus::Done);

    let shared = RunShared::new(RunStatus::Running, None, None);
    handle_frame(
        &shared,
        &stdin,
        &cancelled,
        &frame(serde_json::json!({
            "type": "prompt_result",
            "status": "error",
            "error": {"message": "provider down"}
        })),
    );
    let snapshot = shared.snapshot();
    assert_eq!(snapshot.status, RunStatus::Failed);
    assert!(snapshot.output.contains("provider down"));
}

#[test]
fn rpc_message_end_captures_final_assistant_answer() {
    let shared = RunShared::new(RunStatus::Running, None, None);
    let stdin = Arc::new(Mutex::new(None));
    let cancelled = Arc::new(AtomicBool::new(false));
    // A tool-only assistant message must not overwrite anything.
    handle_frame(
        &shared,
        &stdin,
        &cancelled,
        &frame(serde_json::json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "content": [{"type": "toolCall", "id": "call_1"}]
            }
        })),
    );
    assert!(shared.snapshot().final_answer.is_empty());

    handle_frame(
        &shared,
        &stdin,
        &cancelled,
        &frame(serde_json::json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": "hmm"},
                    {"type": "text", "text": "问题原因：A\n修改文件：B"}
                ]
            }
        })),
    );
    assert_eq!(
        shared.snapshot().final_answer,
        "问题原因：A\n修改文件：B"
    );

    // User messages are ignored.
    handle_frame(
        &shared,
        &stdin,
        &cancelled,
        &frame(serde_json::json!({
            "type": "message_end",
            "message": {
                "role": "user",
                "content": [{"type": "text", "text": "user text"}]
            }
        })),
    );
    assert_eq!(
        shared.snapshot().final_answer,
        "问题原因：A\n修改文件：B"
    );
}

#[test]
fn rpc_prompt_result_waits_for_session_settled() {
    let shared = RunShared::new(RunStatus::Running, None, None);
    let stdin = Arc::new(Mutex::new(None));
    let cancelled = Arc::new(AtomicBool::new(false));
    handle_frame(
        &shared,
        &stdin,
        &cancelled,
        &frame(serde_json::json!({
            "type": "prompt_result",
            "status": "completed",
            "sessionSettled": false
        })),
    );
    assert_eq!(shared.snapshot().status, RunStatus::Running);
    handle_frame(
        &shared,
        &stdin,
        &cancelled,
        &frame(serde_json::json!({"type": "session_settled"})),
    );
    assert_eq!(shared.snapshot().status, RunStatus::Done);
}
