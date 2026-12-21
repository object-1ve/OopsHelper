//! In-app software update: startup auto-check, Settings → 更新 tab state,
//! download progress / cancel and quit-to-apply.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{Context, Div, FontWeight, div, prelude::*, px, relative, rgb};

use super::OopsHelper;
use crate::changelog;
use crate::theme;
use crate::updater::{self, UpdateInfo};

#[derive(Clone, Debug, Default)]
pub(super) enum UpdateStage {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(UpdateInfo),
    Downloading {
        version: String,
        downloaded: u64,
        total: u64,
    },
    Ready {
        version: String,
    },
    Failed(String),
}

impl OopsHelper {
    pub(super) fn update_available(&self) -> bool {
        matches!(self.update_stage, UpdateStage::Available(_))
    }

    /// Check the release manifest. `manual = false` is the silent startup
    /// check (failures stay hidden); manual checks always report a result.
    pub(super) fn start_update_check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if matches!(
            self.update_stage,
            UpdateStage::Checking | UpdateStage::Downloading { .. } | UpdateStage::Ready { .. }
        ) {
            return;
        }
        self.update_generation = self.update_generation.wrapping_add(1);
        let generation = self.update_generation;
        self.update_stage = UpdateStage::Checking;
        if manual {
            self.update_apply_error = None;
        }
        cx.notify();

        let url = updater::manifest_url();
        let current = changelog::current_version().to_string();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { updater::check_from_url(&url, &current) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.update_generation != generation {
                    return;
                }
                this.update_stage = match result {
                    Ok(Some(info)) => UpdateStage::Available(info),
                    Ok(None) => UpdateStage::UpToDate,
                    Err(err) => {
                        if manual {
                            UpdateStage::Failed(err)
                        } else {
                            UpdateStage::Idle
                        }
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Download the available update, verify its SHA-256 and start the MSI
    /// install helper. Progress is polled from an atomic counter while a worker
    /// thread streams the file.
    pub(super) fn start_update_download(&mut self, cx: &mut Context<Self>) {
        let UpdateStage::Available(info) = &self.update_stage else {
            return;
        };
        let info = info.clone();
        let Some(dir) = updater::update_dir() else {
            self.update_stage =
                UpdateStage::Failed("无法确定更新目录（APPDATA 未设置）".to_string());
            cx.notify();
            return;
        };
        let _ = updater::take_apply_error();
        self.update_apply_error = None;
        self.update_generation = self.update_generation.wrapping_add(1);
        let generation = self.update_generation;
        let cancel = Arc::new(AtomicBool::new(false));
        self.update_cancel = Some(cancel.clone());
        let downloaded = Arc::new(AtomicU64::new(0));
        let total = info.asset.size.unwrap_or(0);
        self.update_stage = UpdateStage::Downloading {
            version: info.version.clone(),
            downloaded: 0,
            total,
        };
        cx.notify();

        let worker_downloaded = downloaded.clone();
        let worker_cancel = cancel.clone();
        let slot: Arc<Mutex<Option<Result<PathBuf, String>>>> = Arc::new(Mutex::new(None));
        let worker_slot = slot.clone();
        let worker_info = info.clone();
        std::thread::spawn(move || {
            let result =
                updater::download_update(&worker_info, &dir, &worker_cancel, |bytes| {
                    worker_downloaded.store(bytes, Ordering::SeqCst);
                });
            if let Ok(mut guard) = worker_slot.lock() {
                *guard = Some(result);
            }
        });

        let version = info.version.clone();
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let result = slot.lock().ok().and_then(|mut guard| guard.take());
                let progressed = downloaded.load(Ordering::SeqCst);
                let outcome = this.update(cx, |this, cx| {
                    if this.update_generation != generation {
                        return Some(false);
                    }
                    match result {
                        Some(Ok(path)) => {
                            this.update_cancel = None;
                            match updater::spawn_apply(&path) {
                                Ok(()) => {
                                    this.update_stage = UpdateStage::Ready {
                                        version: version.clone(),
                                    };
                                    cx.notify();
                                    Some(this.quit_for_update(cx))
                                }
                                Err(err) => {
                                    this.update_stage = UpdateStage::Failed(err);
                                    cx.notify();
                                    Some(false)
                                }
                            }
                        }
                        Some(Err(err)) => {
                            this.update_cancel = None;
                            this.update_stage = if err == updater::CANCELLED {
                                UpdateStage::Idle
                            } else {
                                UpdateStage::Failed(err)
                            };
                            cx.notify();
                            Some(false)
                        }
                        None => {
                            if let UpdateStage::Downloading { downloaded, .. } =
                                &mut this.update_stage
                            {
                                *downloaded = progressed;
                            }
                            cx.notify();
                            None
                        }
                    }
                });
                match outcome {
                    Ok(Some(true)) => {
                        if let Some(handle) = window_handle {
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                        }
                        break;
                    }
                    Ok(Some(false)) | Err(_) => break,
                    Ok(None) => continue,
                }
            }
        })
        .detach();
    }

