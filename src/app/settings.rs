//! Settings modal: GitHub token persistence (stored in config.json).

use gpui::{Context, Div, FontWeight, MouseButton, div, prelude::*, px, rgb, rgba};

use super::OopsHelper;
use super::persistence::config_path;
use crate::theme;

impl OopsHelper {
    pub(super) fn open_settings(&mut self, cx: &mut Context<Self>) {
        let current = self.saved_token.clone().unwrap_or_default();
        self.token_input
            .update(cx, |input, cx| input.set_content(current, cx));
        self.settings_open = true;
        cx.notify();
    }

    pub(super) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if !self.settings_open {
            return;
        }
        self.settings_open = false;
        let current = self.saved_token.clone().unwrap_or_default();
        self.token_input
            .update(cx, |input, cx| input.set_content(current, cx));
        cx.notify();
    }

    pub(super) fn save_settings(&mut self, cx: &mut Context<Self>) {
        let raw = self.token_input.read(cx).content().trim().to_string();
        self.saved_token = (!raw.is_empty()).then_some(raw);
        self.save_config(cx);
        self.settings_open = false;
        cx.notify();
    }

    pub(super) fn render_settings(&self, cx: &mut Context<Self>) -> Div {
        let env_hint = if self.env_token.is_some() {
            "已检测到环境变量 GITHUB_TOKEN；此处留空时使用环境变量。"
        } else {
            "留空时回退到环境变量 GITHUB_TOKEN。"
        };
        let config_hint = config_path()
            .map(|path| format!("保存位置：{}", path.to_string_lossy()))
            .unwrap_or_else(|| "无法确定配置目录".to_string());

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
                cx.listener(|this, _, _, cx| this.close_settings(cx)),
            )
            .child(
                div()
                    .w(px(460.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .p(px(20.))
                    .rounded(px(10.))
                    .bg(rgb(theme::POPUP))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::TEXT_BRIGHT))
                                    .child("设置"),
                            )
                            .child(
                                div()
                                    .id("settings-close-icon")
                                    .size(px(26.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(6.))
                                    .text_size(px(13.))
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .cursor_pointer()
                                    .hover(|style| {
                                        style.bg(rgb(theme::HOVER)).text_color(rgb(theme::TEXT))
                                    })
                                    .child("✕")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_settings(cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("GITHUB TOKEN"),
                    )
                    .child(self.token_input.clone())
                    .child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(17.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child("用于拉取 issue、发布回复和关闭 issue。Token 以明文保存在本机配置文件；留空时使用环境变量 GITHUB_TOKEN。"),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(17.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child(env_hint),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child(config_hint),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("settings-cancel-button")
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
                                        this.close_settings(cx)
                                    })),
                            )
                            .child(
                                div()
                                    .id("settings-save-button")
                                    .px(px(12.))
                                    .py(px(6.))
                                    .rounded(px(6.))
                                    .bg(rgb(theme::ACCENT_FILL))
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::ON_ACCENT))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
                                    .child("保存")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.save_settings(cx)
                                    })),
                            ),
                    ),
            )
    }
}
