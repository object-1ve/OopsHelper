//! Auto-release: automatically publish completed issue fixes when the
//! configured interval or pending-commit threshold is met.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gpui::Context;

use super::token;
use super::OopsHelper;
use crate::forge::Platform;

/// Default interval between automatic releases (1 hour).
pub(super) const DEFAULT_AUTO_RELEASE_INTERVAL_SECS: u64 = 3600;
/// Minimum configurable non-zero interval (0 disables the time condition).
pub(super) const AUTO_RELEASE_INTERVAL_MIN_SECS: u64 = 60;
/// Maximum configurable interval (30 days).
pub(super) const AUTO_RELEASE_INTERVAL_MAX_SECS: u64 = 30 * 24 * 60 * 60;
/// Default minimum pending commits for the count condition.
pub(super) const DEFAULT_AUTO_RELEASE_MIN_COMMITS: u64 = 1;
/// Upper bound for the pending-commit threshold (0 disables it).
pub(super) const AUTO_RELEASE_COMMITS_MAX: u64 = 1000;
/// Cooldown after a failed automatic publish before retrying.
pub(super) const AUTO_RELEASE_RETRY_SECS: u64 = 300;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ReleaseTrigger {
    Interval,
    Commits,
}

pub(super) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Clamp a saved interval; 0 keeps the time condition disabled.
pub(super) fn normalize_release_interval_secs(secs: u64) -> u64 {
    if secs == 0 {
        0
    } else {
        secs.clamp(
            AUTO_RELEASE_INTERVAL_MIN_SECS,
            AUTO_RELEASE_INTERVAL_MAX_SECS,
        )
    }
}

/// Clamp a saved pending-commit threshold.
pub(super) fn normalize_release_min_commits(commits: u64) -> u64 {
    commits.min(AUTO_RELEASE_COMMITS_MAX)
}

/// Parse the Settings → 自动发版 interval input. 0 disables the time condition.
pub(super) fn parse_release_interval_secs(text: &str) -> Result<u64, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("请填写发版间隔秒数（0 表示不按时间触发）".to_string());
    }
    let secs: u64 = trimmed
        .parse()
        .map_err(|_| "发版间隔必须是非负整数秒".to_string())?;
    if secs == 0 {
        return Ok(0);
    }
    if !(AUTO_RELEASE_INTERVAL_MIN_SECS..=AUTO_RELEASE_INTERVAL_MAX_SECS).contains(&secs) {
        return Err(format!(
            "发版间隔需为 0 或 {}–{} 秒",
            AUTO_RELEASE_INTERVAL_MIN_SECS, AUTO_RELEASE_INTERVAL_MAX_SECS
        ));
    }
    Ok(secs)
}

/// Parse the Settings → 自动发版 pending-commit threshold input. 0 disables
/// the commit-count condition.
pub(super) fn parse_release_min_commits(text: &str) -> Result<u64, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("请填写待发布 commit 数（0 表示不按数量触发）".to_string());
    }
    let commits: u64 = trimmed
        .parse()
        .map_err(|_| "待发布 commit 数必须是非负整数".to_string())?;
    if commits > AUTO_RELEASE_COMMITS_MAX {
        return Err(format!(
            "待发布 commit 数需为 0 或 1–{}",
            AUTO_RELEASE_COMMITS_MAX
        ));
    }
    Ok(commits)
}

/// Whether auto-release should run now. Any enabled condition triggers:
/// pending commits reaching the threshold, or the configured interval since
/// the last release having elapsed (a repo with no release history is due).
pub(super) fn release_trigger(
    enabled: bool,
    pending_commits: usize,
    last_release_at: Option<u64>,
    now_secs: u64,
    interval_secs: u64,
    min_commits: u64,
) -> Option<ReleaseTrigger> {
    if !enabled || pending_commits == 0 {
        return None;
    }
    if min_commits > 0 && pending_commits as u64 >= min_commits {
        return Some(ReleaseTrigger::Commits);
    }
    if interval_secs > 0 {
        let due = match last_release_at {
            Some(last) => now_secs.saturating_sub(last) >= interval_secs,
            None => true,
        };
        if due {
            return Some(ReleaseTrigger::Interval);
        }
    }
    None
}

