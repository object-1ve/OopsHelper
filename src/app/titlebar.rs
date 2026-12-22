//! Custom titlebar, Winc-style window buttons and the top action bar.

use gpui::{
    App, ClickEvent, Context, Div, FontWeight, MouseButton, Stateful, Window, WindowControlArea,
    div, prelude::*, px, rgb,
};

use super::OopsHelper;
use super::runs::is_resumable;
use super::widgets::{format_duration_compact, state_dot};
use crate::forge::{Issue, Platform};
use crate::omp::RunStatus;
use crate::theme;

#[derive(Clone, Copy)]
enum WindowGlyph {
    Minimize,
    Maximize { restore: bool },
    Close,
    Settings,
}

fn window_button(
    id: &'static str,
    glyph: WindowGlyph,
    danger: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let mut button = div()
        .id(id)
        .occlude()
        .group(id)
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .text_color(rgb(theme::TEXT_MUTED))
        .cursor_pointer()
        .on_click(on_click);
    if danger {
        button = button
            .hover(|style| style.bg(rgb(theme::ERROR)).text_color(rgb(theme::ON_ACCENT)));
    } else {
        button = button
            .hover(|style| style.bg(rgb(theme::HOVER)).text_color(rgb(theme::TEXT)));
    }
    let hover_color = if danger {
        theme::ON_ACCENT
    } else {
        theme::TEXT
    };
    let icon: Div = match glyph {
        WindowGlyph::Minimize => div()
            .w(px(10.))
            .h(px(1.25))
            .rounded(px(0.625))
            .bg(rgb(theme::TEXT_MUTED))
            .group_hover(id, move |style| style.bg(rgb(hover_color))),
        WindowGlyph::Maximize { restore: false } => div()
            .size(px(10.))
            .rounded(px(1.))
            .border_1()
            .border_color(rgb(theme::TEXT_MUTED))
            .group_hover(id, move |style| style.border_color(rgb(hover_color))),
        WindowGlyph::Maximize { restore: true } => div()
            .relative()
            .size(px(10.))
            .child(
                div()
                    .absolute()
                    .right_0()
                    .top_0()
                    .size(px(7.5))
                    .rounded(px(1.))
                    .border_1()
                    .border_color(rgb(theme::TEXT_MUTED))
                    .group_hover(id, move |style| style.border_color(rgb(hover_color))),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .bottom_0()
                    .size(px(7.5))
                    .rounded(px(1.))
                    .border_1()
                    .border_color(rgb(theme::TEXT_MUTED))
                    .group_hover(id, move |style| style.border_color(rgb(hover_color))),
            ),
        WindowGlyph::Close => div()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.))
            .font_weight(FontWeight::NORMAL)
            .line_height(px(12.))
            .group_hover(id, move |style| style.text_color(rgb(hover_color)))
            .child("✕"),
        WindowGlyph::Settings => div()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(15.))
            .line_height(px(15.))
            .group_hover(id, move |style| style.text_color(rgb(hover_color)))
            .child("⚙"),
    };
    button.child(icon)
}

#[cfg(windows)]
fn toggle_maximize(window: &mut Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if !window.is_maximized() {
        window.zoom_window();
        return;
    }
    if let Ok(handle) = window.window_handle()
        && let RawWindowHandle::Win32(win32) = handle.as_raw()
    {
        unsafe extern "system" {
            fn ShowWindowAsync(hwnd: *mut core::ffi::c_void, n_cmd_show: i32) -> i32;
        }
        const SW_RESTORE: i32 = 9;
        let hwnd = win32.hwnd.get() as *mut core::ffi::c_void;
        unsafe {
            ShowWindowAsync(hwnd, SW_RESTORE);
        }
    }
}

#[cfg(not(windows))]
fn toggle_maximize(window: &mut Window) {
    window.zoom_window();
}

