//! Dispatch forge issues to the local `omp` CLI through its RPC mode.
//!
//! Each run owns an `omp --mode rpc` child on a stable `--session-id`, streams
//! JSONL events into a bounded in-memory transcript and a full log file, and
//! exposes a `RunControl` used by the UI to pause (abort + graceful shutdown) or
//! cancel the session.
//!
//! Module layout:
//! - `mod.rs`: run status/control, process spawning, session ids, readers
//! - `rpc.rs`: JSONL frame handling and log-buffer helpers
//! - `prompt.rs`: issue prompt templates

mod prompt;
mod rpc;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::forge::Platform;

pub use prompt::{build_prompt, build_resume_prompt, extract_image_urls};
use rpc::{append_bounded, append_text_bounded, handle_frame, strip_ansi};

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

#[derive(Default)]
struct ThinkingState {
    text: String,
    started: Option<Instant>,
    emitted: bool,
}

struct RunShared {
    inner: Mutex<RunInner>,
    tool_starts: Mutex<HashMap<String, Instant>>,
    thinking: Mutex<ThinkingState>,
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
            tool_starts: Mutex::new(HashMap::new()),
            thinking: Mutex::new(ThinkingState::default()),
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

    fn tool_started(&self, key: &str) {
        if key.is_empty() {
            return;
        }
        self.tool_starts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key.to_string(), Instant::now());
    }

    fn tool_finished(&self, key: &str) -> Option<u64> {
        if key.is_empty() {
            return None;
        }
        let started = self
            .tool_starts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(key)?;
        Some(started.elapsed().as_millis() as u64)
    }

    fn reset_thinking(&self) {
        let mut state = self
            .thinking
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *state = ThinkingState::default();
    }

    fn thinking_start(&self) {
        let mut state = self
            .thinking
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *state = ThinkingState {
            started: Some(Instant::now()),
            ..Default::default()
        };
    }

    fn thinking_delta(&self, delta: &str) {
        let mut state = self
            .thinking
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.started.is_none() {
            state.started = Some(Instant::now());
        }
        state.text.push_str(delta);
    }

    /// Emit the accumulated thinking block once (falling back to the full
    /// content from `message_end` when no deltas streamed).
    fn finish_thinking(&self, fallback: &str) -> Option<(String, Option<u64>)> {
        let mut state = self
            .thinking
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.emitted {
            return None;
        }
        let text = if !state.text.trim().is_empty() {
            std::mem::take(&mut state.text)
        } else {
            fallback.to_string()
        };
        let duration_ms = state
            .started
            .take()
            .map(|started| started.elapsed().as_millis() as u64);
        state.emitted = true;
        if text.trim().is_empty() {
            None
        } else {
            Some((text, duration_ms))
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

/// Effective omp executable: a configured path/command when non-empty,
/// otherwise the auto-detected default.
pub fn effective_omp_program(configured: Option<&str>) -> String {
    configured
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(resolve_omp_program)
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

fn prompt_frame(prompt: &str, images: &[crate::forge::DownloadedImage]) -> String {
    let mut frame = serde_json::json!({
        "id": PROMPT_REQUEST_ID,
        "type": "prompt",
        "message": prompt,
    });
    if !images.is_empty() {
        let attachments: Vec<Value> = images
            .iter()
            .map(|image| {
                serde_json::json!({
                    "type": "image",
                    "data": image.base64,
                    "mimeType": image.mime,
                })
            })
            .collect();
        frame["images"] = Value::Array(attachments);
    }
    frame.to_string()
}

/// Spawn `omp --mode rpc --auto-approve --no-ui --cwd <repo_dir> --session-id <id>`
/// and send the prompt as an RPC `prompt` command over stdin.
///
/// When `image_urls` is non-empty the prompt frame is sent from a background
/// thread after downloading the images (with `token` for GitHub hosts) and
/// attaching them as base64 `images` blocks; the omp process starts right away
/// so the UI stays responsive and stop/pause still work during the download.
pub fn spawn_run(
    program: &str,
    repo_dir: &Path,
    session_id: &str,
    prompt: &str,
    log_path: Option<&Path>,
    append_log: bool,
    prior_output: Option<&str>,
    image_urls: Vec<String>,
    image_platform: Platform,
    token: Option<String>,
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
    if image_urls.is_empty() {
        let frame = prompt_frame(prompt, &[]);
        if let Err(err) = writeln!(stdin_child, "{frame}").and_then(|_| stdin_child.flush()) {
            let _ = child.kill();
            return Err(format!("向 omp RPC 发送 prompt 失败：{err}"));
        }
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
        spawn_stdout_reader(stdout, shared.clone(), stdin.clone(), cancelled.clone());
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

    if !image_urls.is_empty() {
        let shared = shared.clone();
        let stdin = stdin.clone();
        let cancelled = cancelled.clone();
        let prompt = prompt.to_string();
        thread::spawn(move || {
            shared.emit_line(&format!(
                "[图片] 正在获取 issue 正文中的 {} 张图片…",
                image_urls.len()
            ));
            let mut attachments = Vec::new();
            for url in &image_urls {
                if cancelled.load(Ordering::SeqCst) {
                    return;
                }
                match crate::forge::download_image_for(image_platform, url, token.as_deref()) {
                    Ok(image) => {
                        shared.emit_line(&format!(
                            "[图片] 已下载 {url}（{}，{} KB）",
                            image.mime,
                            image.bytes.div_ceil(1024)
                        ));
                        attachments.push(image);
                    }
                    Err(err) => {
                        shared.emit_line(&format!("[图片] 下载失败 {url}：{err}"));
                    }
                }
            }
            if cancelled.load(Ordering::SeqCst) {
                return;
            }
            let frame = prompt_frame(&prompt, &attachments);
            let written = match stdin.lock() {
                Ok(mut guard) => match guard.as_mut() {
                    Some(handle) => writeln!(handle, "{frame}").and_then(|_| handle.flush()),
                    None => return,
                },
                Err(_) => return,
            };
            match written {
                Ok(()) => {
                    if attachments.is_empty() {
                        shared.emit_line("[图片] 没有可用图片，已仅发送文字 prompt");
                    } else {
                        shared.emit_line(&format!(
                            "[图片] 已随 prompt 发送 {} 张图片给 omp",
                            attachments.len()
                        ));
                    }
                }
                Err(err) => {
                    shared.finalize(
                        RunStatus::Failed,
                        Some(&format!("向 omp RPC 发送 prompt 失败：{err}")),
                    );
                    if let Ok(mut guard) = stdin.lock() {
                        guard.take();
                    }
                }
            }
        });
    }

    Ok(RunControl {
        shared,
        child: child_handle,
        stdin,
        cancelled,
    })
}
