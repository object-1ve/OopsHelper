//! Transient bottom message (toast) component.

use std::time::{Duration, Instant};

use gpui::{Context, Div, FontWeight, div, prelude::*, px, rgb};

use super::OopsHelper;
use crate::theme;

const MESSAGE_DURATION: Duration = Duration::from_secs(3);

/// A transient info message rendered at the bottom of the window.
pub(super) struct Message {
    text: String,
    shown_at: Instant,
}

impl OopsHelper {
    /// Show `text` in the bottom message component and clear it after 3 seconds.
    pub(super) fn show_message(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let shown_at = Instant::now();
        self.message = Some(Message {
            text: text.into(),
            shown_at,
        });
        cx.notify();

        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MESSAGE_DURATION).await;
            let _ = this.update(cx, |this, cx| {
                let current = this
                    .message
                    .as_ref()
                    .is_some_and(|message| message.shown_at == shown_at);
                if current {
                    this.message = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn render_message(&self) -> Option<Div> {
        let message = self.message.as_ref()?;
        Some(
            div()
                .absolute()
                .bottom(px(40.))
                .left_0()
                .w_full()
                .flex()
                .justify_center()
                .child(
                    div()
                        .px(px(16.))
                        .py(px(8.))
                        .rounded_full()
                        .bg(rgb(theme::TEXT_BRIGHT))
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(theme::ON_ACCENT))
                        .child(message.text.clone()),
                ),
        )
    }
}
