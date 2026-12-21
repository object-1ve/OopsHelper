//! In-app periodic issue polling: adaptive interval, conditional requests
//! (ETag / 304), incremental merge, failure backoff and auto-dispatch hook.

use std::time::{Duration, Instant};

use gpui::{AppContext, Context};

use super::widgets::now_hms;
use super::{OopsHelper, PAGE_SIZE};
use crate::forge::{self, FetchResult, Issue};

/// Poll cadence while the window is focused/active.
pub(super) const POLL_ACTIVE_SECS: u64 = 60;
/// Poll cadence while the window is unfocused, minimized or hidden.
pub(super) const POLL_BACKGROUND_SECS: u64 = 300;
/// How often the background loop wakes up to check whether a poll is due.
const POLL_TICK_SECS: u64 = 5;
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

/// Seconds until the next poll attempt, given window focus and consecutive
/// failures. Active windows poll faster; background windows and failures
/// back off exponentially up to [`POLL_BACKOFF_MAX_SECS`].
pub(super) fn poll_interval_secs(window_active: bool, failures: u32) -> u64 {
    let base = if window_active {
        POLL_ACTIVE_SECS
    } else {
        POLL_BACKGROUND_SECS
    };
    if failures == 0 {
        return base;
    }
    let exponent = failures.min(4);
    base.saturating_mul(1u64 << exponent)
        .min(POLL_BACKOFF_MAX_SECS)
        .max(base)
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
                let request = match this.update(cx, |this, _| this.poll_due()) {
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

    fn poll_due(&mut self) -> Option<PollRequest> {
        if !self.auto_poll
            || self.shutting_down
            || self.loading
            || self.loading_more
            || self.poll_in_flight
        {
            return None;
        }
        let interval = poll_interval_secs(self.window_active, self.poll_failures);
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
                self.apply_rate(&data);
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
            let stale = self
                .poll_last_attempt
                .map_or(true, |last| last.elapsed() >= Duration::from_secs(POLL_ACTIVE_SECS));
            if stale {
                self.poll_last_attempt = None;
            }
        }
        cx.notify();
    }
}
