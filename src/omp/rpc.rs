//! RPC frame handling and bounded log-buffer helpers for omp sessions.

use std::process::ChildStdin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::{RunShared, RunStatus};

/// Cap for the in-memory log tail shown in the UI (bytes, trimmed at char boundaries).
pub(super) const MAX_OUTPUT_BYTES: usize = 32_768;
const MAX_TOOL_DETAIL_CHARS: usize = 3_000;
const MAX_TOOL_OUTPUT_CHARS: usize = 2_000;
const MAX_THINKING_CHARS: usize = 6_000;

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

fn one_line(text: &str, max_chars: usize) -> String {
    let flat = text.replace(['\r', '\n'], " ");
    let flat = flat.trim();
    if flat.is_empty() {
        String::new()
    } else {
        clip_chars(flat, max_chars)
    }
}

/// One-line primary argument shown in the tool card head (command, path,
/// pattern/query, or a compact args summary).
fn tool_target(args: Option<&Value>) -> String {
    let Some(args) = args else {
        return String::new();
    };
    if args.is_null() {
        return String::new();
    }
    if let Some(command) = args.get("command").and_then(Value::as_str) {
        return one_line(command, 160);
    }
    if let Some(path) = args
        .get("path")
        .or_else(|| args.get("file_path"))
        .and_then(Value::as_str)
    {
        if let Some(pattern) = args
            .get("pattern")
            .and_then(Value::as_str)
            .filter(|pattern| !pattern.trim().is_empty())
        {
            return format!("{} · {}", one_line(pattern, 80), one_line(path, 120));
        }
        return one_line(path, 160);
    }
    if let Some(pattern) = args.get("pattern").and_then(Value::as_str) {
        return one_line(pattern, 160);
    }
    if let Some(query) = args.get("query").and_then(Value::as_str) {
        return one_line(query, 160);
    }
    if let Some(input) = args.get("input").and_then(Value::as_str) {
        if let Some(path) = input.lines().find_map(|line| {
            line.trim()
                .strip_prefix("@@:open")
                .map(str::trim)
                .filter(|path| !path.is_empty())
        }) {
            return path.to_string();
        }
        return one_line(input, 160);
    }
    if let Some(url) = args.get("url").and_then(Value::as_str) {
        return one_line(url, 160);
    }
    if let Some(thoughts) = args.get("thoughts").and_then(Value::as_str) {
        return one_line(thoughts, 120);
    }
    one_line(&args.to_string(), 160)
}

/// Expanded tool body detail: full command / edit input / file content, or
/// pretty-printed args for other tools.
fn tool_detail(args: Option<&Value>) -> String {
    let Some(args) = args else {
        return String::new();
    };
    if let Some(object) = args.as_object() {
        if let Some(command) = object.get("command").and_then(Value::as_str) {
            let mut detail = String::new();
            if let Some(cwd) = object.get("cwd").and_then(Value::as_str) {
                detail.push_str(&format!("cwd: {cwd}\n"));
            }
            detail.push_str(command);
            return clip_chars(&detail, MAX_TOOL_DETAIL_CHARS);
        }
        if let Some(input) = object.get("input").and_then(Value::as_str) {
            let mut detail = String::new();
            if let Some(path) = object
                .get("path")
                .or_else(|| object.get("file_path"))
                .and_then(Value::as_str)
            {
                detail.push_str(&format!("{path}\n"));
            }
            detail.push_str(input);
            return clip_chars(&detail, MAX_TOOL_DETAIL_CHARS);
        }
        if let Some(content) = object.get("content").and_then(Value::as_str) {
            let mut detail = String::new();
            if let Some(path) = object
                .get("path")
                .or_else(|| object.get("file_path"))
                .and_then(Value::as_str)
            {
                detail.push_str(&format!("{path}\n"));
            }
            detail.push_str(content);
            return clip_chars(&detail, MAX_TOOL_DETAIL_CHARS);
        }
    }
    let pretty = serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string());
    clip_chars(&pretty, MAX_TOOL_DETAIL_CHARS)
}

