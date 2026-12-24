//! Config / runs persistence, local artifact paths and repo path validation.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use gpui::{Context, ScrollHandle};

use super::poll::issue_matches_state;
use super::{OopsHelper, PersistedRun, PersistedRuns, RunEntry, SavedConfig};
use crate::forge::{Issue, IssueNumber, Platform};
use crate::omp::RunStatus;

pub(super) fn config_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|dir| dir.join("OopsHelper").join("config.json"))
}

pub(super) fn runs_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|dir| dir.join("OopsHelper").join("runs.json"))
}

/// Persistent polling log: `%APPDATA%\OopsHelper\logs\poll.log`.
pub(super) fn poll_log_path() -> PathBuf {
    data_dir().join("logs").join("poll.log")
}

const POLL_LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Append one timestamped line to the polling log, rotating to `poll.log.1`
/// once the file exceeds 5 MiB. Best-effort: logging never breaks polling.
pub(super) fn append_poll_log(message: &str) {
    let path = poll_log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let rotate = std::fs::metadata(&path)
        .map(|meta| meta.len() >= POLL_LOG_MAX_BYTES)
        .unwrap_or(false);
    if rotate {
        let backup = path.with_file_name("poll.log.1");
        let _ = std::fs::remove_file(&backup);
        let _ = std::fs::rename(&path, &backup);
    }
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        use std::io::Write;
        let _ = writeln!(file, "{stamp} {message}");
    }
}

fn parse_hms(text: &str) -> Option<u64> {
    let mut parts = text.split(':');
    let hours: u64 = parts.next()?.parse().ok()?;
    let minutes: u64 = parts.next()?.parse().ok()?;
    let seconds: u64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || minutes >= 60 || seconds >= 60 {
        return None;
    }
    Some(hours * 3600 + minutes * 60 + seconds)
}

/// Best-effort duration for runs persisted before `elapsed_secs` existed:
/// single-segment runs (no resume marker) can use `finished_at - started_at`.
fn legacy_elapsed_secs(started_at: Option<&str>, finished_at: Option<&str>, output: &str) -> u64 {
    if output.contains("[继续]") {
        return 0;
    }
    let (Some(start), Some(end)) = (started_at.and_then(parse_hms), finished_at.and_then(parse_hms))
    else {
        return 0;
    };
    if end >= start {
        end - start
    } else {
        // The run crossed midnight.
        end + 86_400 - start
    }
}

pub(super) fn parse_persisted_runs(text: &str) -> Vec<(String, IssueNumber, RunEntry)> {
    let Ok(file) = serde_json::from_str::<PersistedRuns>(text) else {
        return Vec::new();
    };
    file.runs
        .into_iter()
        .map(|run| {
            // A run that was active when the app died is resumable on restart.
            let status = match run.status {
                RunStatus::Queued | RunStatus::Running => RunStatus::Paused,
                other => other,
            };
            let elapsed_secs = if run.elapsed_secs > 0 {
                run.elapsed_secs
            } else {
                legacy_elapsed_secs(
                    run.started_at.as_deref(),
                    run.finished_at.as_deref(),
                    &run.output,
                )
            };
            let entry = RunEntry {
                issue: run.issue,
                repo_dir: PathBuf::from(run.repo_dir),
                status,
                session_id: run.session_id,
                output: run.output,
                final_answer: run.final_answer,
                exit_code: run.exit_code,
                started_at: run.started_at,
                finished_at: run.finished_at,
                elapsed_secs,
                active_since: None,
                log_path: run.log_path.map(PathBuf::from),
                scroll: ScrollHandle::new(),
                expanded_session: HashSet::new(),
                control: None,
                publish_base: run.publish_base,
                publish_commit: run.publish_commit,
                publish_tag: run.publish_tag,
                comment_id: run.comment_id,
                comment_url: run.comment_url,
                commented_at: run.commented_at,
                closed_at: run.closed_at,
                publish_error: run.publish_error,
                publishing: false,
            };
            (run.repo, run.number, entry)
        })
        .collect()
}

