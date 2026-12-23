//! Main layout shell: top bar + content states + status bar, and the root
//! `Render` implementation.

use gpui::{Context, Div, FontWeight, Render, Window, div, prelude::*, px, rgb};

use super::OopsHelper;
use super::widgets::breathing_dot;
use crate::theme;

impl OopsHelper {
    fn render_empty(&self, title: &str, hint: &str) -> Div {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .child(
                div()
                    .size(px(46.))
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(div().size(px(10.)).rounded_full().bg(rgb(theme::ACCENT))),
            )
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(title.to_string()),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child(hint.to_string()),
            )
    }

    fn render_loading(&self) -> Div {
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!("正在拉取 {} 个仓库的 issues…", self.repos.len())),
            )
            .child(
                div()
                    .max_w(px(620.))
                    .text_center()
                    .text_size(px(11.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child(self.repos.join(" · ")),
            )
    }

    fn render_error(&self, message: &str, cx: &mut Context<Self>) -> Div {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::ERROR))
                    .child("拉取失败"),
            )
            .child(
                div()
                    .w(px(520.))
                    .text_size(px(12.))
                    .line_height(px(20.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .text_center()
                    .child(message.to_string()),
            )
            .child(
                div()
                    .id("retry-button")
                    .px(px(14.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(rgb(theme::POPUP))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .text_size(px(12.))
                    .text_color(rgb(theme::ACCENT))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(theme::HOVER)))
                    .child("重试")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
    }

    fn render_status_bar(&self, visible_count: usize) -> Div {
        let total = self.total_issue_count();
        let loading = self.is_loading();
        let loading_more = self.is_loading_more();
        let left = if loading && total == 0 {
            format!("正在拉取 {} 个仓库…", self.repos.len())
        } else if loading_more {
            format!(
                "{} 个仓库 · {} 条已加载 · 正在加载更多…",
                self.repos.len(),
                total
            )
        } else {
            format!(
                "{} 个仓库 · {} 条可见 / {} 条已加载",
                self.repos.len(),
                visible_count,
                total
            )
        };

        let right = if let Some(error) = &self.error {
            div()
                .min_w(px(0.))
                .truncate()
                .text_color(rgb(theme::ERROR))
                .child(error.clone())
        } else if let Some(error) = self.poll_error_summary() {
            div()
                .min_w(px(0.))
                .truncate()
                .text_color(rgb(theme::ERROR))
                .child(error.to_string())
        } else {
            let mut parts = Vec::new();
            if let Some((repo, number)) = &self.active_run {
                parts.push(format!("omp RPC 修复中 {repo}#{number}"));
            }
            if self.auto_dispatch {
                parts.push("自动派发 ON".to_string());
            }
            if self.auto_release {
                parts.push("自动发版 ON".to_string());
            }
            if self.auto_poll {
                let enabled = self.polling_repo_count();
                if enabled == 0 {
                    parts.push("定时拉取 ON（未启用仓库）".to_string());
                } else if let Some(countdown) = self.poll_countdown() {
                    let scope = if enabled > 1 {
                        format!("{enabled} 个仓库 · ")
                    } else {
                        String::new()
                    };
                    parts.push(format!(
                        "定时拉取 ON（{scope}间隔 {} 秒 · {countdown}）",
                        self.poll_interval_secs
                    ));
                }
            }
            if let Some(time) = &self.last_loaded {
                parts.push(format!("更新于 {time}"));
            }
            div().child(parts.join(" · "))
        };

        div()
            .flex_none()
            .h(px(26.))
            .px(px(14.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .bg(rgb(theme::CARD))
            .border_t_1()
            .border_color(rgb(theme::BORDER))
            .text_size(px(11.))
            .text_color(rgb(theme::TEXT_MUTED))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(breathing_dot())
                    .child(left),
            )
            .child(div().min_w(px(0.)).overflow_hidden().child(right))
    }

    pub(super) fn render_main(&self, cx: &mut Context<Self>) -> Div {
        let selected = self.selected_issue();
        let total = self.total_issue_count();
        let error_message = self
            .error
            .clone()
            .or_else(|| self.poll_error_summary().map(str::to_string));

        let content: Div = if total == 0 {
            if let Some(error) = error_message.as_deref() {
                self.render_error(error, cx)
            } else if self.is_loading() {
                self.render_loading()
            } else {
                self.render_empty(
                    "没有可显示的 Issue",
                    "已配置的仓库当前没有 issue（PR 已过滤）；可在设置 → 仓库中添加仓库，或点击 Open / Closed / All 重新拉取。",
                )
            }
        } else if let Some((repo, issue)) = selected {
            self.render_detail(repo, issue, cx)
        } else {
            self.render_empty("选择一个 Issue", "从左侧列表选择 issue，查看正文、标签与时间信息。")
        };

        div()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .flex()
            .flex_col()
            .bg(rgb(theme::FRAME))
            .child(self.render_top_bar(selected, cx))
            .child(div().flex_1().min_h(px(0.)).flex().flex_col().child(content))
    }
}

impl Render for OopsHelper {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let maximized = window.is_maximized();
        let visible_count = self.visible_issues(cx).len();
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::FRAME))
            .text_color(rgb(theme::TEXT))
            .text_size(px(13.))
            .child(self.render_titlebar(maximized, cx))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .flex()
                    .flex_row()
                    .child(self.render_sidebar(cx))
                    .child(self.render_main(cx)),
            )
            .child(self.render_status_bar(visible_count))
            .when_some(self.render_message(), |element, message| {
                element.child(message)
            })
            .when(self.settings_open, |element| {
                element.child(self.render_settings(cx))
            })
            .when(
                self.publish_confirm
                    .as_ref()
                    .is_some_and(|confirm| confirm.batch),
                |element| element.child(self.render_batch_confirm(cx)),
            )
            .when(self.repo_path_prompt.is_some(), |element| {
                element.child(self.render_repo_path_prompt(cx))
            })
            .when(self.changelog_open, |element| {
                element.child(self.render_changelog(cx))
            })
    }
}
