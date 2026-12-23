//! In-app periodic issue polling: adaptive interval, conditional requests
//! (ETag / 304), incremental merge, failure backoff and auto-dispatch hook.

use std::time::{Duration, Instant};

use gpui::{AppContext, Context};

use super::persistence::append_poll_log;
use super::token;
use super::widgets::now_hms;
use super::{OopsHelper, PAGE_SIZE};
use crate::forge::{self, FetchResult, Issue, Platform};

/// Default poll cadence while the window is focused/active.
pub(super) const DEFAULT_POLL_INTERVAL_SECS: u64 = 60;
/// Minimum configurable poll interval.
pub(super) const POLL_INTERVAL_MIN_SECS: u64 = 10;
/// Maximum configurable poll interval.
pub(super) const POLL_INTERVAL_MAX_SECS: u64 = 3600;
/// Background/unfocused polls slow down by this factor.
const POLL_BACKGROUND_FACTOR: u64 = 5;
/// How often the background loop wakes up to check whether a poll is due and
/// refresh the live countdown.
const POLL_TICK_SECS: u64 = 1;
/// Upper bound for exponential failure backoff.
const POLL_BACKOFF_MAX_SECS: u64 = 900;
/// Overlap subtracted from the newest `updated_at` when building `since`,
/// so clock skew and same-second updates are not missed.
const POLL_SINCE_OVERLAP_SECS: i64 = 60;
/// Consecutive-failure count used after a rate-limit response (403/429).
const POLL_RATE_LIMIT_FAILURES: u32 = 5;

struct PollRequest {
    generation: u64,
    repo: String,
    state: String,
    since: Option<String>,
    etag: Option<String>,
    token: Option<String>,
    started_at: Instant,
    window_active: bool,
}

/// Clamp a configured interval into the supported range.
pub(super) fn clamp_poll_interval_secs(secs: u64) -> u64 {
    secs.clamp(POLL_INTERVAL_MIN_SECS, POLL_INTERVAL_MAX_SECS)
}

/// Parse the Settings → 定时拉取 interval input (whole seconds).
pub(super) fn parse_poll_interval_secs(text: &str) -> Result<u64, String> {
    let secs: u64 = text.trim().parse().map_err(|_| {
        format!(
            "拉取间隔需为 {}–{} 之间的整数（秒）",
            POLL_INTERVAL_MIN_SECS, POLL_INTERVAL_MAX_SECS
        )
    })?;
    if !(POLL_INTERVAL_MIN_SECS..=POLL_INTERVAL_MAX_SECS).contains(&secs) {
        return Err(format!(
            "拉取间隔需在 {}–{} 秒之间",
            POLL_INTERVAL_MIN_SECS, POLL_INTERVAL_MAX_SECS
        ));
    }
    Ok(secs)
}

/// Seconds until the next poll attempt, given window focus, consecutive
/// failures and the configured active interval. Active windows poll at the
/// configured cadence; background windows poll 5× slower and failures back
/// off exponentially up to `max(POLL_BACKOFF_MAX_SECS, base)`.
pub(super) fn poll_interval_secs(
    window_active: bool,
    failures: u32,
    interval_secs: u64,
) -> u64 {
    let interval = clamp_poll_interval_secs(interval_secs);
    let base = if window_active {
        interval
    } else {
        interval.saturating_mul(POLL_BACKGROUND_FACTOR)
    };
    if failures == 0 {
        return base;
    }
    let exponent = failures.min(4);
    let cap = POLL_BACKOFF_MAX_SECS.max(base);
    base.saturating_mul(1u64 << exponent).min(cap).max(base)
}

/// Whether a repository is due for polling given the time since its last
/// attempt, its consecutive failure count and the configured interval.
pub(super) fn poll_repo_due(
    since_last: Option<Duration>,
    window_active: bool,
    failures: u32,
    interval_secs: u64,
) -> bool {
    match since_last {
        None => true,
        Some(elapsed) => {
            elapsed >= Duration::from_secs(poll_interval_secs(window_active, failures, interval_secs))
        }
    }
}