/// Seconds remaining until the interval condition is satisfied, or `None`
/// when the time condition is disabled.
pub(super) fn release_interval_remaining_secs(
    last_release_at: Option<u64>,
    now_secs: u64,
    interval_secs: u64,
) -> Option<u64> {
    if interval_secs == 0 {
        return None;
    }
    Some(match last_release_at {
        Some(last) => interval_secs.saturating_sub(now_secs.saturating_sub(last)),
        None => 0,
    })
}

/// Human-readable local time for a persisted release timestamp.
pub(super) fn format_release_time(timestamp: Option<u64>) -> String {
    match timestamp {
        Some(ts) => chrono::DateTime::from_timestamp(ts as i64, 0)
            .map(|dt| {
                dt.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|| format!("时间戳 {ts}")),
        None => "尚未发布".to_string(),
    }
}

impl OopsHelper {
    pub(super) fn toggle_auto_release(&mut self, cx: &mut Context<Self>) {
        self.auto_release = !self.auto_release;
        self.auto_release_error = None;
        self.auto_release_last_attempt = None;
        self.save_config(cx);
        cx.notify();
    }

    pub(super) fn toggle_auto_release_close(&mut self, cx: &mut Context<Self>) {
        self.auto_release_close = !self.auto_release_close;
        self.save_config(cx);
        cx.notify();
    }

    /// Called from the one-second background tick. Starts an automatic batch
    /// publish for the first repo whose trigger condition is met.
    pub(super) fn check_auto_release(&mut self, cx: &mut Context<Self>) {
        if !self.auto_release || self.shutting_down || self.auto_release_in_flight {
            return;
        }
        if self.publish_confirm.is_some() {
            return;
        }
        if let Some(last) = self.auto_release_last_attempt {
            if last.elapsed().as_secs() < AUTO_RELEASE_RETRY_SECS {
                return;
            }
        }
        let mut any_publishable = false;
        let mut token_error: Option<String> = None;
        for repo in self.repos.clone() {
            let numbers = self.publishable_numbers_for_repo(&repo);
            if numbers.is_empty() {
                continue;
            }
            any_publishable = true;
            // Another publish of this repo is already in flight.
            if self
                .runs
                .iter()
                .any(|((run_repo, _), entry)| run_repo == &repo && entry.publishing)
            {
                continue;
            }
            let Some(_trigger) = release_trigger(
                self.auto_release,
                numbers.len(),
                self.last_release_at.get(&repo).copied(),
                now_unix_secs(),
                self.auto_release_interval_secs,
                self.auto_release_min_commits,
            ) else {
                continue;
            };
            if self
                .resolve_run_repo_dir(&(repo.clone(), numbers[0].clone()))
                .is_err()
            {
                self.auto_release_error =
                    Some(format!("{repo}：未配置有效的本地仓库路径"));
                self.auto_release_last_attempt = Some(Instant::now());
                continue;
            }
            let platform = Platform::from_repo(&repo);
            if self.current_token_for(&repo).is_none() && !token::supports_cli(platform) {
                token_error = Some(token::token_required_message(platform, "自动发版"));
                continue;
            }
            self.auto_release_error = None;
            self.auto_release_in_flight = true;
            self.auto_release_last_attempt = Some(Instant::now());
            let close = self.auto_release_close;
            if !self.start_publish_batch(repo, numbers, close, true, cx) {
                self.auto_release_in_flight = false;
            }
            return;
        }
        if !any_publishable {
            self.auto_release_error = None;
            return;
        }
        if let Some(message) = token_error {
            if self.auto_release_error.as_deref() != Some(message.as_str()) {
                self.auto_release_error = Some(message);
                cx.notify();
            }
        }
    }
}
