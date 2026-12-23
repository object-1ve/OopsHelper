//! Publish actions: merge one or more issue branches, create a single tag per
//! release, push, reply to every issue and optionally close them. All GitHub
//! writes and git pushes happen only after an explicit user confirmation.

use std::collections::HashMap;

use gpui::{Context, Div, FontWeight, MouseButton, div, prelude::*, px, rgb, rgba};

use super::token;
use super::widgets::now_hms;
use super::{OopsHelper, PublishAction, PublishConfirm, RepoPathAction, RunEntry};
use crate::forge::{self, CommentInfo, IssueNumber, Platform};
use crate::omp::RunStatus;
use crate::publish::{self, PublishBatchRequest, PublishItem};
use crate::theme;

/// UI-side progress for a single run entry (shared base/tag + per-issue results).
#[derive(Default)]
struct EntryProgress {
    base_branch: Option<String>,
    commit_hash: Option<String>,
    tag: Option<String>,
    comment: Option<CommentInfo>,
    closed: bool,
}

impl OopsHelper {
    /// A run that can be included in a publish (done, idle, not yet replied).
    pub(super) fn run_publishable(entry: &RunEntry) -> bool {
        entry.status == RunStatus::Done && !entry.publishing && entry.comment_url.is_none()
    }

    fn publish_token_missing(&mut self, keys: &[(String, IssueNumber)]) {
        for key in keys {
            let platform = Platform::from_repo(&key.0);
            let message = token::token_required_message(platform, "操作");
            if let Some(entry) = self.runs.get_mut(key) {
                entry.publish_error = Some(message);
            }
        }
    }

    /// True when a token is already available or can be retrieved from the
    /// platform CLI (e.g. `gh auth token`) inside the background task.
    fn has_token_or_cli(&self, repo: &str) -> bool {
        self.current_token_for(repo).is_some()
            || token::supports_cli(Platform::from_repo(repo))
    }

    pub(super) fn begin_publish(
        &mut self,
        key: (String, IssueNumber),
        close: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.runs.get(&key) else {
            return;
        };
        if !Self::run_publishable(entry) {
            return;
        }
        if self.resolve_run_repo_dir(&key).is_err() {
            self.open_repo_path_prompt(
                &key.0,
                RepoPathAction::Publish {
                    key: key.clone(),
                    close,
                },
                cx,
            );
            return;
        }
        if !self.has_token_or_cli(&key.0) {
            self.publish_token_missing(&[key]);
            cx.notify();
            return;
        }
        self.publish_confirm = Some(PublishConfirm {
            keys: vec![key],
            action: PublishAction::Publish { close },
            batch: false,
        });
        cx.notify();
    }

    pub(super) fn begin_close_issue(
        &mut self,
        key: (String, IssueNumber),
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.runs.get(&key) else {
            return;
        };
        if entry.publishing || entry.closed_at.is_some() {
            return;
        }
        if !self.has_token_or_cli(&key.0) {
            self.publish_token_missing(&[key]);
            cx.notify();
            return;
        }
        self.publish_confirm = Some(PublishConfirm {
            keys: vec![key],
            action: PublishAction::CloseOnly,
            batch: false,
        });
        cx.notify();
    }

    /// Batch selection: tick / untick an issue in the unified sidebar list.
    pub(super) fn toggle_batch_select(
        &mut self,
        key: (String, IssueNumber),
        cx: &mut Context<Self>,
    ) {
        if !self.batch_selected.insert(key.clone()) {
            self.batch_selected.remove(&key);
        }
        cx.notify();
    }

    pub(super) fn select_all_publishable(&mut self, cx: &mut Context<Self>) {
        for key in self.publishable_keys() {
            self.batch_selected.insert(key);
        }
        cx.notify();
    }

    pub(super) fn clear_batch_selection(&mut self, cx: &mut Context<Self>) {
        self.batch_selected.clear();
        cx.notify();
    }

    /// Publishable (done, unpublished) runs of one repo, sorted.
    pub(super) fn publishable_numbers_for_repo(&self, repo: &str) -> Vec<IssueNumber> {
        let mut numbers: Vec<IssueNumber> = self
            .runs
            .iter()
            .filter(|((run_repo, _), entry)| run_repo == repo && Self::run_publishable(entry))
            .map(|((_, number), _)| number.clone())
            .collect();
        numbers.sort();
        numbers
    }

