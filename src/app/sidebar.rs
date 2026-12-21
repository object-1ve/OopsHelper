//! Left sidebar: repo input, filters, dispatch switches and issue list.

use gpui::{Context, Div, FontWeight, div, prelude::*, px, rgb};

use super::widgets::{
    field_label, format_duration_compact, parse_hex_color, run_status_style, short_date, state_dot,
    status_chip,
};
use super::{OopsHelper, RunEntry, StateFilter};
use crate::omp::RunStatus;
use crate::theme;

impl OopsHelper {
    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> Div {
        let visible = self.visible_issues(cx);
        let count_text = if self.loading && self.issues.is_empty() {
            "拉取中…".to_string()
        } else {
            format!("{} / {}", visible.len(), self.issues.len())
        };

        // Header with brand mark and refresh button.
        let header = div()
            .flex_none()
            .h(px(48.))
            .px(px(14.))
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(rgb(theme::BORDER_SOFT))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_BRIGHT))
                            .child(if self.repo.is_empty() {
                                "OopsHelper".to_string()
                            } else {
                                self.repo.clone()
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child("Issue → omp 修复"),
                    ),
            )
            .child(
                div()
                    .id("refresh-button")
                    .flex_none()
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .text_size(px(15.))
                    .text_color(if self.loading {
                        rgb(theme::TEXT_DIM)
                    } else {
                        rgb(theme::TEXT_MUTED)
                    })
                    .when(!self.loading, |element| {
                        element
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(theme::HOVER)).text_color(rgb(theme::ACCENT)))
                    })
                    .child("↻")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            );

        // Controls: repo, token, fetch button, state filter, local filter.
        let fetch_label = if self.loading { "拉取中…" } else { "拉取 Issues" };
        let fetch_button = div()
            .id("fetch-button")
            .w_full()
            .h(px(32.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .bg(if self.loading {
                rgb(theme::POPUP)
            } else {
                rgb(theme::ACCENT_FILL)
            })
            .text_size(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if self.loading {
                rgb(theme::TEXT_MUTED)
            } else {
                rgb(theme::ON_ACCENT)
            })
            .when(!self.loading, |element| {
                element
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
            })
            .child(fetch_label)
            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)));

        let state_tabs = div()
            .flex()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(7.))
            .bg(rgb(theme::FRAME))
            .border_1()
            .border_color(rgb(theme::BORDER_SOFT))
            .children(StateFilter::ALL.into_iter().map(|filter| {
                let active = self.state_filter == filter;
                div()
                    .id(("state-tab", filter.index()))
                    .flex_1()
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .text_size(px(12.))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if active {
                        rgb(theme::ACCENT)
                    } else {
                        rgb(theme::TEXT_MUTED)
                    })
                    .when(active, |element| element.bg(rgb(theme::SELECTION)))
                    .when(!active, |element| {
                        element
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(theme::HOVER)).text_color(rgb(theme::TEXT)))
                    })
                    .child(filter.label())
                    .on_click(cx.listener(move |this, _, _, cx| this.set_state_filter(filter, cx)))
            }));

        let auto_box = div()
            .flex_none()
            .size(px(14.))
            .rounded(px(3.))
            .border_1()
            .border_color(if self.auto_dispatch {
                rgb(theme::ACCENT_FILL)
            } else {
                rgb(theme::BORDER)
            })
            .bg(if self.auto_dispatch {
                rgb(theme::ACCENT_FILL)
            } else {
                rgb(theme::POPUP)
            })
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(10.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(theme::ON_ACCENT))
            .child(if self.auto_dispatch { "✓" } else { "" });

        let auto_row = div()
            .id("auto-dispatch-toggle")
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(4.))
            .py(px(4.))
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::HOVER)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_dispatch(cx)))
            .child(auto_box)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(theme::TEXT))
                    .child("自动派发 open issue 到 omp"),
            );

        let resume_box = div()
            .flex_none()
            .size(px(14.))
            .rounded(px(3.))
            .border_1()
            .border_color(if self.auto_resume {
                rgb(theme::ACCENT_FILL)
            } else {
                rgb(theme::BORDER)
            })
            .bg(if self.auto_resume {
                rgb(theme::ACCENT_FILL)
            } else {
                rgb(theme::POPUP)
            })
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(10.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(theme::ON_ACCENT))
            .child(if self.auto_resume { "✓" } else { "" });

        let resume_row = div()
            .id("auto-resume-toggle")
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(4.))
            .py(px(4.))
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::HOVER)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_resume(cx)))
            .child(resume_box)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(theme::TEXT))
                    .child("重启后自动继续已暂停任务"),
            );

        let poll_box = div()
            .flex_none()
            .size(px(14.))
            .rounded(px(3.))
            .border_1()
            .border_color(if self.auto_poll {
                rgb(theme::ACCENT_FILL)
            } else {
                rgb(theme::BORDER)
            })
            .bg(if self.auto_poll {
                rgb(theme::ACCENT_FILL)
            } else {
                rgb(theme::POPUP)
            })
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(10.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(theme::ON_ACCENT))
            .child(if self.auto_poll { "✓" } else { "" });

        let poll_row = div()
            .id("auto-poll-toggle")
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(4.))
            .py(px(4.))
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::HOVER)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_poll(cx)))
            .child(poll_box)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(theme::TEXT))
                    .child(format!(
                        "定时自动拉取 issue（{} 秒）",
                        self.poll_interval_secs
                    )),
            );

        let repo_chips = div()
            .flex()
            .flex_wrap()
            .gap(px(5.))
            .children(self.repos.iter().enumerate().map(|(index, repo)| {
                let active = repo == &self.repo;
                let repo_name = repo.clone();
                div()
                    .id(("repo-chip", index))
                    .px(px(7.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .text_size(px(11.))
                    .text_color(if active {
                        rgb(theme::ACCENT)
                    } else {
                        rgb(theme::TEXT_MUTED)
                    })
                    .when(active, |element| {
                        element
                            .bg(rgb(theme::SELECTION))
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!active, |element| {
                        element
                            .bg(rgb(theme::POPUP))
                            .border_1()
                            .border_color(rgb(theme::BORDER))
                            .cursor_pointer()
                            .hover(|style| {
                                style.bg(rgb(theme::HOVER)).text_color(rgb(theme::TEXT))
                            })
                    })
                    .child(repo.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.switch_repo(repo_name.clone(), cx)
                    }))
            }));

        let controls = div()
            .flex_none()
            .px(px(14.))
            .pt(px(12.))
            .pb(px(10.))
            .flex()
            .flex_col()
            .gap(px(7.))
            .child(field_label("仓库 REPOSITORY"))
            .child(self.repo_input.clone())
            .child(
                div()
                    .px(px(2.))
                    .text_size(px(10.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child("输入 owner/repo 或 GitHub / GitLab / Gitee 仓库 URL 后点「拉取 Issues」添加并切换"),
            )
            .child(div().h(px(2.)))
            .child(fetch_button)
            .child(field_label("已配置仓库（点击切换）"))
            .child(repo_chips)
            .child(
                div()
                    .px(px(2.))
                    .text_size(px(10.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child("平台 Token（GitHub / GitLab / Gitee）在右上角 ⚙ 设置中配置"),
            )
            .child(div().h(px(2.)))
            .child(state_tabs)
            .child(self.filter_input.clone())
            .child(div().h(px(1.)).my(px(2.)).bg(rgb(theme::BORDER_SOFT)))
            .child(field_label("本地仓库路径（OMP 工作目录）"))
            .child(self.repo_dir_input.clone())
            .child(auto_row)
            .child(resume_row)
            .child(poll_row)
            .child(
                div()
                    .px(px(2.))
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(10.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child(format!("omp: {}", self.omp_program)),
            )
            .when(self.dispatch_error.is_some(), |element| {
                element.child(
                    div()
                        .px(px(2.))
                        .text_size(px(11.))
                        .line_height(px(16.))
                        .text_color(rgb(theme::ERROR))
                        .child(self.dispatch_error.clone().unwrap_or_default()),
                )
            });

        // Issue list.
        let list_content: Div = if visible.is_empty() {
            let message = if self.loading {
                "正在拉取 issues…"
            } else if self.issues.is_empty() {
                "没有可用 issue（PR 已过滤）。检查仓库名后点击刷新。"
            } else {
                "当前筛选没有匹配的 issue。"
            };
            div()
                .px(px(16.))
                .py(px(22.))
                .text_size(px(12.))
                .text_color(rgb(theme::TEXT_DIM))
                .child(message)
        } else {
            div().flex().flex_col().pb(px(6.)).children(
                visible.into_iter().map(|issue| {
                    let issue_id = issue.id;
                    let issue_number = issue.number.clone();
                    let selected = self.selected_id == Some(issue_id);
                    let author = issue
                        .user
                        .as_ref()
                        .map(|user| user.login.as_str())
                        .unwrap_or("unknown");
                    let run_entry = self.runs.get(&(self.repo.clone(), issue_number.clone()));
                    let run_status = run_entry.map(|entry| entry.status);
                    let selectable = run_entry.is_some_and(Self::run_publishable)
                        || issue.state == "open";
                    let batch_checked = self.batch_selected.contains(&issue_number);
                    let (run_label, run_color) = run_status
                        .map(run_status_style)
                        .unwrap_or(("", theme::TEXT_DIM));
                    let run_text = match run_entry {
                        Some(entry) => {
                            let total = entry.total_elapsed_secs();
                            match entry.status {
                                RunStatus::Running => {
                                    format!("{run_label} {}", format_duration_compact(total))
                                }
                                _ if total > 0 => {
                                    format!("{run_label} · {}", format_duration_compact(total))
                                }
                                _ => run_label.to_string(),
                            }
                        }
                        None => String::new(),
                    };
                    let status_hints = issue_status_hints(&issue.state, run_entry);

                    div()
                        .id(format!("issue-row-{issue_number}"))
                        .w_full()
                        .px(px(12.))
                        .py(px(9.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .cursor_pointer()
                        .when(selected, |element| element.bg(rgb(theme::SELECTION)))
                        .when(!selected, |element| {
                            element.hover(|style| style.bg(rgb(theme::HOVER)))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| this.select_issue(issue_id, cx)))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(7.))
                                .when(selectable, |element| {
                                    element.child(
                                        div()
                                            .id(format!("batch-check-{issue_number}"))
                                            .flex_none()
                                            .size(px(14.))
                                            .rounded(px(3.))
                                            .border_1()
                                            .border_color(rgb(if batch_checked {
                                                theme::ACCENT_FILL
                                            } else {
                                                theme::BORDER
                                            }))
                                            .when(batch_checked, |element| {
                                                element.bg(rgb(theme::ACCENT_FILL))
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(theme::ON_ACCENT))
                                            .cursor_pointer()
                                            .child(if batch_checked { "✓" } else { "" })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.toggle_batch_select(issue_number.clone(), cx);
                                            })),
                                    )
                                })
                                .child(state_dot(&issue.state))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(px(11.))
                                        .text_color(if selected {
                                            rgb(theme::ACCENT)
                                        } else {
                                            rgb(theme::TEXT_DIM)
                                        })
                                        .child(format!("#{}", issue.number)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .truncate()
                                        .text_size(px(13.))
                                        .font_weight(if selected {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(rgb(theme::TEXT))
                                        .child(issue.title.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .pl(px(16.))
                                .text_size(px(11.))
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(format!("@{author}"))
                                .child("·")
                                .child(short_date(&issue.updated_at))
                                .when(issue.comments > 0, |element| {
                                    element.child(format!("· {} 评", issue.comments))
                                })
                                .children(issue.labels.iter().take(3).map(|label| {
                                    let color =
                                        parse_hex_color(label.color.as_deref().unwrap_or(""));
                                    div().size(px(6.)).rounded_full().bg(rgb(color))
                                }))
                                .when(run_status.is_some(), |element| {
                                    element.child(
                                        div()
                                            .flex_none()
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(run_color))
                                            .child(run_text),
                                    )
                                }),
                        )
                        .when(!status_hints.is_empty(), move |element| {
                            element.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(4.))
                                    .pl(px(16.))
                                    .children(status_hints.into_iter().map(|(label, color)| {
                                        status_chip(label, color)
                                    })),
                            )
                        })
                }),
            )
        };

        let list_header = div()
            .flex_none()
            .px(px(14.))
            .pt(px(12.))
            .pb(px(6.))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(10.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("ISSUES"),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(count_text),
            );

        let publishable_total = self.publishable_numbers_for_repo().len();
        let selected_publishable = self.batch_publishable_numbers();
        let selected_closable = self.batch_closable_numbers();
        let selected_total = self.batch_selected.len();

        let batch_bar = div()
            .flex_none()
            .px(px(14.))
            .pb(px(8.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .when(publishable_total > 0 || selected_total > 0, |element| {
                element
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child(format!(
                                        "已选 {selected_total} 项 · 待发布 {publishable_total}"
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .when(publishable_total > 0, |el| {
                                        el.child(
                                            div()
                                                .id("select-all-publishable")
                                                .text_size(px(10.))
                                                .text_color(rgb(theme::ACCENT))
                                                .cursor_pointer()
                                                .child("全选待发布")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.select_all_publishable(cx)
                                                })),
                                        )
                                    })
                                    .when(selected_total > 0, |el| {
                                        el.child(
                                            div()
                                                .id("clear-batch-selection")
                                                .text_size(px(10.))
                                                .text_color(rgb(theme::TEXT_MUTED))
                                                .cursor_pointer()
                                                .child("清空")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.clear_batch_selection(cx)
                                                })),
                                        )
                                    }),
                            ),
                    )
                    .when(!selected_publishable.is_empty(), |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .id("batch-publish-button")
                                        .px(px(9.))
                                        .py(px(4.))
                                        .rounded(px(6.))
                                        .bg(rgb(theme::ACCENT_FILL))
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(theme::ON_ACCENT))
                                        .cursor_pointer()
                                        .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
                                        .child(format!("批量发布 ({})", selected_publishable.len()))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.begin_batch_publish(false, cx)
                                        })),
                                )
                                .child(
                                    div()
                                        .id("batch-publish-close-button")
                                        .px(px(9.))
                                        .py(px(4.))
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(rgb(theme::ACCENT_FILL))
                                        .bg(rgb(theme::CARD))
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(theme::ACCENT))
                                        .cursor_pointer()
                                        .hover(|style| style.bg(rgb(theme::HOVER)))
                                        .child(format!(
                                            "批量发布并关闭 ({})",
                                            selected_publishable.len()
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.begin_batch_publish(true, cx)
                                        })),
                                ),
                        )
                    })
                    .when(!selected_closable.is_empty(), |el| {
                        el.child(
                            div()
                                .id("batch-close-button")
                                .px(px(9.))
                                .py(px(4.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(rgb(theme::BORDER))
                                .bg(rgb(theme::CARD))
                                .text_size(px(11.))
                                .text_color(rgb(theme::CLOSED))
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(theme::HOVER)))
                                .child(format!("关闭所选 Issue ({})", selected_closable.len()))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.begin_batch_close(cx)
                                })),
                        )
                    })
            });

        let list = div()
            .id("issue-list")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&self.list_scroll)
            .scrollbar_width(px(8.))
            .child(list_content);

        let load_more_footer = div()
            .flex_none()
            .p(px(10.))
            .border_t_1()
            .border_color(rgb(theme::BORDER_SOFT))
            .child(
                div()
                    .id("load-more-button")
                    .w_full()
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .bg(rgb(theme::POPUP))
                    .text_size(px(12.))
                    .text_color(if self.loading_more {
                        rgb(theme::TEXT_DIM)
                    } else {
                        rgb(theme::ACCENT)
                    })
                    .when(!self.loading_more, |element| {
                        element.cursor_pointer().hover(|style| style.bg(rgb(theme::HOVER)))
                    })
                    .child(if self.loading_more {
                        "加载中…"
                    } else {
                        "加载更多"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
            );

        div()
            .w(px(330.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(theme::CARD))
            .border_r_1()
            .border_color(rgb(theme::BORDER))
            .child(header)
            .child(controls)
            .child(
                div()
                    .h(px(1.))
                    .flex_none()
                    .mx(px(14.))
                    .bg(rgb(theme::BORDER_SOFT)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(list_header)
                    .child(batch_bar)
                    .child(list)
                    .when(self.has_more || self.loading_more, |element| {
                        element.child(load_more_footer)
                    }),
            )
    }
}

/// Status hints shown on a sidebar issue row: publish lifecycle and closure.
pub(super) fn issue_status_hints(
    issue_state: &str,
    run: Option<&RunEntry>,
) -> Vec<(&'static str, u32)> {
    let mut hints = Vec::new();
    let mut closed = false;
    if let Some(entry) = run {
        if entry.publishing {
            hints.push(("发布中", theme::ACCENT));
        } else if entry.publish_error.is_some() {
            hints.push(("发布失败", theme::ERROR));
        } else if OopsHelper::run_publishable(entry) {
            hints.push(("待发布", theme::PAUSED));
        }
        if entry.publish_base.is_some()
            || entry.publish_commit.is_some()
            || entry.publish_tag.is_some()
            || entry.comment_url.is_some()
        {
            hints.push(("已合并主分支", theme::OPEN));
        }
        closed = entry.closed_at.is_some();
    }
    if closed || issue_state == "closed" {
        hints.push(("已关闭", theme::CLOSED));
    }
    hints
}
