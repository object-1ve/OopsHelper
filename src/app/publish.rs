//! Publish actions: merge the issue branch, tag/push, reply to the issue and
//! optionally close it. All GitHub writes and git pushes happen only after an
//! explicit user confirmation.

use gpui::{Context, prelude::*};

use super::widgets::now_hms;
use super::{OopsHelper, PublishAction, PublishConfirm};
use crate::github;
use crate::omp::RunStatus;
use crate::publish::{self, PublishProgress, PublishRequest};

impl OopsHelper {
    fn publish_token_missing(&mut self, key: &(String, u64)) {
        if let Some(entry) = self.runs.get_mut(key) {
            entry.publish_error = Some(
                "发布需要 GitHub Token：请在左侧填写 Token 或设置 GITHUB_TOKEN 环境变量。"
                    .to_string(),
            );
        }
    }

    pub(super) fn begin_publish(&mut self, number: u64, close: bool, cx: &mut Context<Self>) {
        let key = (self.repo.clone(), number);
        let Some(entry) = self.runs.get(&key) else {
            return;
        };
        if entry.status != RunStatus::Done || entry.publishing || entry.comment_url.is_some() {
            return;
        }
        if self.current_token(cx).is_none() {
            self.publish_token_missing(&key);
            cx.notify();
            return;
        }
        self.publish_confirm = Some(PublishConfirm {
            repo: key.0,
            number,
            action: PublishAction::Publish { close },
        });
        cx.notify();
    }

    pub(super) fn begin_close_issue(&mut self, number: u64, cx: &mut Context<Self>) {
        let key = (self.repo.clone(), number);
        let Some(entry) = self.runs.get(&key) else {
            return;
        };
        if entry.publishing || entry.closed_at.is_some() {
            return;
        }
        if self.current_token(cx).is_none() {
            self.publish_token_missing(&key);
            cx.notify();
            return;
        }
        self.publish_confirm = Some(PublishConfirm {
            repo: key.0,
            number,
            action: PublishAction::CloseOnly,
        });
        cx.notify();
    }

    pub(super) fn cancel_publish_confirm(&mut self, cx: &mut Context<Self>) {
        self.publish_confirm = None;
        cx.notify();
    }

    fn apply_publish_progress(&mut self, key: &(String, u64), progress: PublishProgress) {
        let mut closed = false;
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
            if let Some(issue) = self.issues.iter_mut().find(|issue| issue.number == key.1) {
                issue.state = "closed".to_string();
            }
        }
    }

    /// Execute the confirmed publish / close action.
    pub(super) fn confirm_publish(&mut self, cx: &mut Context<Self>) {
        let Some(confirm) = self.publish_confirm.take() else {
            return;
        };
        let key = (confirm.repo.clone(), confirm.number);
        let Some(token) = self.current_token(cx) else {
            self.publish_token_missing(&key);
            cx.notify();
            return;
        };

        match confirm.action {
            PublishAction::CloseOnly => {
                let Some(entry) = self.runs.get(&key) else {
                    return;
                };
                if entry.publishing || entry.closed_at.is_some() {
                    return;
                }
                let (repo, number) = (confirm.repo.clone(), confirm.number);
                if let Some(entry) = self.runs.get_mut(&key) {
                    entry.publishing = true;
                    entry.publish_error = None;
                }
                self.persist_runs(true);
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_spawn(async move {
                            github::close_issue(&repo, number, &token)
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        match result {
                            Ok(()) => {
                                if let Some(entry) = this.runs.get_mut(&key) {
                                    entry.publishing = false;
                                }
                                this.apply_publish_progress(
                                    &key,
                                    PublishProgress {
                                        closed: true,
                                        ..Default::default()
                                    },
                                );
                            }
                            Err(err) => {
                                if let Some(entry) = this.runs.get_mut(&key) {
                                    entry.publishing = false;
                                    entry.publish_error = Some(err);
                                }
                            }
                        }
                        this.persist_runs(true);
                        cx.notify();
                    });
                })
                .detach();
            }
            PublishAction::Publish { close } => {
                let Some(entry) = self.runs.get(&key) else {
                    return;
                };
                if entry.status != RunStatus::Done
                    || entry.publishing
                    || entry.comment_url.is_some()
                {
                    return;
                }
                let repo = confirm.repo.clone();
                let number = confirm.number;
                let repo_dir = entry.repo_dir.clone();
                let final_answer = entry.final_answer.clone();
                let existing_comment_id = entry.comment_id;
                if let Some(entry) = self.runs.get_mut(&key) {
                    entry.publishing = true;
                    entry.publish_error = None;
                }
                self.persist_runs(true);
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_spawn(async move {
                            publish::publish(&PublishRequest {
                                repo: &repo,
                                number,
                                repo_dir: &repo_dir,
                                final_answer: &final_answer,
                                token: &token,
                                existing_comment_id,
                                close_issue: close,
                            })
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        match result {
                            Ok(outcome) => {
                                if let Some(entry) = this.runs.get_mut(&key) {
                                    entry.publishing = false;
                                }
                                this.apply_publish_progress(
                                    &key,
                                    PublishProgress {
                                        base_branch: Some(outcome.base_branch),
                                        commit_hash: Some(outcome.commit_hash),
                                        tag: Some(outcome.tag),
                                        comment: Some(outcome.comment),
                                        closed: outcome.closed,
                                    },
                                );
                                if let Some(entry) = this.runs.get_mut(&key) {
                                    entry.publish_error = None;
                                }
                            }
                            Err(err) => {
                                if let Some(entry) = this.runs.get_mut(&key) {
                                    entry.publishing = false;
                                }
                                this.apply_publish_progress(&key, err.progress);
                                if let Some(entry) = this.runs.get_mut(&key) {
                                    entry.publish_error = Some(err.message);
                                }
                            }
                        }
                        this.persist_runs(true);
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }
}