    /// Publishable runs across all configured repos, sorted by repo then number.
    pub(super) fn publishable_keys(&self) -> Vec<(String, IssueNumber)> {
        let mut keys: Vec<(String, IssueNumber)> = self
            .runs
            .iter()
            .filter(|((repo, _), entry)| self.repos.contains(repo) && Self::run_publishable(entry))
            .map(|(key, _)| key.clone())
            .collect();
        keys.sort();
        keys
    }

    /// Selected issues across repos that can be published now.
    pub(super) fn batch_publishable_keys(&self) -> Vec<(String, IssueNumber)> {
        let mut keys: Vec<(String, IssueNumber)> = self
            .batch_selected
            .iter()
            .filter(|key| self.runs.get(*key).is_some_and(Self::run_publishable))
            .cloned()
            .collect();
        keys.sort();
        keys
    }

    pub(super) fn issue_is_open(&self, repo: &str, number: &IssueNumber) -> bool {
        if let Some(poll) = self.repo_polls.get(repo) {
            if let Some(issue) = poll.issues.iter().find(|issue| &issue.number == number) {
                return issue.state == "open";
            }
        }
        self.runs
            .get(&(repo.to_string(), number.clone()))
            .is_some_and(|entry| entry.issue.state == "open")
    }

    /// Selected open issues across repos that can be closed now.
    pub(super) fn batch_closable_keys(&self) -> Vec<(String, IssueNumber)> {
        let mut keys: Vec<(String, IssueNumber)> = self
            .batch_selected
            .iter()
            .filter(|key| {
                self.runs
                    .get(*key)
                    .is_some_and(|entry| !entry.publishing && entry.closed_at.is_none())
                    && self.issue_is_open(&key.0, &key.1)
            })
            .cloned()
            .collect();
        keys.sort();
        keys
    }

    fn split_keys_by_token(
        &mut self,
        keys: Vec<(String, IssueNumber)>,
    ) -> Vec<(String, IssueNumber)> {
        let mut allowed = Vec::new();
        let mut missing = Vec::new();
        for key in keys {
            if self.has_token_or_cli(&key.0) {
                allowed.push(key);
            } else {
                missing.push(key);
            }
        }
        if !missing.is_empty() {
            self.publish_token_missing(&missing);
        }
        allowed
    }

    pub(super) fn begin_batch_publish(&mut self, close: bool, cx: &mut Context<Self>) {
        let keys = self.batch_publishable_keys();
        if keys.is_empty() {
            return;
        }
        for key in &keys {
            if self.resolve_run_repo_dir(key).is_err() {
                self.open_repo_path_prompt(&key.0, RepoPathAction::BatchPublish { close }, cx);
                return;
            }
        }
        let keys = self.split_keys_by_token(keys);
        if keys.is_empty() {
            cx.notify();
            return;
        }
        self.publish_confirm = Some(PublishConfirm {
            keys,
            action: PublishAction::Publish { close },
            batch: true,
        });
        cx.notify();
    }

    pub(super) fn begin_batch_close(&mut self, cx: &mut Context<Self>) {
        let keys = self.batch_closable_keys();
        if keys.is_empty() {
            return;
        }
        let keys = self.split_keys_by_token(keys);
        if keys.is_empty() {
            cx.notify();
            return;
        }
        self.publish_confirm = Some(PublishConfirm {
            keys,
            action: PublishAction::CloseOnly,
            batch: true,
        });
        cx.notify();
    }

    pub(super) fn cancel_publish_confirm(&mut self, cx: &mut Context<Self>) {
        self.publish_confirm = None;
        cx.notify();
    }