    /// Cancel an in-flight download; the worker stops at the next chunk and
    /// removes its partial file. Results from the cancelled worker are ignored.
    pub(super) fn cancel_update_download(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.update_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        self.update_generation = self.update_generation.wrapping_add(1);
        self.update_stage = UpdateStage::Idle;
        cx.notify();
    }

    /// Close the app so the MSI install helper can install and restart. Active
    /// omp runs are paused first; returns true when the window can close now.
    fn quit_for_update(&mut self, cx: &mut Context<Self>) -> bool {
        self.save_config(cx);
        let has_active = self.runs.values().any(|entry| entry.status.is_active())
            || !self.queue.is_empty();
        if !has_active {
            self.allow_close = true;
            self.persist_runs(true);
            return true;
        }
        self.begin_shutdown(cx);
        false
    }

    fn render_update_stage(&self, cx: &mut Context<Self>) -> Div {
        match &self.update_stage {
            UpdateStage::Idle => muted_line("尚未检查更新。启动时会自动检查，也可以点击「检查更新」。"),
            UpdateStage::Checking => muted_line("正在检查更新…"),
            UpdateStage::UpToDate => div()
                .text_size(px(12.))
                .text_color(rgb(theme::OPEN))
                .child(format!(
                    "已是最新版本（v{}）。",
                    changelog::current_version()
                )),
            UpdateStage::Failed(message) => div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme::ERROR))
                        .child("更新失败"),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(19.))
                        .text_color(rgb(theme::ERROR))
                        .child(message.clone()),
                ),
            UpdateStage::Available(info) => {
                let notes = info.notes.trim();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .p(px(14.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgb(theme::ACCENT_FILL))
                    .bg(rgb(theme::CARD))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(theme::TEXT_BRIGHT))
                                            .child(format!("发现新版本 v{}", info.version)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(rgb(theme::TEXT_DIM))
                                            .child(match &info.pub_date {
                                                Some(date) => format!(
                                                    "当前 v{} · 发布时间 {}",
                                                    changelog::current_version(),
                                                    date.get(0..10).unwrap_or(date)
                                                ),
                                                None => format!(
                                                    "当前 v{}",
                                                    changelog::current_version()
                                                ),
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("update-install-button")
                                    .flex_none()
                                    .px(px(12.))
                                    .py(px(6.))
                                    .rounded(px(6.))
                                    .bg(rgb(theme::ACCENT_FILL))
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::ON_ACCENT))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
                                    .child("立即更新")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_update_download(cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child("更新说明"),
                            )
                            .child(
                                div()
                                    .id("update-notes")
                                    .max_h(px(170.))
                                    .overflow_y_scroll()
                                    .rounded(px(6.))
                                    .bg(rgb(theme::FRAME))
                                    .px(px(10.))
                                    .py(px(8.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .when(notes.is_empty(), |element| {
                                        element.child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(rgb(theme::TEXT_DIM))
                                                .child("该版本没有提供更新说明。"),
                                        )
                                    })
                                    .children(notes.lines().map(|line| {
                                        if line.trim().is_empty() {
                                            div().h(px(4.))
                                        } else {
                                            div()
                                                .text_size(px(12.))
                                                .line_height(px(19.))
                                                .text_color(rgb(theme::TEXT))
                                                .child(line.to_string())
                                        }
                                    })),
                            ),
                    )
            }
            UpdateStage::Downloading {
                version,
                downloaded,
                total,
            } => {
                let fraction = if *total > 0 {
                    (*downloaded as f32 / *total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let percent = (fraction * 100.0).round() as u32;
                let status = if *total > 0 {
                    format!("正在下载 v{version}… {percent}%")
                } else {
                    format!(
                        "正在下载 v{version}… {:.1} MB",
                        *downloaded as f64 / (1024.0 * 1024.0)
                    )
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(14.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .bg(rgb(theme::CARD))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::TEXT_BRIGHT))
                                    .child(status),
                            )
                            .child(
                                div()
                                    .id("update-cancel-button")
                                    .flex_none()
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
                                    .child("中断更新")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_update_download(cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(8.))
                            .rounded_full()
                            .bg(rgb(theme::FRAME))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(fraction))
                                    .rounded_full()
                                    .bg(rgb(theme::ACCENT_FILL)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child("下载完成后会自动校验 SHA-256，退出应用并安装新版本。"),
                    )
            }
            UpdateStage::Ready { version } => div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme::OPEN))
                        .child(format!("v{version} 已下载并校验通过")),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child("正在退出应用并安装新版本…"),
                ),
        }
    }

    /// Settings → 更新 tab content.
    pub(super) fn render_settings_update_tab(&self, cx: &mut Context<Self>) -> Div {
        let busy = matches!(
            self.update_stage,
            UpdateStage::Checking | UpdateStage::Downloading { .. } | UpdateStage::Ready { .. }
        );
        let mut check_button = div()
            .id("update-check-button")
            .flex_none()
            .px(px(12.))
            .py(px(6.))
            .rounded(px(6.))
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD);
        if busy {
            check_button = check_button
                .bg(rgb(theme::CARD))
                .border_1()
                .border_color(rgb(theme::BORDER))
                .text_color(rgb(theme::TEXT_MUTED));
        } else {
            check_button = check_button
                .bg(rgb(theme::ACCENT_FILL))
                .text_color(rgb(theme::ON_ACCENT))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
                .on_click(cx.listener(|this, _, _, cx| this.start_update_check(true, cx)));
        }
        let check_label = if matches!(self.update_stage, UpdateStage::Checking) {
            "检查中…"
        } else {
            "检查更新"
        };

        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::TEXT_BRIGHT))
                                    .child(format!(
                                        "OopsHelper v{}",
                                        changelog::current_version()
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme::TEXT_DIM))
                                    .child("从 GitHub Releases 检查并安装新版本"),
                            ),
                    )
                    .child(check_button.child(check_label)),
            )
            .child(self.render_update_stage(cx))
            .when(self.update_apply_error.is_some(), |element| {
                element.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .p(px(10.))
                        .rounded(px(6.))
                        .bg(rgb(theme::FRAME))
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::ERROR))
                                .child("上次更新安装失败"),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .line_height(px(17.))
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(self.update_apply_error.clone().unwrap_or_default()),
                        ),
                )
            })
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(px(18.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child("更新包来自本仓库的 GitHub Release，下载后会校验 SHA-256；安装时应用会先暂停正在运行的 omp 任务并重启。"),
            )
    }
}

fn muted_line(text: &'static str) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(19.))
        .text_color(rgb(theme::TEXT_MUTED))
        .child(text)
}