fn extract_tool_text(result: Option<&Value>) -> String {
    let Some(result) = result else {
        return String::new();
    };
    if let Some(text) = result.as_str() {
        return text.to_string();
    }
    if let Some(content) = result.get("content") {
        if let Some(text) = content.as_str() {
            return text.to_string();
        }
        if let Some(blocks) = content.as_array() {
            let joined = blocks
                .iter()
                .filter_map(|block| {
                    if block.get("type").and_then(Value::as_str) == Some("text") {
                        block.get("text").and_then(Value::as_str)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            if !joined.trim().is_empty() {
                return joined;
            }
        }
    }
    for key in ["output", "text", "message", "error"] {
        if let Some(text) = result.get(key).and_then(Value::as_str) {
            return text.to_string();
        }
    }
    String::new()
}

fn summarize_tool_result(result: Option<&Value>, is_error: bool) -> (String, String) {
    let text = extract_tool_text(result).trim().to_string();
    let mut summary = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_string();
    if let Some(code) = result
        .and_then(|result| result.get("details"))
        .and_then(|details| details.get("exitCode"))
        .and_then(Value::as_i64)
        .filter(|code| *code != 0)
    {
        summary = if summary.is_empty() {
            format!("退出码 {code}")
        } else {
            format!("退出码 {code} · {summary}")
        };
    }
    if summary.is_empty() && is_error {
        summary = "工具执行失败".to_string();
    }
    (
        clip_chars(&summary, 160),
        clip_chars(&text, MAX_TOOL_OUTPUT_CHARS),
    )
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

fn extract_assistant_thinking(message: &Value) -> String {
    match message.get("content") {
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("thinking"))
            .filter(|block| block.get("narration").and_then(Value::as_bool) != Some(true))
            .filter_map(|block| block.get("thinking").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn emit_thinking(shared: &RunShared, text: &str, duration_ms: Option<u64>) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let payload = serde_json::json!({
        "text": clip_chars(text, MAX_THINKING_CHARS),
        "duration_ms": duration_ms,
    });
    shared.emit_line(&format!("[思考] {payload}"));
}

fn flush_thinking(shared: &RunShared, fallback: &str) {
    if let Some((text, duration_ms)) = shared.finish_thinking(fallback) {
        emit_thinking(shared, &text, duration_ms);
    }
}

fn emit_usage(shared: &RunShared, message: &Value) {
    let Some(usage) = message.get("usage").filter(|usage| usage.is_object()) else {
        return;
    };
    let input = usage.get("input").and_then(Value::as_u64).unwrap_or(0);
    let output = usage.get("output").and_then(Value::as_u64).unwrap_or(0);
    let cache_read = usage.get("cacheRead").and_then(Value::as_u64).unwrap_or(0);
    let cache_write = usage.get("cacheWrite").and_then(Value::as_u64).unwrap_or(0);
    let total = usage
        .get("totalTokens")
        .and_then(Value::as_u64)
        .unwrap_or(input + output + cache_read + cache_write);
    let cost = usage
        .get("cost")
        .and_then(|cost| cost.get("total"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let duration_ms = message.get("duration").and_then(Value::as_u64);
    if input == 0
        && output == 0
        && cache_read == 0
        && cache_write == 0
        && total == 0
        && cost <= 0.0
    {
        return;
    }
    let payload = serde_json::json!({
        "model": message.get("model").and_then(Value::as_str).unwrap_or(""),
        "input": input,
        "output": output,
        "cache_read": cache_read,
        "cache_write": cache_write,
        "total": total,
        "cost": cost,
        "duration_ms": duration_ms,
    });
    shared.emit_line(&format!("[用量] {payload}"));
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
        "message_start" => {
            shared.reset_thinking();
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
                match event.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                            flush_thinking(shared, "");
                            shared.emit_text(delta);
                        }
                    }
                    Some("thinking_start") => {
                        shared.thinking_start();
                    }
                    Some("thinking_delta") => {
                        if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                            shared.thinking_delta(delta);
                        }
                    }
                    Some("thinking_end") => {
                        let fallback = event
                            .get("content")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        flush_thinking(shared, fallback);
                    }
                    _ => {}
                }
            }
        }
        "message_end" => {
            if let Some(message) = frame.get("message") {
                if message.get("role").and_then(Value::as_str) == Some("assistant") {
                    let thinking = extract_assistant_thinking(message);
                    flush_thinking(shared, &thinking);
                    shared.reset_thinking();
                    emit_usage(shared, message);
                    let text = extract_assistant_text(message);
                    if !text.trim().is_empty() {
                        shared.set_final_answer(&text);
                    }
                }
            }
        }
        "tool_execution_start" => {
            flush_thinking(shared, "");
            let id = frame
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = frame
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let args = frame.get("args");
            let target = tool_target(args);
            let detail = tool_detail(args);
            let intent = frame.get("intent").and_then(Value::as_str).unwrap_or("");
            shared.tool_started(if id.is_empty() { name } else { id });
            let payload = serde_json::json!({
                "id": id,
                "name": name,
                "target": target,
                "detail": detail,
                "intent": intent,
            });
            shared.emit_line(&format!("[工具开始] {payload}"));
        }
        "tool_execution_end" => {
            flush_thinking(shared, "");
            let id = frame
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = frame
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let failed = frame
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let duration_ms = shared.tool_finished(if id.is_empty() { name } else { id });
            let (summary, output) = summarize_tool_result(frame.get("result"), failed);
            let payload = serde_json::json!({
                "id": id,
                "name": name,
                "is_error": failed,
                "duration_ms": duration_ms,
                "summary": summary,
                "output": output,
            });
            shared.emit_line(&format!("[工具结束] {payload}"));
        }
        "auto_compaction_start" | "manual_compaction_start" => {
            shared.emit_line("[omp info] 正在压缩会话上下文…");
        }
        "auto_compaction_end" | "manual_compaction_end" => {
            let error = frame
                .get("errorMessage")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !error.is_empty() {
                shared.emit_line(&format!("[omp error] 上下文压缩失败：{error}"));
            } else if frame.get("skipped").and_then(Value::as_bool) == Some(true) {
                shared.emit_line("[omp info] 上下文压缩已跳过");
            } else {
                shared.emit_line("[omp info] 会话上下文压缩完成");
            }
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
