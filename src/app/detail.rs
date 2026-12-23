//! Issue detail view and the omp run card (including publish controls).

use gpui::{ClipboardItem, Context, Div, FontWeight, div, prelude::*, px, rgb, rgba};

use super::issue_content::{ImageState, extract_image_urls, render_issue_content};
use super::markdown::{
    MAX_SESSION_LINES, SessionItem, ToolStatus, parse_session_output, render_markdown,
    render_session_items, strip_trailing_answer,
};
use super::persistence::{image_cache_dir, validate_local_repo};
use super::runs::is_resumable;
use super::token;
use super::widgets::{
    format_duration, parse_hex_color, readable_label_color, run_status_style, short_date,
    short_hash, state_badge,
};
use super::{IssueDetail, OopsHelper, PublishAction};
use crate::forge::{self, Issue, IssueNumber, Platform};
use crate::omp::RunStatus;
use crate::theme;

impl OopsHelper {
    pub(super) fn copy_session_id(&mut self, session_id: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(session_id));
        self.show_message("已复制 OMP 会话 ID", cx);
    }

    pub(super) fn toggle_session_item(
        &mut self,
        key: (String, IssueNumber),
        item: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.runs.get_mut(&key) {
            if !entry.expanded_session.insert(item.clone()) {
                entry.expanded_session.remove(&item);
            }
            cx.notify();
        }
    }

    pub(super) fn retry_image(&mut self, repo: String, url: String, cx: &mut Context<Self>) {
        self.images.remove(&url);
        self.ensure_image_urls(&repo, vec![url], cx);
    }

    pub(super) fn retry_issue_detail(
        &mut self,
        repo: String,
        number: IssueNumber,
        cx: &mut Context<Self>,
    ) {
        let issue = self
            .repo_polls
            .get(&repo)
            .and_then(|poll| {
                poll.issues
                    .iter()
                    .find(|issue| issue.number == number)
                    .cloned()
            })
            .or_else(|| {
                self.runs
                    .get(&(repo.clone(), number.clone()))
                    .map(|entry| entry.issue.clone())
            });
        if let Some(issue) = issue {
            self.ensure_issue_detail(&repo, &issue, true, cx);
        }
    }

    /// Load replies and body images for the currently selected issue.
    pub(super) fn ensure_selected_detail(&mut self, cx: &mut Context<Self>) {
        let selected = self
            .selected_issue()
            .map(|(repo, issue)| (repo.to_string(), issue.clone()));
        if let Some((repo, issue)) = selected {
            self.ensure_issue_detail(&repo, &issue, false, cx);
        }
    }

    /// Fetch issue replies when the selected issue changed or its comment
    /// count/timestamp moved, and make sure body images are downloading.
    pub(super) fn ensure_issue_detail(
        &mut self,
        repo: &str,
        issue: &Issue,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let key = (repo.to_string(), issue.number.clone());
        let needs_fetch = match self.issue_details.get(&key) {
            Some(detail) => {
                force
                    || detail.issue_updated_at != issue.updated_at
                    || detail.issue_comments != issue.comments
                    || (!detail.loading && !detail.loaded)
            }
            None => true,
        };
        self.ensure_images_for(repo, issue.body.as_deref().unwrap_or(""), cx);
        if !needs_fetch {
            return;
        }

        let snapshot_updated_at = issue.updated_at.clone();
        let snapshot_comments = issue.comments;
        {
            let detail = self.issue_details.entry(key.clone()).or_default();
            detail.issue_updated_at = snapshot_updated_at.clone();
            detail.issue_comments = snapshot_comments;
            detail.loading = true;
            detail.error = None;
        }

        let repo_for_task = repo.to_string();
        let repo_for_fetch = repo_for_task.clone();
        let number_for_task = issue.number.clone();
        let key_for_update = key;
        let platform = Platform::from_repo(repo);
        let token = self.current_token_for(repo);
        cx.spawn(async move |this, cx| {
            let (result, refreshed) = cx
                .background_spawn(async move {
                    token::with_token_refresh(
                        platform,
                        token,
                        token::cli_token,
                        |token| {
                            forge::fetch_issue_comments_all(
                                &repo_for_fetch,
                                &number_for_task,
                                token,
                            )
                        },
                        |err| err.as_str(),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(token) = refreshed {
                    this.auto_tokens.insert(platform, token);
                }
                let still_current = this
                    .issue_details
                    .get(&key_for_update)
                    .is_some_and(|detail| detail.issue_updated_at == snapshot_updated_at);
                if still_current {
                    let mut image_urls = Vec::new();
                    match result {
                        Ok(comments) => {
                            for comment in &comments {
                                image_urls.extend(extract_image_urls(&comment.body));
                            }
                            if let Some(detail) = this.issue_details.get_mut(&key_for_update) {
                                detail.loading = false;
                                detail.loaded = true;
                                detail.error = None;
                                detail.comments = comments;
                            }
                        }
                        Err(err) => {
                            if let Some(detail) = this.issue_details.get_mut(&key_for_update) {
                                detail.loading = false;
                                detail.error = Some(err);
                            }
                        }
                    }
                    if !image_urls.is_empty() {
                        this.ensure_image_urls(&repo_for_task, image_urls, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ensure_images_for(&mut self, repo: &str, text: &str, cx: &mut Context<Self>) {
        let urls = extract_image_urls(text);
        if !urls.is_empty() {
            self.ensure_image_urls(repo, urls, cx);
        }
    }

    fn ensure_image_urls(&mut self, repo: &str, urls: Vec<String>, cx: &mut Context<Self>) {
        let platform = Platform::from_repo(repo);
        let token = self.current_token_for(repo);
        let cache_dir = image_cache_dir();
        let mut started = false;
        for url in urls {
            if self.images.contains_key(&url) {
                continue;
            }
            self.images.insert(url.clone(), ImageState::Loading);
            started = true;
            let url_for_task = url;
            let url_for_fetch = url_for_task.clone();
            let token_for_task = token.clone();
            let cache_dir_for_task = cache_dir.clone();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_spawn(async move {
                        forge::download_image_file_for(
                            platform,
                            &url_for_fetch,
                            token_for_task.as_deref(),
                            &cache_dir_for_task,
                        )
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    let state = match result {
                        Ok(path) => ImageState::Ready(path),
                        Err(err) => ImageState::Failed(err),
                    };
                    this.images.insert(url_for_task, state);
                    cx.notify();
                });
            })
            .detach();
        }
        if started {
            cx.notify();
        }
    }

    fn render_comments_section(
        &self,
        repo: &str,
        issue: &Issue,
        detail: Option<&IssueDetail>,
        id_counter: &mut u64,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let comments = detail
            .map(|detail| detail.comments.as_slice())
            .unwrap_or(&[]);
        let loading = detail.is_some_and(|detail| detail.loading);
        let error = detail.and_then(|detail| detail.error.as_deref());
        if issue.comments == 0 && comments.is_empty() && !loading && error.is_none() {
            return None;
        }
        let pending =
            loading || (comments.is_empty() && issue.comments > 0 && error.is_none());
        let count = if comments.is_empty() {
            issue.comments as usize
        } else {
            comments.len()
        };
        let mut section = div().w_full().flex().flex_col().gap(px(8.));
        let mut header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!("Issue 回复 ({count})")),
            );
        if loading && !comments.is_empty() {
            header = header.child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child("正在刷新…"),
            );
        }
        section = section.child(header);

        if let Some(error) = error {
            let retry_repo = repo.to_string();
            let retry_number = issue.number.clone();
            let retry_button = div()
                .id(format!("retry-comments-{}", issue.number))
                .px(px(8.))
                .py(px(3.))
                .rounded(px(5.))
                .border_1()
                .border_color(rgb(theme::BORDER))
                .bg(rgb(theme::CARD))
                .text_size(px(11.))
                .text_color(rgb(theme::ACCENT))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(theme::HOVER)))
                .child("重试")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.retry_issue_detail(retry_repo.clone(), retry_number.clone(), cx)
                }));
            section = section.child(
                div()
                    .w_full()
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(rgb(theme::CARD))
                    .border_1()
                    .border_color(rgb(theme::BORDER_SOFT))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(theme::ERROR))
                            .child(format!("加载回复失败：{error}")),
                    )
                    .child(div().flex().child(retry_button)),
            );
        }

        if pending && comments.is_empty() {
            section = section.child(
                div()
                    .w_full()
                    .p(px(12.))
                    .rounded(px(8.))
                    .bg(rgb(theme::CARD))
                    .border_1()
                    .border_color(rgb(theme::BORDER_SOFT))
                    .text_size(px(12.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child("正在加载回复…"),
            );
        }

        for comment in comments {
            let author = comment
                .user
                .as_ref()
                .map(|user| user.login.as_str())
                .unwrap_or("unknown");
            let created = short_date(&comment.created_at);
            let body = comment.body.trim_end();
            let mut card = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(8.))
                .p(px(14.))
                .rounded(px(8.))
                .bg(rgb(theme::CARD))
                .border_1()
                .border_color(rgb(theme::BORDER_SOFT))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::TEXT))
                                .child(format!("@{author}")),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(theme::TEXT_DIM))
                                .child(format!("回复于 {created}")),
                        ),
                );
            if body.is_empty() {
                card = card.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(theme::TEXT_DIM))
                        .child("（空回复）"),
                );
            } else {
                card = card.child(render_issue_content(
                    repo,
                    body,
                    &self.images,
                    id_counter,
                    12.5,
                    20.0,
                    cx,
                ));
            }
            section = section.child(card);
        }
        Some(section)
    }

    pub(super) fn render_run_card(
        &self,
        repo: &str,
        issue: &Issue,
        md_id: &mut u64,
        cx: &mut Context<Self>,
    ) -> Div {
        let key = (repo.to_string(), issue.number.clone());
        let run = self.runs.get(&key);
        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(14.))
            .rounded(px(8.))
            .bg(rgb(theme::CARD))
            .border_1()
            .border_color(rgb(theme::BORDER_SOFT));

        let status_info = run.map(|entry| run_status_style(entry.status));
        let exit_info = run.and_then(|entry| entry.exit_code);
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("OMP 自动修复"),
                    )
                    .when(status_info.is_some(), |element| {
                        let (label, color) = status_info.unwrap_or(("", theme::TEXT_MUTED));
                        element.child(
                            div()
                                .px(px(7.))
                                .py(px(1.))
                                .rounded_full()
                                .bg(rgba((color << 8) | 0x1F))
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(color))
                                .child(label),
                        )
                    }),
            )
            .when(exit_info.is_some(), |element| {
                let code = exit_info.unwrap_or(0);
                element.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(if code == 0 {
                            theme::OPEN
                        } else {
                            theme::ERROR
                        }))
                        .child(format!("退出码 {code}")),
                )
            });
        card = card.child(header);

        if let Some(entry) = run {
            let session_id = entry
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty());
            let mut parts = Vec::new();
            if entry.status == RunStatus::Queued {
                parts.push("排队等待本地 omp".to_string());
            } else {
                if let Some(started) = &entry.started_at {
                    parts.push(format!("开始 {started}"));
                }
                if let Some(finished) = &entry.finished_at {
                    parts.push(format!("结束 {finished}"));
                }
                let total = entry.total_elapsed_secs();
                if entry.status == RunStatus::Running {
                    parts.push(format!("已运行 {}", format_duration(total)));
                } else if total > 0 {
                    parts.push(format!("总耗时 {}", format_duration(total)));
                }
            }
            let mut meta = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.))
                .text_size(px(11.))
                .text_color(rgb(theme::TEXT_MUTED))
                .child(format!("分支 oopshelper/issue-{}", issue.number));
            if let Some(session_id) = session_id {
                let session_for_copy = session_id.to_string();
                meta = meta.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child("· 会话")
                        .child(
                            div()
                                .id(format!("copy-session-id-{}", issue.number))
                                .cursor_pointer()
                                .hover(|style| style.text_color(rgb(theme::ACCENT)).underline())
                                .child(session_id.to_string())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.copy_session_id(session_for_copy.clone(), cx);
                                })),
                        ),
                );
            }
            if !parts.is_empty() {
                meta = meta.child(format!("· {}", parts.join(" · ")));
            }
            card = card.child(meta);

            if is_resumable(entry.status) {
                let issue_number = issue.number.clone();
                let resume_key = key.clone();
                let (note, note_color) = if entry.status == RunStatus::Paused {
                    (
                        "omp 会话已暂停并保存在本地，可继续同一会话（重启后的自动继续由左侧开关控制）。",
                        theme::PAUSED,
                    )
                } else {
                    ("omp 会话已停止并保存在本地，可继续同一会话。", theme::TEXT_MUTED)
                };
                card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(note_color))
                                .child(note),
                        )
                        .child(
                            div()
                                .id(format!("resume-run-button-{issue_number}"))
                                .flex_none()
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(px(6.))
                                .bg(rgb(theme::ACCENT_FILL))
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::ON_ACCENT))
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
                                .child("继续修复")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.resume_issue(resume_key.clone(), cx)
                                })),
                        ),
                );
            }

            let summary = entry.final_answer.trim();
            if !entry.status.is_active() && !summary.is_empty() {
                let label = if entry.status == RunStatus::Done {
                    "修复总结"
                } else {
                    "最近回复"
                };
                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(label),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.))
                                .p(px(12.))
                                .rounded(px(6.))
                                .bg(rgb(theme::FRAME))
                                .border_1()
                                .border_color(rgb(theme::BORDER_SOFT))
                                .child(render_markdown(summary, md_id, 12.5, 20.0)),
                        ),
                );
            }

            let publishable = entry.status == RunStatus::Done
                || entry.comment_url.is_some()
                || entry.closed_at.is_some();
            if publishable {
                let issue_number = issue.number.clone();
                let confirm = self
                    .publish_confirm
                    .as_ref()
                    .filter(|confirm| !confirm.batch && confirm.keys.contains(&key))
                    .map(|confirm| confirm.action);
                let published = entry.comment_url.is_some();

                card = card.child(
                    div()
                        .h(px(1.))
                        .w_full()
                        .bg(rgb(theme::BORDER_SOFT))
                        .my(px(2.)),
                );
                card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(format!(
                                    "发布到 {}",
                                    Platform::from_repo(repo).label()
                                )),
                        )
                        .when(published, |element| {
                            element.child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::OPEN))
                                    .child("已回复 Issue"),
                            )
                        })
                        .when(entry.publishing, |element| {
                            element.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme::ACCENT))
                                    .child("发布中…"),
                            )
                        }),
                );

                if !published {
                    card = card.child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(17.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!(
                                "发布时会把分支 oopshelper/issue-{issue_number} 合并到主分支并推送，创建并推送下一个 v* 标签（触发仓库的打包 Action），然后回复本 issue（附带 commit hash 与标签）。",
                            )),
                    );

                    if summary.is_empty() {
                        card = card.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .p(px(10.))
                                .rounded(px(6.))
                                .bg(rgb(theme::FRAME))
                                .border_1()
                                .border_color(rgb(theme::BORDER_SOFT))
                                .text_size(px(11.))
                                .line_height(px(17.))
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(theme::TEXT_DIM))
                                        .child("回复内容预览（发布时自动补全 commit / tag）"),
                                )
                                .child("（omp 未返回文本总结，发布时将使用默认说明）"),
                        );
                    } else {
                        card = card.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child("发布回复会自动附带 commit / tag 与上方修复总结。"),
                        );
                    }

                    if !entry.publishing {
                        let publish_key = key.clone();
                        let publish_close_key = key.clone();
                        let publish_button = div()
                            .id(format!("publish-button-{issue_number}"))
                            .px(px(10.))
                            .py(px(5.))
                            .rounded(px(6.))
                            .bg(rgb(theme::ACCENT_FILL))
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ON_ACCENT))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
                            .child("发布")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.begin_publish(publish_key.clone(), false, cx)
                            }));
                        let publish_close_button = div()
                            .id(format!("publish-close-button-{issue_number}"))
                            .px(px(10.))
                            .py(px(5.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgb(theme::ACCENT_FILL))
                            .bg(rgb(theme::CARD))
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ACCENT))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(theme::HOVER)))
                            .child("发布并关闭 Issue")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.begin_publish(publish_close_key.clone(), true, cx)
                            }));
                        card = card.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(publish_button)
                                .child(publish_close_button),
                        );
                    }

                    if let Some(PublishAction::Publish { close }) = confirm {
                        card = card.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .p(px(10.))
                                .rounded(px(6.))
                                .bg(rgb(theme::POPUP))
                                .border_1()
                                .border_color(rgb(theme::ACCENT_FILL))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .line_height(px(18.))
                                        .text_color(rgb(theme::TEXT))
                                        .child(format!(
                                            "确认发布 issue #{issue_number}？将合并 oopshelper/issue-{issue_number} 到主分支、推送并创建 v* 标签（触发打包 Action）、回复本 issue{}。",
                                            if close { "，并关闭 issue" } else { "" }
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .id("confirm-publish-button")
                                                .px(px(10.))
                                                .py(px(5.))
                                                .rounded(px(6.))
                                                .bg(rgb(theme::ACCENT_FILL))
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(theme::ON_ACCENT))
                                                .cursor_pointer()
                                                .hover(|style| {
                                                    style.bg(rgb(theme::ACCENT_FILL_HOVER))
                                                })
                                                .child("确认发布")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.confirm_publish(cx)
                                                })),
                                        )
                                        .child(
                                            div()
                                                .id("cancel-publish-button")
                                                .px(px(10.))
                                                .py(px(5.))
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
                                        ),
                                ),
                        );
                    }
                } else {
                    let mut info_parts = Vec::new();
                    if let Some(base) = &entry.publish_base {
                        info_parts.push(format!("已合并到 {base}"));
                    }
                    if let Some(commit) = &entry.publish_commit {
                        info_parts.push(format!("提交 {}", short_hash(commit)));
                    }
                    if let Some(tag) = &entry.publish_tag {
                        info_parts.push(format!("标签 {tag}"));
                    }
                    if let Some(time) = &entry.commented_at {
                        info_parts.push(format!("回复于 {time}"));
                    }
                    if !info_parts.is_empty() {
                        card = card.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(info_parts.join(" · ")),
                        );
                    }
                    if entry.comment_url.is_some() {
                        card = card.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child("回复内容已直接显示在上方 Issue 回复中。"),
                        );
                    }
                    if let Some(closed_at) = &entry.closed_at {
                        card = card.child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::CLOSED))
                                .child(format!("Issue 已关闭 · {closed_at}")),
                        );
                    } else if !entry.publishing {
                        let close_key = key.clone();
                        card = card.child(
                            div()
                                .id(format!("close-issue-button-{issue_number}"))
                                .flex_none()
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(rgb(theme::BORDER))
                                .bg(rgb(theme::CARD))
                                .text_size(px(12.))
                                .text_color(rgb(theme::CLOSED))
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(theme::HOVER)))
                                .child("关闭 Issue")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.begin_close_issue(close_key.clone(), cx)
                                })),
                        );
                    }
                    if confirm == Some(PublishAction::CloseOnly) {
                        card = card.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .p(px(10.))
                                .rounded(px(6.))
                                .bg(rgb(theme::POPUP))
                                .border_1()
                                .border_color(rgb(theme::CLOSED))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(rgb(theme::TEXT))
                                        .child(format!("确认关闭 issue #{issue_number}？")),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .id("confirm-close-button")
                                                .px(px(10.))
                                                .py(px(5.))
                                                .rounded(px(6.))
                                                .bg(rgb(theme::CLOSED))
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(theme::ON_ACCENT))
                                                .cursor_pointer()
                                                .child("确认关闭")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.confirm_publish(cx)
                                                })),
                                        )
                                        .child(
                                            div()
                                                .id("cancel-close-button")
                                                .px(px(10.))
                                                .py(px(5.))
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
                                        ),
                                ),
                        );
                    }
                }

                if let Some(error) = &entry.publish_error {
                    card = card.child(
                        div()
                            .w_full()
                            .text_size(px(11.))
                            .line_height(px(17.))
                            .text_color(rgb(theme::ERROR))
                            .child(error.clone()),
                    );
                }
            }

            let transcript = parse_session_output(&entry.output, MAX_SESSION_LINES);
            if transcript.items.is_empty() {
                let placeholder = match entry.status {
                    RunStatus::Queued => "等待队列执行…",
                    RunStatus::Paused => "omp 会话已暂停，点击「继续修复」恢复同一会话。",
                    RunStatus::Stopped => "omp 会话已停止，点击「继续修复」恢复同一会话。",
                    _ => "等待 omp RPC 输出…",
                };
                card = card.child(
                    div()
                        .w_full()
                        .p(px(10.))
                        .rounded(px(6.))
                        .bg(rgb(theme::FRAME))
                        .border_1()
                        .border_color(rgb(theme::BORDER_SOFT))
                        .text_size(px(11.))
                        .text_color(rgb(theme::TEXT_DIM))
                        .child(placeholder),
                );
            } else {
                let mut items = transcript.items.clone();
                if !entry.status.is_active() {
                    strip_trailing_answer(&mut items, summary);
                }
                if !items.is_empty() {
                    let tool_count = items
                        .iter()
                        .filter(|item| matches!(item, SessionItem::Tool(_)))
                        .count();
                    let thinking_count = items
                        .iter()
                        .filter(|item| matches!(item, SessionItem::Thinking(_)))
                        .count();
                    let error_count = items
                        .iter()
                        .filter(|item| {
                            matches!(
                                item,
                                SessionItem::Tool(tool) if tool.status == ToolStatus::Error
                            )
                        })
                        .count();
                    let mut meta_parts = Vec::new();
                    if tool_count > 0 {
                        meta_parts.push(format!("{tool_count} 个工具"));
                    }
                    if thinking_count > 0 {
                        meta_parts.push(format!("{thinking_count} 次思考"));
                    }
                    if error_count > 0 {
                        meta_parts.push(format!("{error_count} 个失败"));
                    }
                    if transcript.truncated {
                        meta_parts.push(format!(
                            "仅显示最近 {} 行 / 共 {} 行",
                            MAX_SESSION_LINES, transcript.total_lines
                        ));
                    }
                    let mut header = div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child("OMP 会话记录"),
                        );
                    if !meta_parts.is_empty() {
                        header = header.child(
                            div()
                                .text_size(px(10.))
                                .text_color(rgb(theme::TEXT_DIM))
                                .child(meta_parts.join(" · ")),
                        );
                    }
                    let session_scroll = entry.scroll.clone();
                    card = card.child(header).child(
                        div()
                            .id(format!("omp-session-scroll-{}", issue.number))
                            .w_full()
                            .max_h(px(360.))
                            .overflow_y_scroll()
                            .track_scroll(&entry.scroll)
                            .scrollbar_width(px(8.))
                            .on_scroll(cx.listener(
                                move |_, event: &gpui::ScrollEvent, window, cx| {
                                    // Keep wheel scrolling inside the transcript while it can
                                    // still move; let the outer detail page take over at its limits.
                                    let delta = event.delta.pixel_delta(window.line_height()).y;
                                    let offset = session_scroll.offset().y;
                                    let max_offset = session_scroll.max_offset().y;
                                    let at_limit = if delta < px(0.) {
                                        offset <= -max_offset
                                    } else if delta > px(0.) {
                                        offset >= px(0.)
                                    } else {
                                        true
                                    };
                                    if !at_limit {
                                        cx.stop_propagation();
                                    }
                                },
                            ))
                            .p(px(10.))
                            .rounded(px(6.))
                            .bg(rgb(theme::FRAME))
                            .border_1()
                            .border_color(rgb(theme::BORDER_SOFT))
                            .child(
                                div()
                                    .w_full()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.))
                                    .children(render_session_items(
                                        &items,
                                        md_id,
                                        &entry.expanded_session,
                                        entry.status.is_active(),
                                        cx,
                                        &key,
                                    )),
                            ),
                    );
                }
            }
            if let Some(log_path) = &entry.log_path {
                card = card.child(
                    div()
                        .text_size(px(10.))
                        .text_color(rgb(theme::TEXT_DIM))
                        .child(format!("完整日志：{}", log_path.to_string_lossy())),
                );
            }
        } else {
            if let Some(error) = &self.dispatch_error {
                card = card.child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(rgb(theme::ERROR))
                        .child(error.clone()),
                );
            }
            let has_repo_dir = self
                .repo_dirs
                .get(repo)
                .is_some_and(|raw| validate_local_repo(raw).is_ok());
            let hint = if !has_repo_dir {
                "尚未配置本地仓库。点击右上角「交给 omp 修复」时会弹窗填写或选择本地仓库路径，也可在设置 → 仓库中配置。"
                    .to_string()
            } else {
                format!(
                    "尚未派发。点击右上角「交给 omp 修复」后，omp 会在本地仓库创建并切换分支 oopshelper/issue-{} 进行修复（不会执行 git push）。",
                    issue.number
                )
            };
            card = card.child(
                div()
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(hint),
            );
        }

        card
    }

    pub(super) fn render_detail(
        &self,
        repo: &str,
        issue: &Issue,
        cx: &mut Context<Self>,
    ) -> Div {
        let author = issue
            .user
            .as_ref()
            .map(|user| user.login.as_str())
            .unwrap_or("unknown");

        let meta_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .text_size(px(12.))
            .text_color(rgb(theme::TEXT_MUTED))
            .child(
                div()
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(px(6.))
                    .bg(rgb(theme::SELECTION))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::ACCENT))
                    .child(format!("{} · {}", Platform::from_repo(repo).label(), repo)),
            )
            .child(state_badge(&issue.state))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme::TEXT))
                    .child(format!("@{author}")),
            )
            .child(format!("创建于 {}", short_date(&issue.created_at)))
            .child(format!("更新于 {}", short_date(&issue.updated_at)))
            .child(format!("{} 条评论", issue.comments));

        let labels_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .children(issue.labels.iter().map(|label| {
                let hex = parse_hex_color(label.color.as_deref().unwrap_or(""));
                div()
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(px(10.))
                    .bg(rgba((hex << 8) | 0x26))
                    .border_1()
                    .border_color(rgba((hex << 8) | 0x66))
                    .text_size(px(11.))
                    .text_color(rgb(readable_label_color(hex)))
                    .child(label.name.clone())
            }));

        let key = (repo.to_string(), issue.number.clone());
        let detail = self.issue_details.get(&key);
        let mut md_id = 0u64;
        let body = issue.body.as_deref().unwrap_or("").trim_end().to_string();
        let body_card = div()
            .w_full()
            .flex()
            .flex_col()
            .p(px(16.))
            .rounded(px(8.))
            .bg(rgb(theme::CARD))
            .border_1()
            .border_color(rgb(theme::BORDER_SOFT))
            .text_size(px(13.))
            .line_height(px(22.))
            .text_color(rgb(theme::TEXT))
            .when(body.is_empty(), |element| {
                element.child(
                    div()
                        .text_color(rgb(theme::TEXT_DIM))
                        .child("这个 issue 没有正文内容。"),
                )
            })
            .when(!body.is_empty(), |element| {
                element.child(render_issue_content(
                    repo,
                    &body,
                    &self.images,
                    &mut md_id,
                    13.0,
                    22.0,
                    cx,
                ))
            });
        let comments_section =
            self.render_comments_section(repo, issue, detail, &mut md_id, cx);

        let mut content = div()
            .w_full()
            .px(px(28.))
            .py(px(24.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .text_size(px(24.))
                    .line_height(px(32.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::TEXT_BRIGHT))
                    .child(issue.title.clone()),
            )
            .child(meta_row)
            .when(!issue.labels.is_empty(), |element| {
                element.child(labels_row)
            })
            .child(body_card);
        if let Some(comments) = comments_section {
            content = content.child(comments);
        }
        content = content
            .child(
                div()
                    .h(px(1.))
                    .w_full()
                    .bg(rgb(theme::BORDER))
                    .my(px(2.)),
            )
            .child(self.render_run_card(repo, issue, &mut md_id, cx))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child(issue.html_url.clone()),
            );

        div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .child(
                div()
                    .id("detail-scroll")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .track_scroll(&self.detail_scroll)
                    .scrollbar_width(px(10.))
                    .child(content),
            )
    }
}
