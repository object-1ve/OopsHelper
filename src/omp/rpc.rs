//! RPC frame handling and bounded log-buffer helpers for omp sessions.

use std::process::ChildStdin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::{RunShared, RunStatus};

/// Cap for the in-memory log tail shown in the UI (bytes, trimmed at char boundaries).
pub(super) const MAX_OUTPUT_BYTES: usize = 32_768;

/// Strip common ANSI escape sequences from captured log lines.
pub(super) fn strip_ansi(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            output.push(ch);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(next) = chars.next() {
                    if next == '\u{7}' {
                        break;
                    }
                    if next == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    output
}

fn trim_tail(output: &mut String) {
    if output.len() > MAX_OUTPUT_BYTES {
        let mut start = output.len() - MAX_OUTPUT_BYTES;
        while start < output.len() && !output.is_char_boundary(start) {
            start += 1;
        }
        output.drain(..start);
    }
}

pub(super) fn append_bounded(output: &mut String, line: &str) {
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    output.push_str(line);
    output.push('\n');
    trim_tail(output);
}

pub(super) fn append_text_bounded(output: &mut String, text: &str) {
    output.push_str(text);
    trim_tail(output);
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max_chars).collect();
    clipped.push('…');
    clipped
}

fn close_stdin(stdin: &Arc<Mutex<Option<ChildStdin>>>) {
    if let Ok(mut guard) = stdin.lock() {
        guard.take();
    }
}

fn summarize_args(args: Option<&Value>) -> String {
    let Some(args) = args else {
        return String::new();
    };
    if args.is_null() {
        return String::new();
    }
    let raw = if let Some(command) = args.get("command").and_then(Value::as_str) {
        command.to_string()
    } else if let Some(path) = args
        .get("path")
        .or_else(|| args.get("file_path"))
        .and_then(Value::as_str)
    {
        match args.get("pattern").and_then(Value::as_str) {
            Some(pattern) if !pattern.trim().is_empty() => format!("{pattern} · {path}"),
            _ => path.to_string(),
        }
    } else if let Some(pattern) = args.get("pattern").and_then(Value::as_str) {
        pattern.to_string()
    } else if let Some(input) = args.get("input").and_then(Value::as_str) {
        input
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("@@:open")
                    .map(str::trim)
                    .filter(|path| !path.is_empty())
            })
            .map(str::to_string)
            .unwrap_or_else(|| input.lines().next().unwrap_or("").to_string())
    } else {
        args.to_string()
    };
    let one_line = raw.replace(['\r', '\n'], " ");
    let one_line = one_line.trim();
    if one_line.is_empty() {
        String::new()
    } else {
        format!(" · {}", clip_chars(one_line, 120))
    }
}

fn extract_error(value: &Value) -> String {
    if let Some(message) = value
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
    {
        return message.to_string();
    }
    if let Some(message) = value.get("error").and_then(Value::as_str) {
        return message.to_string();
    }
    if let Some(message) = value.get("message").and_then(Value::as_str) {
        return message.to_string();
    }
    "未知错误".to_string()
}

fn extract_assistant_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

pub(super) fn handle_frame(
    shared: &RunShared,
    stdin: &Arc<Mutex<Option<ChildStdin>>>,
    cancelled: &Arc<AtomicBool>,
    frame: &Value,
) {
    let kind = frame.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "ready" => {
            shared.emit_line("[RPC] omp 已就绪");
        }
        "response" => {
            let success = frame.get("success").and_then(Value::as_bool).unwrap_or(true);
            if !success {
                let command = frame.get("command").and_then(Value::as_str).unwrap_or("");
                let error = extract_error(frame);
                if command == "prompt" {
                    shared.finalize(
                        RunStatus::Failed,
                        Some(&format!("[RPC] prompt 被拒绝：{error}")),
                    );
                    close_stdin(stdin);
                } else if command != "abort" {
                    shared.emit_line(&format!("[RPC] {command} 失败：{error}"));
                }
            }
        }
        "message_update" => {
            if let Some(event) = frame.get("assistantMessageEvent") {
                if event.get("type").and_then(Value::as_str) == Some("text_delta") {
                    if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                        shared.emit_text(delta);
                    }
                }
            }
        }
        "message_end" => {
            if let Some(message) = frame.get("message") {
                if message.get("role").and_then(Value::as_str) == Some("assistant") {
                    let text = extract_assistant_text(message);
                    if !text.trim().is_empty() {
                        shared.set_final_answer(&text);
                    }
                }
            }
        }
        "tool_execution_start" => {
            let name = frame
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let summary = summarize_args(frame.get("args"));
            shared.emit_line(&format!("[工具] {name}{summary}"));
        }
        "tool_execution_end" => {
            let name = frame
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let failed = frame
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let label = if failed { "工具失败" } else { "工具完成" };
            shared.emit_line(&format!("[{label}] {name}"));
        }
        "notice" => {
            let level = frame.get("level").and_then(Value::as_str).unwrap_or("info");
            let message = frame.get("message").and_then(Value::as_str).unwrap_or("");
            if !message.is_empty() {
                shared.emit_line(&format!("[omp {level}] {message}"));
            }
        }
        "extension_error" => {
            let error = frame
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown extension error");
            shared.emit_line(&format!("[扩展错误] {error}"));
        }
        "auto_retry_start" => {
            let attempt = frame.get("attempt").and_then(Value::as_u64);
            let max = frame.get("maxAttempts").and_then(Value::as_u64);
            match (attempt, max) {
                (Some(attempt), Some(max)) => {
                    shared.emit_line(&format!("[重试] 第 {attempt}/{max} 次"))
                }
                _ => shared.emit_line("[重试] 正在重试"),
            }
        }
        "prompt_result" => {
            let status = frame.get("status").and_then(Value::as_str).unwrap_or("");
            let session_settled = frame.get("sessionSettled").and_then(Value::as_bool);
            match status {
                "completed" => {
                    if cancelled.load(Ordering::SeqCst) {
                        shared.finalize(RunStatus::Stopped, Some("[已停止] omp 会话已中止"));
                        close_stdin(stdin);
                    } else if session_settled == Some(false) {
                        shared.set_awaiting_settle(true);
                        shared.emit_line("[进展] 主回合结束，等待后台任务完成…");
                    } else {
                        shared.finalize(RunStatus::Done, Some("[完成] omp 修复结束"));
                        close_stdin(stdin);
                    }
                }
                "aborted" => {
                    if cancelled.load(Ordering::SeqCst) {
                        shared.finalize(RunStatus::Stopped, Some("[已停止] omp 会话已中止"));
                    } else {
                        shared.finalize(RunStatus::Failed, Some("[中止] omp 会话被中止"));
                    }
                    close_stdin(stdin);
                }
                "error" => {
                    let error = extract_error(frame);
                    shared.finalize(
                        RunStatus::Failed,
                        Some(&format!("[失败] omp 回合失败：{error}")),
                    );
                    close_stdin(stdin);
                }
                _ => {}
            }
        }
        "session_settled" => {
            if shared.take_awaiting_settle() {
                if cancelled.load(Ordering::SeqCst) {
                    shared.finalize(RunStatus::Stopped, Some("[已停止] omp 会话已中止"));
                } else {
                    shared.finalize(RunStatus::Done, Some("[完成] omp 修复结束"));
                }
                close_stdin(stdin);
            }
        }
        _ => {}
    }
}