pub(super) fn load_persisted_runs() -> Vec<(String, IssueNumber, RunEntry)> {
    let Some(path) = runs_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_persisted_runs(&text)
}

pub(super) fn load_config() -> SavedConfig {
    let Some(path) = config_path() else {
        return SavedConfig::default();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub(super) fn sanitize_key(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

pub(super) fn data_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|dir| dir.join("OopsHelper"))
        .unwrap_or_else(std::env::temp_dir)
}

/// Local cache directory for issue/reply images rendered in the detail view.
pub(super) fn image_cache_dir() -> PathBuf {
    data_dir().join("images")
}

pub(super) fn artifact_paths(repo: &str, number: &IssueNumber) -> (PathBuf, PathBuf) {
    let base = data_dir();
    let stem = format!("{}_issue-{number}", sanitize_key(repo));
    (
        base.join("prompts").join(format!("{stem}.md")),
        base.join("logs").join(format!("{stem}.log")),
    )
}

pub(super) fn validate_local_repo(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err("请填写本地仓库路径（Git 仓库根目录）".to_string());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_dir() {
        return Err(format!("本地仓库路径不存在：{trimmed}"));
    }
    if !path.join(".git").exists() {
        return Err(format!("该目录不是 Git 仓库（缺少 .git）：{trimmed}"));
    }
    Ok(path)
}

/// Resolve a local Git clone directory to its canonical platform repo key by
/// reading the configured Git remote (prefers `origin`).
pub(super) fn resolve_local_git_repo(raw: &str) -> Result<(String, PathBuf), String> {
    let path = validate_local_repo(raw)?;
    let remote = git_remote_url(&path)?;
    let repo = crate::forge::normalize_repo(&remote).ok_or_else(|| {
        format!("无法从远程仓库地址识别平台仓库：{remote}（仅支持 GitHub / GitLab / Gitee）")
    })?;
    Ok((repo, path))
}

fn git_remote_url(path: &Path) -> Result<String, String> {
    if let Ok(url) = run_git(path, &["remote", "get-url", "origin"]) {
        if !url.is_empty() {
            return Ok(url);
        }
    }
    let remotes = run_git(path, &["remote"])?;
    let Some(name) = remotes.lines().map(str::trim).find(|line| !line.is_empty()) else {
        return Err("本地仓库未配置远程仓库（git remote 为空）".to_string());
    };
    let url = run_git(path, &["remote", "get-url", name])?;
    if url.is_empty() {
        return Err(format!("无法读取远程仓库 {name} 的地址"));
    }
    Ok(url)
}

fn run_git(repo_dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo_dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command
        .output()
        .map_err(|err| format!("无法执行 git：{err}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("git {} 失败", args.join(" "))
        } else {
            format!("git {} 失败：{stderr}", args.join(" "))
        })
    }
}

/// Store a trimmed local clone path for `repo`, removing the entry when blank.
pub(super) fn set_repo_dir(repo_dirs: &mut HashMap<String, String>, repo: &str, raw: &str) {
    let dir = raw.trim();
    if dir.is_empty() {
        repo_dirs.remove(repo);
    } else {
        repo_dirs.insert(repo.to_string(), dir.to_string());
    }
}

