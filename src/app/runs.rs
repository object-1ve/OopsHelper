//! omp run queue: dispatch, auto-dispatch/resume, polling, stop, pause and
//! graceful shutdown.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{AppContext, Context, Window};

use super::persistence::{append_poll_log, artifact_paths, validate_local_repo};
use super::poll::merge_poll_issues;
use super::token;
use super::{OopsHelper, RepoPathAction, RunEntry, StateFilter};
use crate::forge::{self, Issue, IssueNumber, Platform};
use crate::omp::{self, RunControl, RunStatus};

/// Page size used when re-fetching open issues before the next auto-dispatch.
const OPEN_REFRESH_PAGE_SIZE: u32 = 100;
/// Safety cap for the open-issue refresh (10 × 100 issues).
const OPEN_REFRESH_MAX_PAGES: u32 = 10;

/// Runs that keep a persisted omp session and can be continued in place.
pub(super) fn is_resumable(status: RunStatus) -> bool {
    matches!(status, RunStatus::Paused | RunStatus::Stopped)
}

/// Insert a queued key so pending runs of the same repository stay ordered by
/// issue number ascending (smaller IDs are fixed first).
pub(super) fn enqueue_ordered(
    queue: &mut std::collections::VecDeque<(String, IssueNumber)>,
    key: (String, IssueNumber),
) {
    let position = queue
        .iter()
        .position(|queued| queued.0 == key.0 && queued.1 > key.1)
        .unwrap_or(queue.len());
    queue.insert(position, key);
}

/// Open issues without an existing run, ordered by issue number ascending.
pub(super) fn pending_open_issues(
    issues: &[Issue],
    has_run: impl Fn(&IssueNumber) -> bool,
) -> Vec<Issue> {
    let mut candidates: Vec<Issue> = issues
        .iter()
        .filter(|issue| issue.state == "open" && !has_run(&issue.number))
        .cloned()
        .collect();
    candidates.sort_by(|a, b| a.number.cmp(&b.number));
    candidates
}

/// Drop queued runs whose issue is no longer open using fresh provider data.
/// When `complete` is true, `fresh` is the complete open-issue list for `repo`,
/// so queued issues missing from it are also treated as closed. Open queued
/// entries are refreshed to the latest issue snapshot. Returns the number of
/// removed queued runs.
pub(super) fn prune_queued_runs(
    runs: &mut HashMap<(String, IssueNumber), RunEntry>,
    queue: &mut VecDeque<(String, IssueNumber)>,
    repo: &str,
    fresh: &[Issue],
    complete: bool,
) -> usize {
    let fresh_by_number: HashMap<&IssueNumber, &Issue> =
        fresh.iter().map(|issue| (&issue.number, issue)).collect();
    let mut removed: Vec<(String, IssueNumber)> = Vec::new();
    for ((run_repo, number), entry) in runs.iter_mut() {
        if run_repo != repo || entry.status != RunStatus::Queued {
            continue;
        }
        match fresh_by_number.get(number) {
            Some(issue) if issue.state == "open" => {
                entry.issue = (*issue).clone();
            }
            Some(_) => removed.push((run_repo.clone(), number.clone())),
            None if complete => removed.push((run_repo.clone(), number.clone())),
            None => {}
        }
    }
    for key in &removed {
        runs.remove(key);
    }
    if !removed.is_empty() {
        queue.retain(|queued| !removed.contains(queued));
    }
    removed.len()
}

/// Refresh run issue snapshots from fresh provider data. When `complete_open`
/// is true, open runs missing from `fresh` are marked closed so stale
/// paused/stopped runs stop resurfacing under the Open filter.
pub(super) fn sync_run_issue_states(
    runs: &mut HashMap<(String, IssueNumber), RunEntry>,
    repo: &str,
    fresh: &[Issue],
    complete_open: bool,
) -> bool {
    let fresh_by_number: HashMap<&IssueNumber, &Issue> =
        fresh.iter().map(|issue| (&issue.number, issue)).collect();
    let mut changed = false;
    for ((run_repo, number), entry) in runs.iter_mut() {
        if run_repo != repo {
            continue;
        }
        if let Some(issue) = fresh_by_number.get(number) {
            if entry.issue.state != issue.state || entry.issue.updated_at != issue.updated_at {
                entry.issue = (*issue).clone();
                changed = true;
            }
        } else if complete_open && entry.issue.state == "open" {
            entry.issue.state = "closed".to_string();
            changed = true;
        }
    }
    changed
}