/// Whole seconds remaining until the next poll, rounded up so a fresh
/// interval starts at its full length and reaches zero only once due.
pub(super) fn poll_remaining_secs(elapsed: Duration, interval_secs: u64) -> u64 {
    let remaining = Duration::from_secs(interval_secs).saturating_sub(elapsed);
    remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)
}

/// Live countdown label shown in the status bar and sidebar.
pub(super) fn format_poll_countdown(remaining_secs: u64, in_flight: bool) -> String {
    if in_flight {
        "正在拉取…".to_string()
    } else if remaining_secs == 0 {
        "即将拉取".to_string()
    } else {
        format!("{remaining_secs} 秒后")
    }
}

/// Rate-limit responses get the longest backoff immediately instead of
/// ramping up over several polls.
pub(super) fn is_rate_limit_error(message: &str) -> bool {
    message.contains("API 403")
        || message.contains("API 429")
        || message.contains("限流")
        || message.contains("rate limit")
        || message.contains("Too Many Requests")
}

/// `since` value for incremental polling: the newest `updated_at` seen in the
/// current list minus a small overlap, formatted as RFC 3339 UTC. `None` when
/// no valid timestamp exists (falls back to a full page-1 fetch).
pub(super) fn poll_since(issues: &[Issue]) -> Option<String> {
    let latest = issues
        .iter()
        .filter_map(|issue| chrono::DateTime::parse_from_rfc3339(issue.updated_at.trim()).ok())
        .max()?;
    let since = latest - chrono::Duration::seconds(POLL_SINCE_OVERLAP_SECS);
    Some(
        since
            .with_timezone(&chrono::Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    )
}

pub(super) fn issue_matches_state(issue: &Issue, state: &str) -> bool {
    match state {
        "open" => issue.state == "open",
        "closed" => issue.state == "closed",
        _ => true,
    }
}

/// Merge incrementally fetched issues into the current list: upsert by id,
/// drop items that no longer match the active state filter, and keep the
/// API's updated-descending order.
pub(super) fn merge_poll_issues(existing: &mut Vec<Issue>, incoming: Vec<Issue>, state: &str) {
    for issue in incoming {
        if let Some(slot) = existing.iter_mut().find(|item| item.id == issue.id) {
            *slot = issue;
        } else {
            existing.push(issue);
        }
    }
    existing.retain(|issue| issue_matches_state(issue, state));
    existing.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
}

impl OopsHelper {
    pub(super) fn start_poll_loop(&mut self, cx: &mut Context<Self>) {
        append_poll_log(&format!(
            "[LOOP START] auto_poll={} configured={}s background_factor={}x repos={} polling_repos={} log={}",
            if self.auto_poll { "on" } else { "off" },
            self.poll_interval_secs,
            POLL_BACKGROUND_FACTOR,
            self.repos.len(),
            self.polling_repo_count(),
            super::persistence::poll_log_path().display(),
        ));
        cx.spawn(async move |this, cx| {
            let mut last_tick = Instant::now();
            let mut ticks_since_heartbeat = 0u64;
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(POLL_TICK_SECS))
                    .await;
                let gap = last_tick.elapsed();
                last_tick = Instant::now();
                if gap > Duration::from_secs(POLL_TICK_SECS + 4) {
                    append_poll_log(&format!(
                        "[TICK GAP] gap={}ms expected={}ms (Windows sleep or timer stall)",
                        gap.as_millis(),
                        POLL_TICK_SECS * 1000,
                    ));
                }
                ticks_since_heartbeat += 1;
                let heartbeat = ticks_since_heartbeat >= 60;
                if heartbeat {
                    ticks_since_heartbeat = 0;
                }
                let request = match this.update(cx, |this, cx| {
                    if heartbeat && this.auto_poll {
                        this.log_poll_heartbeat();
                    }
                    let request = this.poll_due();
                    this.check_auto_release(cx);
                    if this.auto_poll {
                        cx.notify();
                    }
                    request
                }) {
                    Ok(request) => request,
                    Err(_) => break,
                };
                let Some(request) = request else {
                    continue;
                };
                let repo = request.repo.clone();
                let platform = Platform::from_repo(&repo);
                let state = request.state.clone();
                let since = request.since.clone();
                let etag = request.etag.clone();
                let token = request.token.clone();
                let (result, refreshed) = cx
                    .background_spawn(async move {
                        token::with_token_refresh(
                            platform,
                            token,
                            token::cli_token,
                            |token| {
                                forge::fetch_issues(
                                    &repo,
                                    &state,
                                    1,
                                    PAGE_SIZE,
                                    token,
                                    since.as_deref(),
                                    etag.as_deref(),
                                )
                            },
                            |err| err.as_str(),
                        )
                    })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        let token_refreshed = refreshed.is_some();
                        if let Some(token) = refreshed {
                            this.auto_tokens.insert(platform, token);
                        }
                        this.finish_poll(request, result, token_refreshed, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Whether scheduled polling is enabled for `repo` (defaults to true).
    pub(super) fn repo_polling_enabled(&self, repo: &str) -> bool {
        self.repo_polling.get(repo).copied().unwrap_or(true)
    }

    /// Number of configured repos currently included in scheduled polling.
    pub(super) fn polling_repo_count(&self) -> usize {
        self.repos
            .iter()
            .filter(|repo| self.repo_polling_enabled(repo))
            .count()
    }

    /// Toggle scheduled polling for a single repo and persist the change.
    pub(super) fn toggle_repo_polling(&mut self, repo: &str, cx: &mut Context<Self>) {
        if !self.repos.iter().any(|existing| existing == repo) {
            return;
        }
        let enabled = !self.repo_polling_enabled(repo);
        self.repo_polling.insert(repo.to_string(), enabled);
        append_poll_log(&format!(
            "[SETTING] repo_polling repo={repo} enabled={}",
            if enabled { "on" } else { "off" }
        ));
        if let Some(poll) = self.repo_polls.get_mut(repo) {
            poll.failures = 0;
            poll.error = None;
            poll.last_attempt = None;
            if !enabled {
                poll.generation = poll.generation.wrapping_add(1);
            }
        }
        self.save_config(cx);
        cx.notify();
    }

    fn log_poll_heartbeat(&self) {
        let next = self.poll_countdown().unwrap_or_else(|| "-".to_string());
        append_poll_log(&format!(
            "[HEARTBEAT] window={} auto_poll={} polling_repos={} loading={} loading_more={} in_flight={} next=\"{next}\"",
            if self.window_active { "active" } else { "background" },
            if self.auto_poll { "on" } else { "off" },
            self.polling_repo_count(),
            self.is_loading(),
            self.is_loading_more(),
            self.poll_in_flight_repo.as_deref().unwrap_or("-"),
        ));
    }

    /// Countdown to the next scheduled poll across monitored repos, or
    /// `None` when auto-poll is off or no repo is enabled for polling.
    pub(super) fn poll_countdown(&self) -> Option<String> {
        if !self.auto_poll {
            return None;
        }
        let mut remaining: Option<u64> = None;
        for repo in &self.repos {
            if !self.repo_polling_enabled(repo) {
                continue;
            }
            let poll = self.repo_polls.get(repo);
            let failures = poll.map_or(0, |poll| poll.failures);
            let interval = poll_interval_secs(self.window_active, failures, self.poll_interval_secs);
            let secs = poll
                .and_then(|poll| poll.last_attempt)
                .map(|last| poll_remaining_secs(last.elapsed(), interval))
                .unwrap_or(0);
            remaining = Some(remaining.map_or(secs, |current| current.min(secs)));
        }
        let in_flight = self
            .poll_in_flight_repo
            .as_deref()
            .is_some_and(|repo| self.repo_polling_enabled(repo));
        remaining.map(|remaining| format_poll_countdown(remaining, in_flight))
    }

    /// Latest polling error to surface in the status bar (configured repos in
    /// key order).
    pub(super) fn poll_error_summary(&self) -> Option<&str> {
        let mut repos: Vec<&String> = self
            .repos
            .iter()
            .filter(|repo| self.repo_polling_enabled(repo))
            .collect();
        repos.sort();
        repos
            .into_iter()
            .find_map(|repo| self.repo_polls.get(repo).and_then(|poll| poll.error.as_deref()))
    }

    fn poll_due(&mut self) -> Option<PollRequest> {
        if !self.auto_poll
            || self.shutting_down
            || self.is_loading()
            || self.is_loading_more()
            || self.poll_in_flight_repo.is_some()
        {
            return None;
        }
        let now = Instant::now();
        let mut selected: Option<(String, Option<Instant>)> = None;
        for repo in &self.repos {
            let Some(repo) = forge::normalize_repo(repo) else {
                continue;
            };
            if !self.repo_polling_enabled(&repo) {
                continue;
            }
            let poll = self.repo_polls.get(&repo);
            let failures = poll.map_or(0, |poll| poll.failures);
            let last = poll.and_then(|poll| poll.last_attempt);
            let since_last = last.map(|at| now.saturating_duration_since(at));
            if !poll_repo_due(
                since_last,
                self.window_active,
                failures,
                self.poll_interval_secs,
            ) {
                continue;
            }
            let replace = match &selected {
                None => true,
                Some((_, current)) => match (last, current) {
                    (None, Some(_)) => true,
                    (Some(_), None) | (None, None) => false,
                    (Some(a), Some(b)) => a < *b,
                },
            };
            if replace {
                selected = Some((repo, last));
            }
        }
        let (repo, _) = selected?;
        let state = self.state_filter.query().to_string();
        let since = poll_since(
            self.repo_polls
                .get(&repo)
                .map(|poll| poll.issues.as_slice())
                .unwrap_or(&[]),
        );
        let etag = self.poll_etags.get(&(repo.clone(), state.clone())).cloned();
        let token = self.current_token_for(&repo);
        let failures = self
            .repo_polls
            .get(&repo)
            .map_or(0, |poll| poll.failures);
        let effective_interval_secs =
            poll_interval_secs(self.window_active, failures, self.poll_interval_secs);
        append_poll_log(&format!(
            "[POLL START] repo={repo} state={state} window={} configured={}s effective={}s failures={failures} since={} etag={}",
            if self.window_active { "active" } else { "background" },
            self.poll_interval_secs,
            effective_interval_secs,
            if since.is_some() { "yes" } else { "no" },
            if etag.is_some() { "yes" } else { "no" },
        ));
        let poll = self.repo_polls.entry(repo.clone()).or_default();
        let generation = poll.generation;
        let started_at = Instant::now();
        poll.last_attempt = Some(started_at);
        self.poll_in_flight_repo = Some(repo.clone());
        Some(PollRequest {
            generation,
            repo,
            state,
            since,
            etag,
            token,
            started_at,
            window_active: self.window_active,
        })
    }

    fn finish_poll(
        &mut self,
        request: PollRequest,
        result: Result<FetchResult, String>,
        token_refreshed: bool,
        cx: &mut Context<Self>,
    ) {
        self.poll_in_flight_repo = None;
        let duration_ms = request.started_at.elapsed().as_millis();
        let window = if request.window_active {
            "active"
        } else {
            "background"
        };
        let current_generation = self
            .repo_polls
            .get(&request.repo)
            .map_or(0, |poll| poll.generation);
        let discard_reason = if request.generation != current_generation {
            Some("generation_changed")
        } else if !self.repos.contains(&request.repo) {
            Some("repo_removed")
        } else if !self.repo_polling_enabled(&request.repo) {
            Some("repo_polling_disabled")
        } else if request.state != self.state_filter.query() {
            Some("state_filter_changed")
        } else {
            None
        };
        if let Some(reason) = discard_reason {
            append_poll_log(&format!(
                "[POLL DISCARD] repo={} state={} window={window} reason={reason} duration_ms={duration_ms}",
                request.repo, request.state,
            ));
            return;
        }
        match result {
            Ok(data) => {
                if let Some(etag) = data.etag.clone() {
                    self.poll_etags
                        .insert((request.repo.clone(), request.state.clone()), etag);
                }
                let not_modified = data.not_modified;
                let incoming = data.issues.len();
                let has_more = data.has_more;
                if let Some(poll) = self.repo_polls.get_mut(&request.repo) {
                    poll.failures = 0;
                    poll.error = None;
                    if !not_modified {
                        if data.has_more {
                            // More than one page changed since the last poll:
                            // the response is the new page 1, so reset pagination.
                            poll.issues = data.issues;
                            poll.page = 1;
                            poll.has_more = true;
                        } else {
                            merge_poll_issues(&mut poll.issues, data.issues, &request.state);
                        }
                    }
                }
                self.last_loaded = Some(now_hms());
                if !not_modified {
                    self.merge_persisted_issues();
                    self.ensure_selection();
                    self.auto_dispatch_pending(cx);
                }
                let total = self
                    .repo_polls
                    .get(&request.repo)
                    .map_or(0, |poll| poll.issues.len());
                append_poll_log(&format!(
                    "[POLL OK] repo={} state={} window={window} status={} duration_ms={duration_ms} incoming={incoming} has_more={has_more} total={total} failures=0 token_refreshed={}",
                    request.repo,
                    request.state,
                    if not_modified { 304 } else { 200 },
                    if token_refreshed { "yes" } else { "no" },
                ));
                cx.notify();
            }
            Err(err) => {
                let message = format!("定时拉取失败（{}）：{err}", request.repo);
                if let Some(poll) = self.repo_polls.get_mut(&request.repo) {
                    poll.failures = poll.failures.saturating_add(1);
                    if is_rate_limit_error(&err) {
                        poll.failures = poll.failures.max(POLL_RATE_LIMIT_FAILURES);
                    }
                    poll.error = Some(message);
                }
                let failures = self
                    .repo_polls
                    .get(&request.repo)
                    .map_or(0, |poll| poll.failures);
                let next_interval =
                    poll_interval_secs(self.window_active, failures, self.poll_interval_secs);
                let safe_err = err.replace(['\r', '\n'], " ");
                append_poll_log(&format!(
                    "[POLL ERR] repo={} state={} window={window} duration_ms={duration_ms} failures={failures} next_interval={next_interval}s token_refreshed={} error=\"{safe_err}\"",
                    request.repo,
                    request.state,
                    if token_refreshed { "yes" } else { "no" },
                ));
                cx.notify();
            }
        }
    }

    pub(super) fn toggle_auto_poll(&mut self, cx: &mut Context<Self>) {
        self.auto_poll = !self.auto_poll;
        append_poll_log(&format!(
            "[SETTING] auto_poll={} configured={}s",
            if self.auto_poll { "on" } else { "off" },
            self.poll_interval_secs,
        ));
        for poll in self.repo_polls.values_mut() {
            poll.failures = 0;
            poll.error = None;
            if self.auto_poll {
                poll.last_attempt = None;
            } else {
                poll.generation = poll.generation.wrapping_add(1);
            }
        }
        self.save_config(cx);
        cx.notify();
    }

    /// Track window focus so polling can drop to the slower background cadence.
    pub fn set_window_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.window_active == active {
            return;
        }
        self.window_active = active;
        let mut stale_reset = 0u32;
        if active && self.auto_poll && !self.shutting_down {
            let interval = self.poll_interval_secs;
            for repo in self.repos.clone() {
                if !self.repo_polling_enabled(&repo) {
                    continue;
                }
                let Some(poll) = self.repo_polls.get_mut(&repo) else {
                    continue;
                };
                if poll.failures != 0 {
                    continue;
                }
                let stale = poll.last_attempt.map_or(true, |last| {
                    poll_repo_due(Some(last.elapsed()), true, 0, interval)
                });
                if stale {
                    poll.last_attempt = None;
                    stale_reset += 1;
                }
            }
        }
        append_poll_log(&format!(
            "[WINDOW] active={active} configured={}s active_interval={}s background_interval={}s stale_reset={stale_reset}",
            self.poll_interval_secs,
            poll_interval_secs(true, 0, self.poll_interval_secs),
            poll_interval_secs(false, 0, self.poll_interval_secs),
        ));
        cx.notify();
    }
}
