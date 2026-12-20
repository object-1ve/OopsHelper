//! Dispatch GitHub issues to the local `omp` CLI through its RPC mode.
//!
//! Each run owns an `omp --mode rpc` child on a stable `--session-id`, streams
//! JSONL events into a bounded in-memory transcript and a full log file, and
//! exposes a `RunControl` used by the UI to pause (abort + graceful shutdown) or
//! cancel the session.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::github::Issue;

/// Cap for the in-memory log tail shown in the UI (bytes, trimmed at char boundaries).
const MAX_OUTPUT_BYTES: usize = 32_768;
/// Cap for the issue body embedded into the prompt (characters).
const MAX_BODY_CHARS: usize = 60_000;
const PROMPT_REQUEST_ID: &str = "oopshelper-prompt-1";
const ABORT_REQUEST_ID: &str = "oopshelper-abort-1";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Running,
    Paused,
    Done,
    Failed,
    Stopped,
}

impl RunStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Clone, Debug)]
pub struct RunSnapshot {
    pub status: RunStatus,
    pub output: String,
    /// Text of the most recent assistant message (the final summary when the run completes).
    pub final_answer: String,
    pub exit_code: Option<i32>,
    pub finished_at: Option<String>,
}

struct RunInner {
    snapshot: RunSnapshot,
    log: Option<File>,
    awaiting_settle: bool,
}

struct RunShared {
    inner: Mutex<RunInner>,
}

impl RunShared {
    fn new(status: RunStatus, log: Option<File>, initial_output: Option<&str>) -> Self {
        let mut output = String::new();
        if let Some(previous) = initial_output {
            append_text_bounded(&mut output, previous);
        }
        Self {
            inner: Mutex::new(RunInner {
                snapshot: RunSnapshot {
                    status,
                    output,
                    final_answer: String::new(),
                    exit_code: None,
                    finished_at: None,
                },
                log,
                awaiting_settle: false,
            }),
        }
    }

    fn snapshot(&self) -> RunSnapshot {
        self.lock().snapshot.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RunInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn emit_line(&self, line: &str) {
        let mut inner = self.lock();
        append_bounded(&mut inner.snapshot.output, line);
        if let Some(file) = inner.log.as_mut() {
            let _ = writeln!(file, "{line}");
        }
    }

    fn emit_text(&self, text: &str) {
        let cleaned = strip_ansi(text);
        if cleaned.is_empty() {
            return;
        }
        let mut inner = self.lock();
        append_text_bounded(&mut inner.snapshot.output, &cleaned);
        if let Some(file) = inner.log.as_mut() {
            let _ = write!(file, "{cleaned}");
        }
    }

    fn set_final_answer(&self, text: &str) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            self.lock().snapshot.final_answer = trimmed.to_string();
        }
    }

    fn set_awaiting_settle(&self, value: bool) {
        self.lock().awaiting_settle = value;
    }

    fn take_awaiting_settle(&self) -> bool {
        let mut inner = self.lock();
        std::mem::take(&mut inner.awaiting_settle)
    }

    /// Mark the run terminal unless it already reached a terminal state.
    fn finalize(&self, status: RunStatus, note: Option<&str>) -> bool {
        let mut inner = self.lock();
        if !inner.snapshot.status.is_active() {
            return false;
        }
        if let Some(note) = note {
            append_bounded(&mut inner.snapshot.output, note);
            if let Some(file) = inner.log.as_mut() {
                let _ = writeln!(file, "{note}");
            }
        }
        inner.snapshot.status = status;
        inner.snapshot.finished_at = Some(hms_now());
        true
    }
}

/// Shared handle to a spawned omp RPC process and its live state.
#[derive(Clone)]
pub struct RunControl {
    shared: Arc<RunShared>,
    child: Arc<Mutex<Option<Child>>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    cancelled: Arc<AtomicBool>,
}

impl RunControl {
    pub fn snapshot(&self) -> RunSnapshot {
        self.shared.snapshot()
    }