impl OopsHelper {
    pub(super) fn render_titlebar(&self, maximized: bool, cx: &mut Context<Self>) -> Div {
        div()
            .flex_none()
            .h(px(40.))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .bg(rgb(theme::FRAME))
            .border_b_1()
            .border_color(rgb(theme::BORDER_SOFT))
            .window_control_area(WindowControlArea::Drag)
            .when(!cfg!(target_os = "windows"), |element| {
                element.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, window, _| window.start_window_move()),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .pl(px(12.))
                    .flex_1()
                    .min_w(px(0.))
                    .child(
                        div()
                            .flex_none()
                            .size(px(18.))
                            .rounded(px(5.))
                            .bg(rgb(theme::ACCENT_FILL))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(div().size(px(7.)).rounded(px(2.)).bg(rgb(theme::ON_ACCENT))),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT))
                            .child("OopsHelper"),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child("多仓库 Issues"),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(2.))
                    .pr(px(12.))
                    .child(
                        div()
                            .relative()
                            .mr(px(6.))
                            .child(window_button(
                                "titlebar-settings",
                                WindowGlyph::Settings,
                                false,
                                cx.listener(|this, _, _, cx| this.open_settings(cx)),
                            ))
                            .when(self.update_available(), |element| {
                                element.child(
                                    div()
                                        .absolute()
                                        .top(px(4.))
                                        .right(px(4.))
                                        .size(px(7.))
                                        .rounded_full()
                                        .bg(rgb(theme::ACCENT_FILL))
                                        .border_1()
                                        .border_color(rgb(theme::FRAME)),
                                )
                            }),
                    )
                    .child(window_button(
                        "titlebar-min",
                        WindowGlyph::Minimize,
                        false,
                        cx.listener(|_, _, window, _| window.minimize_window()),
                    ))
                    .child(window_button(
                        "titlebar-max",
                        WindowGlyph::Maximize { restore: maximized },
                        false,
                        cx.listener(|_, _, window, _| toggle_maximize(window)),
                    ))
                    .child(window_button(
                        "titlebar-close",
                        WindowGlyph::Close,
                        true,
                        cx.listener(|this, _, window, cx| this.request_close(window, cx)),
                    )),
            )
    }

    pub(super) fn render_top_bar(
        &self,
        selected: Option<(&str, &Issue)>,
        cx: &mut Context<Self>,
    ) -> Div {
        let bar = div()
            .flex_none()
            .h(px(44.))
            .px(px(16.))
            .flex()
            .items_center()
            .justify_between()
            .bg(rgb(theme::FRAME))
            .border_b_1()
            .border_color(rgb(theme::BORDER));

        if let Some((repo, issue)) = selected {
            let issue_number = issue.number.clone();
            let key = (repo.to_string(), issue_number.clone());
            let run_entry = self.runs.get(&key);
            let run_status = run_entry.map(|entry| entry.status);
            let dispatch_label = match run_status {
                Some(RunStatus::Queued) => "排队中…".to_string(),
                Some(RunStatus::Running) => format!(
                    "omp 修复中 {}…",
                    format_duration_compact(
                        run_entry
                            .map(|entry| entry.total_elapsed_secs())
                            .unwrap_or(0)
                    )
                ),
                Some(status) if is_resumable(status) => "继续修复".to_string(),
                Some(_) => "重新派发".to_string(),
                None => "交给 omp 修复".to_string(),
            };
            let dispatch_disabled =
                matches!(run_status, Some(RunStatus::Queued | RunStatus::Running));
            let stop_visible =
                matches!(run_status, Some(RunStatus::Queued | RunStatus::Running));
            let dispatch_key = key.clone();
            let stop_key = key.clone();

            let mut dispatch_button = div()
                .id("dispatch-button")
                .flex_none()
                .px(px(10.))
                .py(px(5.))
                .rounded(px(6.))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD);
            if dispatch_disabled {
                dispatch_button = dispatch_button
                    .bg(rgb(theme::POPUP))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .text_color(rgb(theme::TEXT_MUTED));
            } else {
                dispatch_button = dispatch_button
                    .bg(rgb(theme::ACCENT_FILL))
                    .text_color(rgb(theme::ON_ACCENT))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
                    .on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.dispatch_issue(dispatch_key.clone(), cx)
                        }),
                    );
            }
            let dispatch_button = dispatch_button.child(dispatch_label);

            let stop_button = div()
                .id("stop-button")
                .flex_none()
                .px(px(10.))
                .py(px(5.))
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(theme::BORDER))
                .bg(rgb(theme::CARD))
                .text_size(px(12.))
                .text_color(rgb(theme::ERROR))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(theme::HOVER)))
                .child("停止")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.stop_run(stop_key.clone(), cx)
                }));

            bar.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .flex_1()
                    .min_w(px(0.))
                    .child(
                        div()
                            .flex_none()
                            .w(px(3.))
                            .h(px(16.))
                            .rounded_full()
                            .bg(rgb(theme::ACCENT)),
                    )
                    .child(state_dot(&issue.state))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child(repo.to_string()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!("#{}", issue.number)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(13.))
                            .text_color(rgb(theme::TEXT))
                            .child(issue.title.clone()),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .ml(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .when(stop_visible, |element| element.child(stop_button))
                    .child(dispatch_button)
                    .child(
                        div()
                            .id("open-on-github")
                            .flex_none()
                            .px(px(10.))
                            .py(px(5.))
                            .flex()
                            .items_center()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgb(theme::BORDER))
                            .bg(rgb(theme::CARD))
                            .text_size(px(12.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .cursor_pointer()
                            .hover(|style| {
                                style
                                    .bg(rgb(theme::HOVER))
                                    .text_color(rgb(theme::ACCENT))
                                    .border_color(rgb(theme::ACCENT_FILL))
                            })
                            .child(format!(
                                "在 {} 打开 ↗",
                                Platform::from_repo(repo).label()
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(url) = this
                                    .selected_issue()
                                    .map(|(_, issue)| issue.html_url.clone())
                                {
                                    cx.open_url(&url);
                                }
                            })),
                    ),
            )
        } else {
            bar.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w(px(0.))
                    .child(
                        div()
                            .flex_none()
                            .w(px(3.))
                            .h(px(16.))
                            .rounded_full()
                            .bg(rgb(theme::BORDER)),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("多仓库 Issues"),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(12.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child(format!("· {} 个仓库", self.repos.len())),
                    ),
            )
            .child(
                div()
                    .max_w(px(420.))
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(11.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child(self.repos.join(" · ")),
            )
        }
    }
}
