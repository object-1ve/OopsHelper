//! In-app periodic issue polling: adaptive interval, conditional requests
//! (ETag / 304), incremental merge, failure backoff and auto-dispatch hook.

use std::time::{Duration, Instant};

use gpui::{AppContext, Context};

use super::widgets::now_hms;
use super::{OopsHelper, PAGE_SIZE};
use crate::forge::{self, FetchResult, Issue};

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
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(POLL_TICK_SECS))
                    .await;
                let request = match this.update(cx, |this, cx| {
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
                let state = request.state.clone();
                let since = request.since.clone();
                let etag = request.etag.clone();
                let token = request.token.clone();
                let result = cx
                    .background_spawn(async move {
                        forge::fetch_issues(
                            &repo,
                            &state,
                            1,
                            PAGE_SIZE,
                            token.as_deref(),
                            since.as_deref(),
                            etag.as_deref(),
                        )
                    })
                    .await;
                if this
                    .update(cx, |this, cx| this.finish_poll(request, result, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Countdown to the next scheduled poll, or `None` when auto-poll is off.
    pub(super) fn poll_countdown(&self) -> Option<String> {
        if !self.auto_poll {
            return None;
        }
        let interval = poll_interval_secs(
            self.window_active,
            self.poll_failures,
            self.poll_interval_secs,
        );
        let remaining = self
            .poll_last_attempt
            .map(|last| poll_remaining_secs(last.elapsed(), interval))
            .unwrap_or(0);
        Some(format_poll_countdown(remaining, self.poll_in_flight))
    }

    fn poll_due(&mut self) -> Option<PollRequest> {
        if !self.auto_poll
            || self.shutting_down
            || self.loading
            || self.loading_more
            || self.poll_in_flight
        {
            return None;
        }
        let interval = poll_interval_secs(
            self.window_active,
            self.poll_failures,
            self.poll_interval_secs,
        );
        if let Some(last) = self.poll_last_attempt {
            if last.elapsed() < Duration::from_secs(interval) {
                return None;
            }
        }
        let repo = forge::normalize_repo(&self.repo)?;
        let state = self.state_filter.query().to_string();
        let since = poll_since(&self.issues);
        let etag = self
            .poll_etags
            .get(&(repo.clone(), state.clone()))
            .cloned();
        let token = self.current_token_for(&repo);
        self.poll_last_attempt = Some(Instant::now());
        self.poll_in_flight = true;
        Some(PollRequest {
            generation: self.poll_generation,
            repo,
            state,
            since,
            etag,
            token,
        })
    }

    fn finish_poll(
        &mut self,
        request: PollRequest,
        result: Result<FetchResult, String>,
        cx: &mut Context<Self>,
    ) {
        self.poll_in_flight = false;
        if request.generation != self.poll_generation
            || request.repo != self.repo
            || request.state.as_str() != self.state_filter.query()
        {
            return;
        }
        match result {
            Ok(data) => {
                self.poll_failures = 0;
                self.poll_error = None;
                self.error = None;
                if let Some(etag) = data.etag.clone() {
                    self.poll_etags
                        .insert((request.repo.clone(), request.state.clone()), etag);
                }
                if data.not_modified {
                    self.last_loaded = Some(now_hms());
                } else if data.has_more {
                    // More than one page changed since the last poll: the
                    // response is the new page 1, so reset pagination.
                    self.issues = data.issues;
                    self.page = 1;
                    self.has_more = true;
                    self.merge_persisted_issues();
                    if !self
                        .issues
                        .iter()
                        .any(|issue| Some(issue.id) == self.selected_id)
                    {
                        self.selected_id = self.issues.first().map(|issue| issue.id);
                    }
                    self.last_loaded = Some(now_hms());
                    self.auto_dispatch_pending(cx);
                } else {
                    merge_poll_issues(&mut self.issues, data.issues, &request.state);
                    self.merge_persisted_issues();
                    if !self
                        .issues
                        .iter()
                        .any(|issue| Some(issue.id) == self.selected_id)
                    {
                        self.selected_id = self.issues.first().map(|issue| issue.id);
                    }
                    self.last_loaded = Some(now_hms());
                    self.auto_dispatch_pending(cx);
                }
                cx.notify();
            }
            Err(err) => {
                self.poll_failures = self.poll_failures.saturating_add(1);
                if is_rate_limit_error(&err) {
                    self.poll_failures = self.poll_failures.max(POLL_RATE_LIMIT_FAILURES);
                }
                self.poll_error = Some(format!("定时拉取失败：{err}"));
                if self.issues.is_empty() {
                    self.error = Some(err);
                }
                cx.notify();
            }
        }
    }

    pub(super) fn toggle_auto_poll(&mut self, cx: &mut Context<Self>) {
        self.auto_poll = !self.auto_poll;
        self.poll_failures = 0;
        self.poll_error = None;
        if self.auto_poll {
            self.poll_last_attempt = None;
        } else {
            self.poll_generation = self.poll_generation.wrapping_add(1);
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
        if active && self.auto_poll && self.poll_failures == 0 && !self.shutting_down {
            let stale = self.poll_last_attempt.map_or(true, |last| {
                last.elapsed() >= Duration::from_secs(self.poll_interval_secs)
            });
            if stale {
                self.poll_last_attempt = None;
            }
        }
        cx.notify();
    }
}