    /// User-initiated stop: abort the RPC turn and ask omp to exit.
    pub fn cancel(&self) {
        self.request_stop("已请求停止 omp（RPC abort）");
    }

    /// App-shutdown pause: abort the current turn while keeping the session on
    /// disk so it can be resumed with the same `--session-id`.
    pub fn pause(&self) {
        self.request_stop("OopsHelper 正在暂停 omp 会话（RPC abort）");
    }

    fn request_stop(&self, note: &str) {
        if self.cancelled.swap(true, Ordering::SeqCst) {
            return;
        }
        self.shared.emit_line(note);
        let stdin = self.stdin.clone();
        let child = self.child.clone();
        thread::spawn(move || {
            let abort = serde_json::json!({
                "id": ABORT_REQUEST_ID,
                "type": "abort",
            })
            .to_string();
            if let Ok(mut guard) = stdin.lock() {
                if let Some(handle) = guard.as_mut() {
                    let _ = writeln!(handle, "{abort}");
                    let _ = handle.flush();
                }
                // Closing stdin asks omp to drain accepted commands and exit.
                guard.take();
            }

            // Give omp a moment to persist the aborted session, then force kill.
            for _ in 0..25 {
                {
                    let mut guard = child
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match guard.as_mut() {
                        Some(process) => match process.try_wait() {
                            Ok(Some(_)) => {
                                *guard = None;
                                return;
                            }
                            Ok(None) => {}
                            Err(_) => return,
                        },
                        None => return,
                    }
                }
                thread::sleep(Duration::from_millis(100));
            }
            let mut guard = child
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(process) = guard.as_mut() {
                let _ = process.kill();
            }
        });
    }
}

pub fn hms_now() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Generate a lowercase UUID v4-shaped session id without an extra dependency.
pub fn new_session_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let counter = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut state = nanos ^ (pid << 32) ^ counter.wrapping_mul(0x9E37_79B9_7F4A_7C15);

    let mut next = || {
        // splitmix64
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };

    let hi = next();
    let lo = next();
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&hi.to_be_bytes());
    bytes[8..].copy_from_slice(&lo.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0F) | 0x40; // version 4
    bytes[8] = (bytes[8] & 0x3F) | 0x80; // RFC 4122 variant
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

/// Resolve the omp executable: `OMP_BIN` override, then the Tern install
/// location (works when the GUI is launched outside an omp shell), then PATH.
pub fn resolve_omp_program() -> String {
    if let Ok(path) = std::env::var("OMP_BIN") {
        let path = path.trim();
        if !path.is_empty() {
            return path.to_string();
        }
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        let candidate = PathBuf::from(local_app_data)
            .join("Tern")
            .join("omp")
            .join("bin")
            .join("omp.exe");
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "omp".to_string()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max_chars).collect();
    clipped.push_str("\n\n…（正文过长，已截断）");
    clipped
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max_chars).collect();
    clipped.push('…');
    clipped
}

fn issue_context(repo: &str, issue: &Issue) -> String {
    let author = issue
        .user
        .as_ref()
        .map(|user| user.login.as_str())
        .unwrap_or("unknown");
    let labels = if issue.labels.is_empty() {
        "无".to_string()
    } else {
        issue
            .labels
            .iter()
            .map(|label| label.name.as_str())
            .collect::<Vec<_>>()
            .join("、")
    };
    format!(
        "仓库：{repo}\nIssue：{repo}#{number} — {title}\n链接：{url}\n作者：@{author}\n标签：{labels}",
        number = issue.number,
        title = issue.title,
        url = issue.html_url,
    )
}

