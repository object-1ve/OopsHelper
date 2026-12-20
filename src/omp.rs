//! Dispatch GitHub issues to the local `omp` CLI in headless print mode.
//!
//! Each run gets a prompt file, a log file, bounded in-memory output and a
//! `RunControl` handle used by the UI to inspect progress or cancel the child.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::github::Issue;

/// Cap for the in-memory log tail shown in the UI (bytes, trimmed at char boundaries).
const MAX_OUTPUT_BYTES: usize = 32_768;
/// Cap for the issue body embedded into the prompt (characters).
const MAX_BODY_CHARS: usize = 60_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunStatus {
    Queued,
    Running,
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
    pub exit_code: Option<i32>,
    pub finished_at: Option<String>,
}

/// Shared handle to a spawned omp process and its live state.
#[derive(Clone)]
pub struct RunControl {
    state: Arc<Mutex<RunSnapshot>>,
    child: Arc<Mutex<Option<Child>>>,
    cancelled: Arc<AtomicBool>,
}

impl RunControl {
    pub fn snapshot(&self) -> RunSnapshot {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let mut guard = self
            .child
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(child) = guard.as_mut() {
            let _ = child.kill();
        }
    }
}

pub fn hms_now() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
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

/// Build the prompt handed to omp: create a local branch, fix the issue,
/// verify and summarize; never push.
pub fn build_prompt(repo: &str, issue: &Issue) -> String {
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
    let raw_body = issue.body.as_deref().unwrap_or("").trim();
    let body = if raw_body.is_empty() {
        "（无正文）".to_string()
    } else {
        truncate_chars(raw_body, MAX_BODY_CHARS)
    };

    format!(
        "你正在本地仓库中修复一个 GitHub issue：{repo}#{number} — {title}\n\n\
Issue 链接：{url}\n作者：@{author}\n标签：{labels}\n\n\
## 任务要求\n\
1. 先运行 `git status` 确认工作区和当前分支状态；基于当前 HEAD 创建并切换到分支 `oopshelper/issue-{number}`（若该分支已存在则直接切换）。\n\
2. 阅读并理解 issue 描述，定位相关代码，做出最小且正确的修复。\n\
3. 运行仓库中相关的测试或检查命令验证修改。\n\
4. 不要执行 `git push`，不要向远端推送分支或创建 PR。\n\
5. 完成后用简洁中文总结：问题原因、修改的文件、验证结果。\n\n\
## Issue 正文\n{body}\n",
        repo = repo,
        number = issue.number,
        title = issue.title,
        url = issue.html_url,
        labels = labels,
        body = body,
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
                // CSI: parameter bytes then a final byte in @..~
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                // OSC: skip until BEL or ST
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

fn append_bounded(output: &mut String, line: &str) {
    if !output.is_empty() {
        output.push('\n');
    }
    output.push_str(line);
    if output.len() > MAX_OUTPUT_BYTES {
        let mut start = output.len() - MAX_OUTPUT_BYTES;
        while start < output.len() && !output.is_char_boundary(start) {
            start += 1;
        }
        output.drain(..start);
    }
}

fn spawn_reader<R: Read + Send + 'static>(
    reader: R,
    state: Arc<Mutex<RunSnapshot>>,
    log: Option<Arc<Mutex<File>>>,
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
                    let cleaned = strip_ansi(&raw);
                    let line = cleaned.trim_end_matches(['\r', '\n']);
                    if let Some(file) = &log {
                        if let Ok(mut file) = file.lock() {
                            let _ = writeln!(file, "{line}");
                        }
                    }
                    let mut snapshot = state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    append_bounded(&mut snapshot.output, line);
                }
            }
        }
    });
}

/// Spawn `omp -p --auto-approve --cwd <repo_dir> @<prompt_path>` and start
/// reader/waiter threads. Returns immediately with the control handle.
pub fn spawn_run(
    program: &str,
    repo_dir: &Path,
    prompt_path: &Path,
    log_path: Option<&Path>,
) -> Result<RunControl, String> {
    let prompt_arg = format!("@{}", prompt_path.to_string_lossy());
    let mut command = Command::new(program);
    command
        .arg("-p")
        .arg("--auto-approve")
        .arg("--cwd")
        .arg(repo_dir)
        .arg(&prompt_arg)
        .current_dir(repo_dir)
        .stdin(Stdio::null())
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

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let state = Arc::new(Mutex::new(RunSnapshot {
        status: RunStatus::Running,
        output: String::new(),
        exit_code: None,
        finished_at: None,
    }));
    let child_handle = Arc::new(Mutex::new(Some(child)));
    let cancelled = Arc::new(AtomicBool::new(false));

    let log_file = log_path.and_then(|path| {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .ok()
            .map(|file| Arc::new(Mutex::new(file)))
    });

    if let Some(stdout) = stdout {
        spawn_reader(stdout, state.clone(), log_file.clone());
    }
    if let Some(stderr) = stderr {
        spawn_reader(stderr, state.clone(), log_file.clone());
    }

    {
        let state = state.clone();
        let child_handle = child_handle.clone();
        let cancelled = cancelled.clone();
        thread::spawn(move || {
            loop {
                if cancelled.load(Ordering::SeqCst) {
                    let mut guard = child_handle
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Some(child) = guard.as_mut() {
                        let _ = child.kill();
                    }
                }

                let exited = {
                    let mut guard = child_handle
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match guard.as_mut() {
                        Some(child) => match child.try_wait() {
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
                    // Give the pipe readers a moment to flush the final lines.
                    thread::sleep(Duration::from_millis(120));
                    let was_cancelled = cancelled.load(Ordering::SeqCst);
                    let mut snapshot = state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    snapshot.exit_code = exit_code;
                    snapshot.status = if was_cancelled {
                        RunStatus::Stopped
                    } else if exit_code == Some(0) {
                        RunStatus::Done
                    } else {
                        RunStatus::Failed
                    };
                    snapshot.finished_at = Some(hms_now());
                    break;
                }

                thread::sleep(Duration::from_millis(80));
            }
        });
    }

    Ok(RunControl {
        state,
        child: child_handle,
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

}