/// Fetch every open issue for `repo` (up to the safety cap). Returns the open
/// issues and whether the list is complete.
fn fetch_open_issues_all(repo: &str, token: Option<&str>) -> Result<(Vec<Issue>, bool), String> {
    let mut issues = Vec::new();
    let mut seen = HashSet::new();
    for page in 1..=OPEN_REFRESH_MAX_PAGES {
        let data = forge::fetch_issues(
            repo,
            "open",
            page,
            OPEN_REFRESH_PAGE_SIZE,
            token,
            None,
            None,
        )?;
        for issue in data.issues {
            if issue.state == "open" && seen.insert(issue.number.clone()) {
                issues.push(issue);
            }
        }
        if !data.has_more {
            return Ok((issues, true));
        }
    }
    Ok((issues, false))
}

impl OopsHelper {
    /// Called from `on_window_should_close` / titlebar close. Returns true when
    /// the window may close right away; otherwise starts pausing active omp
    /// sessions and returns false until shutdown finishes.
    pub fn request_should_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.allow_close {
            return true;
        }
        if self.shutting_down {
            return false;
        }
        self.save_config(cx);
        let has_active = self
            .runs
            .values()
            .any(|entry| entry.status.is_active())
            || !self.queue.is_empty();
        if !has_active {
            self.allow_close = true;
            self.persist_runs(true);
            return true;
        }
        self.begin_shutdown(cx);
        false
    }

    pub(super) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.request_should_close(cx) {
            window.remove_window();
        }
    }

    pub(super) fn toggle_auto_dispatch(&mut self, cx: &mut Context<Self>) {
        self.auto_dispatch = !self.auto_dispatch;
        if self.auto_dispatch {
            self.auto_dispatch_pending(cx);
        } else {
            self.dispatch_error = None;
        }
        self.save_config(cx);
        cx.notify();
    }

    pub(super) fn toggle_auto_resume(&mut self, cx: &mut Context<Self>) {
        self.auto_resume = !self.auto_resume;
        if self.auto_resume {
            self.queue_paused_runs(cx);
        }
        self.save_config(cx);
        cx.notify();
    }

    /// Queue every paused run for automatic continuation (config: auto_resume).
    pub(super) fn queue_paused_runs(&mut self, cx: &mut Context<Self>) {
        if self.shutting_down {
            return;
        }
        let mut keys: Vec<(String, IssueNumber)> = self
            .runs
            .iter()
            .filter(|(_, entry)| entry.status == RunStatus::Paused)
            .map(|(key, _)| key.clone())
            .collect();
        keys.sort();
        let mut added = 0usize;
        for key in keys {
            let Some(entry) = self.runs.get_mut(&key) else {
                continue;
            };
            if entry.status != RunStatus::Paused {
                continue;
            }
            if !entry.repo_dir.is_dir() || !entry.repo_dir.join(".git").exists() {
                continue;
            }
            entry.status = RunStatus::Queued;
            entry.finished_at = None;
            entry.exit_code = None;
            if !entry.output.is_empty() {
                entry.output.push('\n');
            }
            entry.output.push_str("[继续] 自动继续已暂停的 omp 会话");
            enqueue_ordered(&mut self.queue, key);
            added += 1;
        }
        if added > 0 {
            self.dispatch_error = None;
            self.persist_runs(true);
            self.pump_queue(cx);
        }
    }

    pub(super) fn resume_issue(&mut self, key: (String, IssueNumber), cx: &mut Context<Self>) {
        let Some(entry) = self.runs.get(&key) else {
            return;
        };
        if !is_resumable(entry.status) {
            return;
        }
        if self.resolve_run_repo_dir(&key).is_err() {
            self.dispatch_error = None;
            self.open_repo_path_prompt(
                &key.0,
                RepoPathAction::Resume { key: key.clone() },
                cx,
            );
            return;
        }
        let Some(entry) = self.runs.get_mut(&key) else {
            return;
        };
        if !is_resumable(entry.status) {
            return;
        }
        entry.status = RunStatus::Queued;
        entry.finished_at = None;
        entry.exit_code = None;
        if !entry.output.is_empty() {
            entry.output.push('\n');
        }
        entry.output.push_str("[继续] 手动继续 omp 会话");
        self.queue.push_back(key);
        self.dispatch_error = None;
        self.persist_runs(true);
        self.pump_queue(cx);
        cx.notify();
    }

    /// Enqueue every loaded open issue that has no run yet across all
    /// configured repositories (auto-dispatch mode).
    pub(super) fn auto_dispatch_pending(&mut self, cx: &mut Context<Self>) {
        if !self.auto_dispatch || self.shutting_down {
            return;
        }
        let mut targets: Vec<(String, Vec<Issue>, Result<PathBuf, String>)> = Vec::new();
        for repo in self.repos.clone() {
            let Some(poll) = self.repo_polls.get(&repo) else {
                continue;
            };
            if poll.issues.is_empty() {
                continue;
            }
            let dir = match self.repo_dirs.get(&repo).map(String::as_str) {
                Some(raw) if !raw.trim().is_empty() => validate_local_repo(raw),
                _ => Err("请先在设置中填写该仓库的本地仓库路径（Git 仓库根目录）".to_string()),
            };
            targets.push((repo, poll.issues.clone(), dir));
        }
        let mut added = 0usize;
        let mut dispatch_error = None;
        let mut missing_repo: Option<String> = None;
        for (repo, issues, dir) in targets {
            let candidates = pending_open_issues(&issues, |number| {
                self.runs.contains_key(&(repo.clone(), number.clone()))
            });
            let repo_dir = match dir {
                Ok(dir) => dir,
                Err(message) => {
                    if !candidates.is_empty() {
                        dispatch_error = Some(format!("自动派发已暂停（{repo}）：{message}"));
                        if missing_repo.is_none() {
                            missing_repo = Some(repo);
                        }
                    }
                    continue;
                }
            };
            for issue in candidates {
                let key = (repo.clone(), issue.number.clone());
                if self.runs.contains_key(&key) {
                    continue;
                }
                self.runs
                    .insert(key.clone(), RunEntry::queued(issue, repo_dir.clone()));
                enqueue_ordered(&mut self.queue, key);
                added += 1;
            }
        }
        if added > 0 {
            self.dispatch_error = None;
            self.persist_runs(true);
            self.pump_queue(cx);
        }
        if let Some(error) = dispatch_error {
            self.dispatch_error = Some(error);
            if let Some(repo) = missing_repo {
                if self.repo_path_prompt.is_none() {
                    self.open_repo_path_prompt(&repo, RepoPathAction::AutoDispatch, cx);
                    return;
                }
            }
            cx.notify();
        }
    }

    /// Re-fetch open issues for every configured repo, drop queued issues that
    /// were closed in the meantime, then dispatch the next queued run. With
    /// auto-dispatch on, newly opened issues are queued as well.
    fn dispatch_next_after_refresh(&mut self, cx: &mut Context<Self>) {
        if self.shutting_down
            || self.repos.is_empty()
            || (!self.auto_dispatch && self.queue.is_empty())
        {
            self.pump_queue(cx);
            return;
        }
        if self.dispatch_refresh_in_flight {
            return;
        }
        self.dispatch_refresh_in_flight = true;
        let targets: Vec<(String, Platform, Option<String>)> = self
            .repos
            .iter()
            .map(|repo| {
                (
                    repo.clone(),
                    Platform::from_repo(repo),
                    self.current_token_for(repo),
                )
            })
            .collect();
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    targets
                        .into_iter()
                        .map(|(repo, platform, token)| {
                            let (result, refreshed) = token::with_token_refresh(
                                platform,
                                token,
                                token::cli_token,
                                |token| fetch_open_issues_all(&repo, token),
                                |err| err.as_str(),
                            );
                            (repo, platform, result, refreshed)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                for (repo, platform, result, refreshed) in results {
                    if let Some(token) = refreshed {
                        this.auto_tokens.insert(platform, token);
                    }
                    match result {
                        Ok((issues, complete)) => {
                            let open = issues.len();
                            let pruned = this.apply_dispatch_open_issues(&repo, issues, complete);
                            append_poll_log(&format!(
                                "[DISPATCH REFRESH] repo={repo} open={open} complete={complete} pruned={pruned}"
                            ));
                        }
                        Err(err) => {
                            let safe_err = err.replace(['\r', '\n'], " ");
                            append_poll_log(&format!(
                                "[DISPATCH REFRESH ERR] repo={repo} error=\"{safe_err}\""
                            ));
                        }
                    }
                }
                this.dispatch_refresh_in_flight = false;
                if this.shutting_down {
                    cx.notify();
                    return;
                }
                this.merge_persisted_issues();
                this.ensure_selection();
                this.ensure_selected_detail(cx);
                if this.auto_dispatch {
                    this.auto_dispatch_pending(cx);
                }
                this.persist_runs(true);
                this.pump_queue(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Apply freshly fetched open issues for one repo to the queue and cache.
    /// Returns the number of queued runs removed because their issue is closed.
    fn apply_dispatch_open_issues(&mut self, repo: &str, issues: Vec<Issue>, complete: bool) -> usize {
        sync_run_issue_states(&mut self.runs, repo, &issues, complete);
        let removed = prune_queued_runs(&mut self.runs, &mut self.queue, repo, &issues, complete);
        match self.state_filter {
            StateFilter::Open => {
                if complete {
                    let poll = self.repo_polls.entry(repo.to_string()).or_default();
                    poll.issues = issues;
                    poll.page = 1;
                    poll.has_more = false;
                    poll.loading = false;
                    poll.loading_more = false;
                    poll.generation = poll.generation.wrapping_add(1);
                    poll.last_attempt = Some(Instant::now());
                    self.poll_etags
                        .remove(&(repo.to_string(), "open".to_string()));
                } else if let Some(poll) = self.repo_polls.get_mut(repo) {
                    merge_poll_issues(&mut poll.issues, issues, "open");
                }
            }
            StateFilter::All => {
                if complete {
                    let open_numbers: HashSet<IssueNumber> =
                        issues.iter().map(|issue| issue.number.clone()).collect();
                    let poll = self.repo_polls.entry(repo.to_string()).or_default();
                    for existing in &mut poll.issues {
                        if existing.state == "open" && !open_numbers.contains(&existing.number) {
                            existing.state = "closed".to_string();
                        }
                    }
                    poll.loading = false;
                    poll.loading_more = false;
                    poll.generation = poll.generation.wrapping_add(1);
                    poll.last_attempt = Some(Instant::now());
                    self.poll_etags.remove(&(repo.to_string(), "all".to_string()));
                }
                if let Some(poll) = self.repo_polls.get_mut(repo) {
                    merge_poll_issues(&mut poll.issues, issues, "all");
                }
            }
            StateFilter::Closed => {}
        }
        removed
    }

    pub(super) fn dispatch_issue(&mut self, key: (String, IssueNumber), cx: &mut Context<Self>) {
        let (repo, number) = key.clone();
        let issue = self
            .repo_polls
            .get(&repo)
            .and_then(|poll| poll.issues.iter().find(|issue| issue.number == number))
            .cloned()
            .or_else(|| self.runs.get(&key).map(|entry| entry.issue.clone()));
        let Some(issue) = issue else {
            return;
        };
        match self.runs.get(&key).map(|entry| entry.status) {
            Some(status) if is_resumable(status) => {
                self.resume_issue(key, cx);
                return;
            }
            Some(status) if status.is_active() => return,
            _ => {}
        }
        let repo_dir = match self.repo_dir_for(&repo) {
            Ok(dir) => dir,
            Err(_) => {
                self.dispatch_error = None;
                self.open_repo_path_prompt(
                    &repo,
                    RepoPathAction::Dispatch { key: key.clone() },
                    cx,
                );
                return;
            }
        };
        self.dispatch_error = None;
        self.runs.insert(key.clone(), RunEntry::queued(issue, repo_dir));
        self.queue.push_back(key);
        self.save_config(cx);
        self.persist_runs(true);
        self.pump_queue(cx);
        cx.notify();
    }

    fn pump_queue(&mut self, cx: &mut Context<Self>) {
        if self.active_run.is_some() || self.shutting_down || self.dispatch_refresh_in_flight {
            return;
        }
        let program = self.omp_program.clone();
        while let Some(key) = self.queue.pop_front() {
            let platform = Platform::from_repo(&key.0);
            let token = self.token_for_platform(platform).or_else(|| {
                let token = token::cli_token(platform)?;
                self.auto_tokens.insert(platform, token.clone());
                Some(token)
            });
            let prepared = {
                let Some(entry) = self.runs.get_mut(&key) else {
                    continue;
                };
                if entry.status != RunStatus::Queued {
                    continue;
                }
                let (repo, number) = (key.0.clone(), key.1.clone());
                let issue = entry.issue.clone();
                let repo_dir = entry.repo_dir.clone();
                let resume = entry.started_at.is_some();
                let session_id = entry
                    .session_id
                    .get_or_insert_with(omp::new_session_id)
                    .clone();
                let (prompt_path, log_path) = artifact_paths(&repo, &number);
                let prompt = if resume {
                    omp::build_resume_prompt(&repo, &issue)
                } else {
                    omp::build_prompt(&repo, &issue)
                };

                if let Some(parent) = prompt_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Some(parent) = log_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(err) = std::fs::write(&prompt_path, &prompt) {
                    entry.status = RunStatus::Failed;
                    entry.output = format!("写入提示词文件失败：{err}");
                    entry.finished_at = Some(omp::hms_now());
                    entry.finish_timing();
                    continue;
                }

                let prior_output = resume.then(|| entry.output.clone());
                let image_urls = if resume {
                    Vec::new()
                } else {
                    omp::extract_image_urls(issue.body.as_deref().unwrap_or(""))
                };
                match omp::spawn_run(
                    &program,
                    &repo_dir,
                    &session_id,
                    &prompt,
                    Some(&log_path),
                    resume,
                    prior_output.as_deref(),
                    image_urls,
                    platform,
                    token.clone(),
                ) {
                    Ok(control) => {
                        entry.status = RunStatus::Running;
                        if !resume {
                            entry.started_at = Some(omp::hms_now());
                        }
                        entry.start_timing();
                        entry.exit_code = None;
                        entry.log_path = Some(log_path);
                        entry.control = Some(control.clone());
                        Some(control)
                    }
                    Err(err) => {
                        entry.status = RunStatus::Failed;
                        entry.output = err;
                        entry.finished_at = Some(omp::hms_now());
                        entry.control = None;
                        entry.finish_timing();
                        None
                    }
                }
            };

            if let Some(control) = prepared {
                self.active_run = Some(key.clone());
                self.spawn_poll_task(key, control, cx);
                self.persist_runs(true);
                cx.notify();
                return;
            }
        }
        self.persist_runs(false);
    }

    fn spawn_poll_task(
        &mut self,
        key: (String, IssueNumber),
        control: RunControl,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let snapshot = control.snapshot();
                let finished = !snapshot.status.is_active();
                let updated = this.update(cx, |this, cx| {
                    let shutting_down = this.shutting_down;
                    let mut changed = false;
                    if let Some(entry) = this.runs.get_mut(&key) {
                        let previous_status = entry.status;
                        let mut next_status = snapshot.status;
                        if shutting_down
                            && snapshot.status == RunStatus::Stopped
                            && previous_status == RunStatus::Running
                        {
                            next_status = RunStatus::Paused;
                        }
                        if entry.status != next_status {
                            entry.status = next_status;
                            changed = true;
                        }
                        if entry.output != snapshot.output {
                            let follow = entry.status == RunStatus::Running
                                && entry.scroll.max_offset().y - (-entry.scroll.offset().y)
                                    <= gpui::px(24.);
                            entry.output = snapshot.output.clone();
                            if follow && next_status == RunStatus::Running {
                                entry.scroll.scroll_to_bottom();
                            }
                            changed = true;
                        }
                        if !snapshot.final_answer.is_empty()
                            && entry.final_answer != snapshot.final_answer
                        {
                            entry.final_answer = snapshot.final_answer.clone();
                            changed = true;
                        }
                        if entry.exit_code != snapshot.exit_code {
                            entry.exit_code = snapshot.exit_code;
                            changed = true;
                        }
                        if let Some(finished_at) = snapshot.finished_at.clone() {
                            if entry.finished_at.as_deref() != Some(finished_at.as_str()) {
                                entry.finished_at = Some(finished_at);
                                changed = true;
                            }
                        }
                        if entry.status != RunStatus::Running && entry.active_since.is_some() {
                            entry.finish_timing();
                            changed = true;
                        }
                    }
                    if finished {
                        this.active_run = None;
                        if shutting_down {
                            this.persist_runs(true);
                        } else {
                            this.persist_runs(true);
                            this.dispatch_next_after_refresh(cx);
                        }
                    } else if changed {
                        this.persist_runs(false);
                    } else if this
                        .runs
                        .get(&key)
                        .is_some_and(|entry| entry.status == RunStatus::Running)
                    {
                        // Keep the persisted elapsed duration fresh during long silent tool calls.
                        this.persist_runs(false);
                    }
                    cx.notify();
                });
                if updated.is_err() || finished {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn stop_run(&mut self, key: (String, IssueNumber), cx: &mut Context<Self>) {
        let Some(status) = self.runs.get(&key).map(|entry| entry.status) else {
            return;
        };
        match status {
            RunStatus::Queued => {
                if let Some(entry) = self.runs.get_mut(&key) {
                    entry.status = RunStatus::Stopped;
                    entry.finished_at = Some(omp::hms_now());
                }
                self.queue.retain(|queued| queued != &key);
                self.persist_runs(true);
                cx.notify();
            }
            RunStatus::Running => {
                if let Some(control) = self.runs.get(&key).and_then(|entry| entry.control.clone()) {
                    control.cancel();
                }
                self.persist_runs(true);
                cx.notify();
            }
            _ => {}
        }
    }

    /// Pause every active omp RPC session (abort + keep session on disk) before
    /// the window closes. Queued runs become paused immediately; running runs
    /// turn paused once omp acknowledges the abort and exits.
    pub(super) fn begin_shutdown(&mut self, cx: &mut Context<Self>) {
        if self.allow_close {
            return;
        }
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;

        let queued_keys: Vec<(String, IssueNumber)> = self.queue.drain(..).collect();
        for key in queued_keys {
            if let Some(entry) = self.runs.get_mut(&key) {
                if entry.status == RunStatus::Queued {
                    entry.status = RunStatus::Paused;
                    entry.finished_at = Some(omp::hms_now());
                }
            }
        }

        let mut any_active = false;
        for entry in self.runs.values_mut() {
            match entry.status {
                RunStatus::Running => {
                    any_active = true;
                    if let Some(control) = entry.control.clone() {
                        control.pause();
                    }
                }
                RunStatus::Queued => {
                    entry.status = RunStatus::Paused;
                    entry.finished_at = Some(omp::hms_now());
                    any_active = true;
                }
                _ => {}
            }
        }
        self.persist_runs(true);
        cx.notify();

        if !any_active {
            self.allow_close = true;
            self.persist_runs(true);
            return;
        }

        cx.spawn(async move |this, cx| {
            let started = Instant::now();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let result = this.update(cx, |this, _| {
                    let active = this.runs.values().any(|entry| entry.status.is_active());
                    if !active || started.elapsed() >= Duration::from_millis(3200) {
                        for entry in this.runs.values_mut() {
                            if entry.status.is_active() {
                                if let Some(control) = entry.control.clone() {
                                    control.cancel();
                                }
                                entry.status = RunStatus::Paused;
                                entry.finish_timing();
                                if entry.finished_at.is_none() {
                                    entry.finished_at = Some(omp::hms_now());
                                }
                            }
                        }
                        this.active_run = None;
                        this.queue.clear();
                        this.allow_close = true;
                        this.persist_runs(true);
                        return Some(this.window_handle);
                    }
                    None
                });
                match result {
                    Ok(Some(handle)) => {
                        if let Some(handle) = handle {
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                        }
                        break;
                    }
                    Ok(None) => continue,
                    Err(_) => break,
                }
            }
        })
        .detach();
    }
}