/// Build the initial prompt handed to omp: create a local branch, fix the issue,
/// verify and summarize; never push.
pub fn build_prompt(repo: &str, issue: &Issue) -> String {
    let raw_body = issue.body.as_deref().unwrap_or("").trim();
    let body = if raw_body.is_empty() {
        "（无正文）".to_string()
    } else {
        truncate_chars(raw_body, MAX_BODY_CHARS)
    };

    format!(
        "你正在本地仓库中修复一个 GitHub issue：{repo}#{number} — {title}\n\n\
{context}\n\n\
## 任务要求\n\
1. 先运行 `git status` 确认工作区和当前分支状态；基于当前 HEAD 创建并切换到分支 `oopshelper/issue-{number}`（若该分支已存在则直接切换）。\n\
2. 阅读并理解 issue 描述，定位相关代码，做出最小且正确的修复。\n\
3. 运行仓库中相关的测试或检查命令验证修改。\n\
4. 完成后确保所有修改已在分支 `oopshelper/issue-{number}` 上提交（`git add` + `git commit`）。\n\
5. 不要执行 `git push`，不要向远端推送分支或创建 PR。\n\
6. 完成后用简洁中文总结：问题原因、修改的文件、验证结果。\n\n\
## Issue 正文\n{body}\n",
        repo = repo,
        number = issue.number,
        title = issue.title,
        context = issue_context(repo, issue),
        body = body,
    )
}

/// Prompt used when an interrupted session is resumed with `--session-id`.
pub fn build_resume_prompt(repo: &str, issue: &Issue) -> String {
    format!(
        "继续修复 GitHub issue：{repo}#{number} — {title}\n\n\
{context}\n\n\
此前的 omp 会话被暂停（OopsHelper 关闭），请不要从头重做：\n\
1. 先检查 `git status`、当前分支 `oopshelper/issue-{number}` 和已有修改，判断哪些步骤已经完成。\n\
2. 继续完成剩余的修复；如果已经修好，则补跑相关测试或检查确认。\n\
3. 完成后确保所有修改已在分支 `oopshelper/issue-{number}` 上提交。\n\
4. 仍然不要执行 `git push`，不要创建 PR。\n\
5. 完成后用简洁中文总结：问题原因、修改的文件、验证结果，以及仍未完成的事项（如果有）。\n",
        repo = repo,
        number = issue.number,
        title = issue.title,
        context = issue_context(repo, issue),
    )
}

/// Strip common ANSI escape sequences from captured log lines.
pub fn strip_ansi(input: &str) -> String {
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

fn append_bounded(output: &mut String, line: &str) {
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    output.push_str(line);
    output.push('\n');
    trim_tail(output);
}

fn append_text_bounded(output: &mut String, text: &str) {
    output.push_str(text);
    trim_tail(output);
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
        path.to_string()
    } else if let Some(pattern) = args.get("pattern").and_then(Value::as_str) {
        pattern.to_string()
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

fn handle_frame(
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

fn spawn_stdout_reader(
    reader: impl Read + Send + 'static,
    shared: Arc<RunShared>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    cancelled: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match reader.read_until(b'\n', &mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let raw = String::from_utf8_lossy(&buffer);
                    let line = raw.trim_end_matches(['\r', '\n']);
                    if line.trim().is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<Value>(line) {
                        Ok(frame) => handle_frame(&shared, &stdin, &cancelled, &frame),
                        Err(_) => {
                            let cleaned = strip_ansi(line);
                            if !cleaned.trim().is_empty() {
                                shared.emit_line(&format!("[stdout] {}", cleaned.trim_end()));
                            }
                        }
                    }
                }
            }
        }
    });
}

fn spawn_stderr_reader(reader: impl Read + Send + 'static, shared: Arc<RunShared>) {
    thread::spawn(move || {
        let mut reader = BufReader::new(reader);
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match reader.read_until(b'\n', &mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let raw = String::from_utf8_lossy(&buffer);
                    let cleaned = strip_ansi(&raw);
                    let line = cleaned.trim_end_matches(['\r', '\n']);
                    if !line.trim().is_empty() {
                        shared.emit_line(&format!("[stderr] {line}"));
                    }
                }
            }
        }
    });
}

