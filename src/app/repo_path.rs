//! On-demand local repo path prompt: manual input or native directory picker.

use gpui::{
    Context, Div, FontWeight, MouseButton, PathPromptOptions, div, prelude::*, px, rgb, rgba,
};

use super::persistence::{set_repo_dir, validate_local_repo};
use super::widgets::field_label;
use super::{OopsHelper, RepoPathAction};
use crate::theme;

impl OopsHelper {
    /// Open the modal for `repo` and remember which action to resume on save.
    pub(super) fn open_repo_path_prompt(
        &mut self,
        repo: &str,
        action: RepoPathAction,
        cx: &mut Context<Self>,
    ) {
        let current = self.repo_dirs.get(repo).cloned().unwrap_or_default();
        if self.repo_path_input.read(cx).content() != current {
            self.repo_path_input
                .update(cx, |input, cx| input.set_content(current, cx));
        }
        self.repo_path_prompt = Some(super::RepoPathPrompt {
            repo: repo.to_string(),
            action,
            error: None,
            picking: false,
        });
        cx.notify();
    }

    pub(super) fn close_repo_path_prompt(&mut self, cx: &mut Context<Self>) {
        if self.repo_path_prompt.take().is_some() {
            cx.notify();
        }
    }

    /// Open the platform directory picker and fill the modal input with the
    /// selected directory (then validate and continue automatically).
    pub(super) fn pick_repo_path_directory(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.repo_path_prompt.as_mut() else {
            return;
        };
        if prompt.picking {
            return;
        }
        prompt.picking = true;
        prompt.error = None;
        cx.notify();

        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择本地仓库目录".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |this, cx| {
                if this.repo_path_prompt.is_none() {
                    return;
                }
                if let Some(prompt) = this.repo_path_prompt.as_mut() {
                    prompt.picking = false;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            let text = path.to_string_lossy().into_owned();
                            this.repo_path_input
                                .update(cx, |input, cx| input.set_content(text, cx));
                            this.confirm_repo_path_prompt(cx);
                            return;
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(err)) => {
                        if let Some(prompt) = this.repo_path_prompt.as_mut() {
                            prompt.error = Some(format!("打开目录选择器失败：{err}"));
                        }
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Validate the typed/selected path, persist it for the repo and resume the
    /// pending action (dispatch / resume / publish).
    pub(super) fn confirm_repo_path_prompt(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.repo_path_prompt.clone() else {
            return;
        };
        let raw = self.repo_path_input.read(cx).content().trim().to_string();
        let path = match validate_local_repo(&raw) {
            Ok(path) => path,
            Err(message) => {
                if let Some(prompt) = self.repo_path_prompt.as_mut() {
                    prompt.error = Some(message);
                }
                cx.notify();
                return;
            }
        };
        let dir = path.to_string_lossy().into_owned();
        set_repo_dir(&mut self.repo_dirs, &prompt.repo, &dir);
        // Keep run snapshots and the Settings input consistent with the new path.
        for ((run_repo, _), entry) in self.runs.iter_mut() {
            if run_repo == &prompt.repo {
                entry.repo_dir = path.clone();
            }
        }
        if let Some(input) = self
            .settings_dir_inputs
            .get(&prompt.repo)
            .map(|(input, _)| input.clone())
        {
            if input.read(cx).content() != dir {
                input.update(cx, |input, cx| input.set_content(dir, cx));
            }
        }
        self.repo_path_prompt = None;
        self.save_config(cx);
        match prompt.action {
            RepoPathAction::Dispatch { key } => self.dispatch_issue(key, cx),
            RepoPathAction::Resume { key } => self.resume_issue(key, cx),
            RepoPathAction::Publish { key, close } => self.begin_publish(key, close, cx),
            RepoPathAction::BatchPublish { close } => self.begin_batch_publish(close, cx),
            RepoPathAction::AutoDispatch => self.auto_dispatch_pending(cx),
        }
        cx.notify();
    }

    pub(super) fn render_repo_path_prompt(&self, cx: &mut Context<Self>) -> Div {
        let Some(prompt) = self.repo_path_prompt.as_ref() else {
            return div();
        };
        let title = match prompt.action {
            RepoPathAction::Dispatch { .. } => "配置本地仓库路径以开始修复",
            RepoPathAction::Resume { .. } => "配置本地仓库路径以继续修复",
            RepoPathAction::Publish { .. } | RepoPathAction::BatchPublish { .. } => {
                "配置本地仓库路径以发布"
            }
            RepoPathAction::AutoDispatch => "配置本地仓库路径以自动派发",
        };
        let picking = prompt.picking;

        let pick_button = div()
            .id("repo-path-pick-button")
            .flex_none()
            .px(px(12.))
            .py(px(7.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(theme::BORDER))
            .bg(rgb(theme::CARD))
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(if picking {
                theme::TEXT_DIM
            } else {
                theme::ACCENT
            }))
            .when(!picking, |element| {
                element
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(theme::HOVER)))
                    .on_click(cx.listener(|this, _, _, cx| this.pick_repo_path_directory(cx)))
            })
            .child(if picking { "选择中…" } else { "选择目录…" });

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
                cx.listener(|this, _, _, cx| this.close_repo_path_prompt(cx)),
            )
            .child(
                div()
                    .w(px(560.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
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
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(px(6.))
                            .bg(rgb(theme::SELECTION))
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ACCENT))
                            .child(prompt.repo.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(19.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!(
                                "仓库 {} 尚未配置有效的本地 Git 仓库路径。请输入仓库根目录（包含 .git），或点击「选择目录…」从本地选择。",
                                prompt.repo
                            )),
                    )
                    .child(field_label("本地仓库路径（Git 仓库根目录）"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .child(self.repo_path_input.clone()),
                            )
                            .child(pick_button),
                    )
                    .when(prompt.error.is_some(), |element| {
                        element.child(
                            div()
                                .text_size(px(11.))
                                .line_height(px(17.))
                                .text_color(rgb(theme::ERROR))
                                .child(prompt.error.clone().unwrap_or_default()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("repo-path-cancel-button")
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
                                        this.close_repo_path_prompt(cx)
                                    })),
                            )
                            .child(
                                div()
                                    .id("repo-path-confirm-button")
                                    .px(px(12.))
                                    .py(px(6.))
                                    .rounded(px(6.))
                                    .bg(rgb(theme::ACCENT_FILL))
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::ON_ACCENT))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
                                    .child("保存并继续")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.confirm_repo_path_prompt(cx)
                                    })),
                            ),
                    ),
            )
    }
}