    /// Modal confirmation for batch publish / batch close (single-issue
    /// confirms render inline in the run card instead).
    pub(super) fn render_batch_confirm(&self, cx: &mut Context<Self>) -> Div {
        let Some(confirm) = self
            .publish_confirm
            .as_ref()
            .filter(|confirm| confirm.batch)
        else {
            return div();
        };
        let keys = confirm.keys.clone();
        let action = confirm.action;

        let (title, description, confirm_label, confirm_bg, confirm_hover) = match action {
            PublishAction::Publish { close } => (
                if close {
                    "确认批量发布并关闭"
                } else {
                    "确认批量发布"
                },
                format!(
                    "将按仓库依次把 {} 个修复分支合并到各自主分支，推送并分别创建一个 v* 标签（每个仓库触发一次打包 Action），然后回复每个 issue（附带各自 commit hash 与标签）{}。",
                    keys.len(),
                    if close { "，并关闭这些 issue" } else { "" }
                ),
                if close { "确认发布并关闭" } else { "确认发布" },
                theme::ACCENT_FILL,
                theme::ACCENT_FILL_HOVER,
            ),
            PublishAction::CloseOnly => (
                "确认批量关闭 Issue",
                format!(
                    "将关闭以下 {} 个 issue（state_reason: completed）。",
                    keys.len()
                ),
                "确认关闭",
                theme::CLOSED,
                theme::CLOSED,
            ),
        };

        let mut items = div().flex().flex_col().gap(px(4.));
        for (repo, number) in &keys {
            let title_text = self
                .runs
                .get(&(repo.clone(), number.clone()))
                .map(|entry| entry.issue.title.clone())
                .or_else(|| {
                    self.repo_polls
                        .get(repo)
                        .and_then(|poll| {
                            poll.issues
                                .iter()
                                .find(|issue| &issue.number == number)
                        })
                        .map(|issue| issue.title.clone())
                })
                .unwrap_or_default();
            items = items.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .text_color(rgb(theme::TEXT))
                    .child(
                        div()
                            .flex_none()
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!("{repo} #{number}")),
                    )
                    .child(div().min_w(px(0.)).truncate().child(title_text)),
            );
        }

        div()
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000059))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.cancel_publish_confirm(cx)),
            )
            .child(
                div()
                    .w(px(480.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .p(px(18.))
                    .rounded(px(10.))
                    .bg(rgb(theme::POPUP))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_BRIGHT))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(19.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(description),
                    )
                    .child(items)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("cancel-batch-confirm")
                                    .px(px(12.))
                                    .py(px(6.))
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(rgb(theme::BORDER))
                                    .bg(rgb(theme::CARD))
                                    .text_size(px(12.))
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(theme::HOVER)))
                                    .child("取消")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_publish_confirm(cx)
                                    })),
                            )
                            .child(
                                div()
                                    .id("confirm-batch-button")
                                    .px(px(12.))
                                    .py(px(6.))
                                    .rounded(px(6.))
                                    .bg(rgb(confirm_bg))
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::ON_ACCENT))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(confirm_hover)))
                                    .child(confirm_label)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.confirm_publish(cx)
                                    })),
                            ),
                    ),
            )
    }

    fn apply_publish_progress(&mut self, key: &(String, IssueNumber), progress: EntryProgress) {
        let mut closed = false;
        let comments_changed = progress.comment.is_some();
        if let Some(entry) = self.runs.get_mut(key) {
            if let Some(base) = progress.base_branch {
                entry.publish_base = Some(base);
            }
            if let Some(commit) = progress.commit_hash {
                entry.publish_commit = Some(commit);
            }
            if let Some(tag) = progress.tag {
                entry.publish_tag = Some(tag);
            }
            if let Some(comment) = progress.comment {
                entry.comment_id = Some(comment.id);
                entry.comment_url = Some(comment.html_url);
                if entry.commented_at.is_none() {
                    entry.commented_at = Some(now_hms());
                }
            }
            if progress.closed {
                entry.closed_at = Some(now_hms());
                entry.issue.state = "closed".to_string();
                closed = true;
            }
        }
        if closed {
            if let Some(poll) = self.repo_polls.get_mut(&key.0) {
                if let Some(issue) = poll.issues.iter_mut().find(|issue| issue.number == key.1) {
                    issue.state = "closed".to_string();
                }
            }
        }
        if comments_changed || closed {
            self.issue_details.remove(key);
        }
    }

    /// Start a batch publish for `numbers` in `repo`. Used by both the manual
    /// confirmation modal and the automatic release scheduler.
    pub(super) fn start_publish_batch(
        &mut self,
        repo: String,
        numbers: Vec<IssueNumber>,
        close: bool,
        auto_release: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let platform = Platform::from_repo(&repo);
        let token = self.current_token_for(&repo);
        if token.is_none() && !token::supports_cli(platform) {
            let keys: Vec<(String, IssueNumber)> = numbers
                .iter()
                .map(|number| (repo.clone(), number.clone()))
                .collect();
            self.publish_token_missing(&keys);
            if auto_release {
                self.auto_release_in_flight = false;
                self.auto_release_last_attempt = Some(std::time::Instant::now());
                self.auto_release_error =
                    Some(token::token_required_message(platform, "自动发版"));
            }
            cx.notify();
            return false;
        };

        // Owned snapshot of every publishable item in this batch.
        let mut batch_items: Vec<(IssueNumber, String, Option<u64>)> = Vec::new();
        for number in &numbers {
            let key = (repo.clone(), number.clone());
            let Some(entry) = self.runs.get(&key) else {
                continue;
            };
            if !Self::run_publishable(entry) {
                continue;
            }
            batch_items.push((number.clone(), entry.final_answer.clone(), entry.comment_id));
        }
        let Some(first_number) = batch_items.first().map(|(number, _, _)| number.clone()) else {
            if auto_release {
                self.auto_release_in_flight = false;
            }
            return false;
        };
        let repo_dir = match self.resolve_run_repo_dir(&(repo.clone(), first_number)) {
            Ok(dir) => dir,
            Err(message) => {
                for (number, _, _) in &batch_items {
                    if let Some(entry) = self.runs.get_mut(&(repo.clone(), number.clone())) {
                        entry.publish_error = Some(message.clone());
                    }
                }
                if auto_release {
                    self.auto_release_in_flight = false;
                    self.auto_release_last_attempt = Some(std::time::Instant::now());
                    self.auto_release_error = Some(message);
                }
                cx.notify();
                return false;
            }
        };
        for (number, _, _) in &batch_items {
            if let Some(entry) = self.runs.get_mut(&(repo.clone(), number.clone())) {
                entry.repo_dir = repo_dir.clone();
                entry.publishing = true;
                entry.publish_error = None;
            }
        }
        self.persist_runs(true);
        cx.notify();
        let repo_bg = repo.clone();
        let batch_numbers: Vec<IssueNumber> = batch_items
            .iter()
            .map(|(number, _, _)| number.clone())
            .collect();
        cx.spawn(async move |this, cx| {
            let (result, refreshed) = cx
                .background_spawn(async move {
                    token::with_token_refresh(
                        platform,
                        token,
                        token::cli_token,
                        |token| {
                            let Some(token) = token else {
                                return Err(publish::PublishBatchError {
                                    progress: Default::default(),
                                    message: token::missing_token_message(platform),
                                });
                            };
                            let items: Vec<PublishItem<'_>> = batch_items
                                .iter()
                                .map(|(number, answer, existing)| PublishItem {
                                    number: number.clone(),
                                    final_answer: answer,
                                    existing_comment_id: *existing,
                                })
                                .collect();
                            publish::publish_batch(&PublishBatchRequest {
                                repo: &repo_bg,
                                repo_dir: &repo_dir,
                                items,
                                token,
                                close_issues: close,
                            })
                        },
                        |err| err.message.as_str(),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(token) = refreshed {
                    this.auto_tokens.insert(platform, token);
                }
                let released_tag = match &result {
                    Ok(outcome) => Some(outcome.tag.clone()),
                    Err(err) => err.progress.tag.clone(),
                };
                match result {
                    Ok(outcome) => {
                        for item in &outcome.items {
                            let key = (repo.clone(), item.number.clone());
                            this.apply_publish_progress(
                                &key,
                                EntryProgress {
                                    base_branch: Some(outcome.base_branch.clone()),
                                    commit_hash: Some(item.commit_hash.clone()),
                                    tag: Some(outcome.tag.clone()),
                                    comment: Some(item.comment.clone()),
                                    closed: item.closed,
                                },
                            );
                            if let Some(entry) = this.runs.get_mut(&key) {
                                entry.publish_error = None;
                            }
                            this.batch_selected
                                .remove(&(repo.clone(), item.number.clone()));
                        }
                        for number in &batch_numbers {
                            if let Some(entry) =
                                this.runs.get_mut(&(repo.clone(), number.clone()))
                            {
                                entry.publishing = false;
                            }
                        }
                        if auto_release {
                            this.auto_release_in_flight = false;
                            this.auto_release_last_attempt = None;
                            this.auto_release_error = None;
                        }
                    }
                    Err(err) => {
                        let base = err.progress.base_branch.clone();
                        let tag = err.progress.tag.clone();
                        for item in &err.progress.items {
                            let key = (repo.clone(), item.number.clone());
                            this.apply_publish_progress(
                                &key,
                                EntryProgress {
                                    base_branch: base.clone(),
                                    commit_hash: item.commit_hash.clone(),
                                    tag: tag.clone(),
                                    comment: item.comment.clone(),
                                    closed: item.closed,
                                },
                            );
                        }
                        // Mark every unfinished item (comment missing, or close
                        // missing when requested) with the failure message.
                        for number in &batch_numbers {
                            let key = (repo.clone(), number.clone());
                            let unfinished = this.runs.get(&key).is_some_and(|entry| {
                                entry.comment_url.is_none()
                                    || (close && entry.closed_at.is_none())
                            });
                            if let Some(entry) = this.runs.get_mut(&key) {
                                entry.publishing = false;
                                if unfinished {
                                    entry.publish_error = Some(err.message.clone());
                                }
                            }
                        }
                        if auto_release {
                            this.auto_release_in_flight = false;
                            this.auto_release_last_attempt = Some(std::time::Instant::now());
                            this.auto_release_error = Some(err.message.clone());
                        }
                    }
                }
                this.ensure_selected_detail(cx);
                // A pushed tag counts as the last release even if commenting or
                // closing an issue failed afterwards.
                if released_tag.is_some() {
                    this.last_release_at
                        .insert(repo.clone(), super::release::now_unix_secs());
                    this.save_config(cx);
                }
                this.persist_runs(true);
                cx.notify();
            });
        })
        .detach();
        true
    }

    /// Execute the confirmed publish / close action (single or batch).
    pub(super) fn confirm_publish(&mut self, cx: &mut Context<Self>) {
        let Some(confirm) = self.publish_confirm.take() else {
            return;
        };

        match confirm.action {
            PublishAction::CloseOnly => {
                let mut targets = Vec::new();
                let mut missing = Vec::new();
                for key in confirm.keys {
                    let eligible = self
                        .runs
                        .get(&key)
                        .is_some_and(|entry| !entry.publishing && entry.closed_at.is_none());
                    if !eligible {
                        continue;
                    }
                    if self.has_token_or_cli(&key.0) {
                        targets.push(key);
                    } else {
                        missing.push(key);
                    }
                }
                if !missing.is_empty() {
                    self.publish_token_missing(&missing);
                }
                if targets.is_empty() {
                    cx.notify();
                    return;
                }
                for key in &targets {
                    if let Some(entry) = self.runs.get_mut(key) {
                        entry.publishing = true;
                        entry.publish_error = None;
                    }
                }
                self.persist_runs(true);
                cx.notify();
                let mut tokens: HashMap<Platform, Option<String>> = HashMap::new();
                for platform in Platform::ALL {
                    tokens.insert(platform, self.token_for_platform(platform));
                }
                cx.spawn(async move |this, cx| {
                    let (results, refreshed) = cx
                        .background_spawn(async move {
                            let mut tokens = tokens;
                            let mut refreshed_by_platform: HashMap<Platform, String> =
                                HashMap::new();
                            let mut results = Vec::new();
                            for key in &targets {
                                let (repo, number) = (key.0.clone(), key.1.clone());
                                let platform = Platform::from_repo(&repo);
                                let token = tokens.get(&platform).cloned().flatten();
                                let (result, fresh) = token::with_token_refresh(
                                    platform,
                                    token.clone(),
                                    token::cli_token,
                                    |token| match token {
                                        Some(token) => {
                                            forge::close_issue(&repo, &number, token)
                                        }
                                        None => Err(token::missing_token_message(platform)),
                                    },
                                    |err| err.as_str(),
                                );
                                if let Some(fresh) = fresh {
                                    tokens.insert(platform, Some(fresh.clone()));
                                    refreshed_by_platform.insert(platform, fresh);
                                }
                                results.push((key.clone(), result));
                            }
                            (results, refreshed_by_platform)
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        for (platform, token) in refreshed {
                            this.auto_tokens.insert(platform, token);
                        }
                        for (key, result) in results {
                            if let Some(entry) = this.runs.get_mut(&key) {
                                entry.publishing = false;
                            }
                            match result {
                                Ok(()) => {
                                    this.apply_publish_progress(
                                        &key,
                                        EntryProgress {
                                            closed: true,
                                            ..Default::default()
                                        },
                                    );
                                    this.batch_selected.remove(&key);
                                }
                                Err(err) => {
                                    if let Some(entry) = this.runs.get_mut(&key) {
                                        entry.publish_error = Some(err);
                                    }
                                }
                            }
                        }
                        this.ensure_selected_detail(cx);
                        this.persist_runs(true);
                        cx.notify();
                    });
                })
                .detach();
            }
            PublishAction::Publish { close } => {
                let mut by_repo: Vec<(String, Vec<IssueNumber>)> = Vec::new();
                for (repo, number) in confirm.keys {
                    if let Some((_, numbers)) = by_repo.iter_mut().find(|(r, _)| r == &repo) {
                        numbers.push(number);
                    } else {
                        by_repo.push((repo, vec![number]));
                    }
                }
                for (repo, numbers) in by_repo {
                    self.start_publish_batch(repo, numbers, close, false, cx);
                }
            }
        }
    }
}