/// Spawn `omp --mode rpc --auto-approve --no-ui --cwd <repo_dir> --session-id <id>`
/// and send the prompt as an RPC `prompt` command over stdin.
pub fn spawn_run(
    program: &str,
    repo_dir: &Path,
    session_id: &str,
    prompt: &str,
    log_path: Option<&Path>,
    append_log: bool,
    prior_output: Option<&str>,
) -> Result<RunControl, String> {
    let mut command = Command::new(program);
    command
        .arg("--mode")
        .arg("rpc")
        .arg("--auto-approve")
        .arg("--no-ui")
        .arg("--cwd")
        .arg(repo_dir)
        .arg("--session-id")
        .arg(session_id)
        .current_dir(repo_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command
        .spawn()
        .map_err(|err| format!("无法启动 omp（{program}）：{err}"))?;

    let Some(mut stdin_child) = child.stdin.take() else {
        let _ = child.kill();
        return Err("omp 未提供 stdin 管道".to_string());
    };
    let prompt_frame = serde_json::json!({
        "id": PROMPT_REQUEST_ID,
        "type": "prompt",
        "message": prompt,
    })
    .to_string();
    if let Err(err) = writeln!(stdin_child, "{prompt_frame}").and_then(|_| stdin_child.flush()) {
        let _ = child.kill();
        return Err(format!("向 omp RPC 发送 prompt 失败：{err}"));
    }

    let log = log_path.and_then(|path| {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut options = OpenOptions::new();
        options.create(true).write(true);
        if append_log {
            options.append(true);
        } else {
            options.truncate(true);
        }
        options.open(path).ok()
    });

    let shared = Arc::new(RunShared::new(RunStatus::Running, log, prior_output));
    let stdin = Arc::new(Mutex::new(Some(stdin_child)));
    let child_handle = Arc::new(Mutex::new(Some(child)));
    let cancelled = Arc::new(AtomicBool::new(false));

    if let Some(stdout) = {
        let mut guard = child_handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.as_mut().and_then(|process| process.stdout.take())
    } {
        spawn_stdout_reader(
            stdout,
            shared.clone(),
            stdin.clone(),
            cancelled.clone(),
        );
    }
    if let Some(stderr) = {
        let mut guard = child_handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.as_mut().and_then(|process| process.stderr.take())
    } {
        spawn_stderr_reader(stderr, shared.clone());
    }

    {
        let shared = shared.clone();
        let child_handle = child_handle.clone();
        let cancelled = cancelled.clone();
        thread::spawn(move || loop {
            let exited = {
                let mut guard = child_handle
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match guard.as_mut() {
                    Some(process) => match process.try_wait() {
                        Ok(Some(status)) => {
                            *guard = None;
                            Some(status.code())
                        }
                        Ok(None) => None,
                        Err(_) => {
                            *guard = None;
                            Some(None)
                        }
                    },
                    None => break,
                }
            };

            if let Some(exit_code) = exited {
                thread::sleep(Duration::from_millis(120));
                let mut inner = shared.lock();
                inner.snapshot.exit_code = exit_code;
                if inner.snapshot.status.is_active() {
                    let was_cancelled = cancelled.load(Ordering::SeqCst);
                    let status = if was_cancelled {
                        RunStatus::Stopped
                    } else {
                        RunStatus::Failed
                    };
                    let note = if was_cancelled {
                        "[已停止] omp RPC 进程已退出".to_string()
                    } else {
                        format!(
                            "[失败] omp RPC 进程提前退出（退出码 {}）",
                            exit_code
                                .map(|code| code.to_string())
                                .unwrap_or_else(|| "未知".to_string())
                        )
                    };
                    append_bounded(&mut inner.snapshot.output, &note);
                    if let Some(file) = inner.log.as_mut() {
                        let _ = writeln!(file, "{note}");
                    }
                    inner.snapshot.status = status;
                    inner.snapshot.finished_at = Some(hms_now());
                } else if inner.snapshot.finished_at.is_none() {
                    inner.snapshot.finished_at = Some(hms_now());
                }
                break;
            }

            thread::sleep(Duration::from_millis(80));
        });
    }

    Ok(RunControl {
        shared,
        child: child_handle,
        stdin,
        cancelled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::{Label, User};

    fn sample_issue(body: Option<&str>) -> Issue {
        Issue {
            id: 7,
            number: 42,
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

}