impl OopsHelper {
    pub(super) fn save_config(&mut self, _cx: &mut Context<Self>) {
        let Some(path) = config_path() else {
            return;
        };
        let primary_repo = self.repos.first().cloned().unwrap_or_default();
        let local_repo_dir = self
            .repo_dirs
            .get(&primary_repo)
            .cloned()
            .unwrap_or_default();
        let config = SavedConfig {
            repo: Some(primary_repo),
            repos: Some(self.repos.clone()),
            state: Some(self.state_filter.query().to_string()),
            local_repo_dir: (!local_repo_dir.is_empty()).then_some(local_repo_dir),
            repo_dirs: Some(self.repo_dirs.clone()),
            repo_polling: Some(self.repo_polling.clone()),
            auto_dispatch: Some(self.auto_dispatch),
            auto_resume: Some(self.auto_resume),
            auto_poll: Some(self.auto_poll),
            poll_interval_secs: Some(self.poll_interval_secs),
            auto_release: Some(self.auto_release),
            auto_release_interval_secs: Some(self.auto_release_interval_secs),
            auto_release_min_commits: Some(self.auto_release_min_commits),
            auto_release_close: Some(self.auto_release_close),
            last_release_at: Some(self.last_release_at.clone()),
            token: self.saved_tokens.get(&Platform::GitHub).cloned(),
            gitlab_token: self.saved_tokens.get(&Platform::GitLab).cloned(),
            gitee_token: self.saved_tokens.get(&Platform::Gitee).cloned(),
            omp_program: (!self.omp_program_setting.is_empty())
                .then(|| self.omp_program_setting.clone()),
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&config) {
            let _ = std::fs::write(path, text);
        }
    }

    pub(super) fn persist_runs(&mut self, force: bool) {
        if !force {
            if let Some(last) = self.last_persist {
                if last.elapsed() < Duration::from_secs(1) {
                    return;
                }
            }
        }
        self.last_persist = Some(Instant::now());
        let Some(path) = runs_path() else {
            return;
        };
        let mut runs: Vec<PersistedRun> = self
            .runs
            .iter()
            .map(|((repo, number), entry)| PersistedRun {
                repo: repo.clone(),
                number: number.clone(),
                issue: entry.issue.clone(),
                repo_dir: entry.repo_dir.to_string_lossy().into_owned(),
                status: entry.status,
                session_id: entry.session_id.clone(),
                output: entry.output.clone(),
                final_answer: entry.final_answer.clone(),
                exit_code: entry.exit_code,
                started_at: entry.started_at.clone(),
                finished_at: entry.finished_at.clone(),
                elapsed_secs: entry.total_elapsed_secs(),
                log_path: entry
                    .log_path
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                publish_base: entry.publish_base.clone(),
                publish_commit: entry.publish_commit.clone(),
                publish_tag: entry.publish_tag.clone(),
                comment_id: entry.comment_id,
                comment_url: entry.comment_url.clone(),
                commented_at: entry.commented_at.clone(),
                closed_at: entry.closed_at.clone(),
                publish_error: entry.publish_error.clone(),
            })
            .collect();
        runs.sort_by(|a, b| (&a.repo, &a.number).cmp(&(&b.repo, &b.number)));
        let file = PersistedRuns { runs };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&file) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                if std::fs::rename(&tmp, &path).is_err() {
                    let _ = std::fs::remove_file(&path);
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        }
    }

    /// Keep issues with active/paused runs visible in their repo's cache even
    /// when a fetch no longer returns them, as long as they still match the
    /// active state filter (closed runs do not resurface under Open).
    pub(super) fn merge_persisted_issues(&mut self) {
        let state = self.state_filter.query();
        let additions: Vec<(String, Issue)> = self
            .runs
            .iter()
            .filter(|((repo, _), entry)| {
                self.repos.contains(repo)
                    && issue_matches_state(&entry.issue, state)
                    && matches!(
                        entry.status,
                        RunStatus::Paused
                            | RunStatus::Stopped
                            | RunStatus::Queued
                            | RunStatus::Running
                    )
            })
            .map(|((repo, _), entry)| (repo.clone(), entry.issue.clone()))
            .collect();
        for (repo, issue) in additions {
            let poll = self.repo_polls.entry(repo).or_default();
            if !poll
                .issues
                .iter()
                .any(|existing| existing.number == issue.number)
            {
                poll.issues.push(issue);
            }
        }
    }
}
