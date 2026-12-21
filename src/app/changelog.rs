//! Changelog overlay: renders the bundled `CHANGELOG.md` in the style of
//! Winc's release notes / Magpie's "What's new" dialog. Opened from Settings.

use std::ops::Range;

use gpui::{
    Context, Div, ElementId, FontWeight, HighlightStyle, InteractiveText, MouseButton, SharedString,
    StyledText, UnderlineStyle, div, point, prelude::*, px, relative, rgb, rgba,
};

use super::OopsHelper;
use crate::changelog::{self, Inline, Release};
use crate::theme;

impl OopsHelper {
    /// Open the changelog overlay (closing Settings first, like Winc's
    /// settings row for release notes).
    pub(super) fn open_changelog(&mut self, cx: &mut Context<Self>) {
        self.settings_open = false;
        self.changelog_open = true;
        self.changelog_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    pub(super) fn close_changelog(&mut self, cx: &mut Context<Self>) {
        if !self.changelog_open {
            return;
        }
        self.changelog_open = false;
        cx.notify();
    }

    fn toggle_changelog_release(&mut self, version: &str, cx: &mut Context<Self>) {
        if !self.changelog_collapsed.insert(version.to_string()) {
            self.changelog_collapsed.remove(version);
        }
        cx.notify();
    }

    /// Render one bullet: plain text plus highlights for bold / inline code /
    /// links. Links are clickable ranges handled by `InteractiveText`.
    fn render_changelog_item(&self, item: &str, id: u64) -> Div {
        let segments = changelog::parse_inline(item);
        let mut text = String::new();
        let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        let mut code_fonts: Vec<(Range<usize>, SharedString)> = Vec::new();
        let mut link_ranges: Vec<Range<usize>> = Vec::new();
        let mut link_urls: Vec<String> = Vec::new();

        for segment in segments {
            let start = text.len();
            match segment {
                Inline::Text(value) => text.push_str(&value),
                Inline::Bold(value) => {
                    text.push_str(&value);
                    highlights.push((
                        start..text.len(),
                        HighlightStyle {
                            color: Some(rgb(theme::TEXT_BRIGHT).into()),
                            font_weight: Some(FontWeight::SEMIBOLD),
                            ..Default::default()
                        },
                    ));
                }
                Inline::Code(value) => {
                    text.push_str(&value);
                    let end = text.len();
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            color: Some(rgb(theme::TEXT).into()),
                            background_color: Some(rgb(theme::HOVER).into()),
                            ..Default::default()
                        },
                    ));
                    code_fonts.push((start..end, SharedString::from("Consolas")));
                }
                Inline::Link { text: label, url } => {
                    text.push_str(&label);
                    let end = text.len();
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            color: Some(rgb(theme::ACCENT).into()),
                            underline: Some(UnderlineStyle {
                                thickness: px(1.),
                                color: Some(rgb(theme::ACCENT).into()),
                                wavy: false,
                            }),
                            ..Default::default()
                        },
                    ));
                    link_ranges.push(start..end);
                    link_urls.push(url);
                }
            }
        }

        let styled = StyledText::new(text)
            .with_highlights(highlights)
            .with_font_family_overrides(code_fonts);
        let interactive = InteractiveText::new(
            ElementId::NamedInteger("changelog-item".into(), id),
            styled,
        )
        .on_click(link_ranges, move |index, _window, cx| {
            if let Some(url) = link_urls.get(index) {
                cx.open_url(url);
            }
        });

        div()
            .flex()
            .items_start()
            .gap(px(8.))
            .child(
                div()
                    .flex_none()
                    .text_size(px(13.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child("•"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(13.))
                    .line_height(px(22.))
                    .text_color(rgb(theme::TEXT))
                    .child(interactive),
            )
    }

    fn render_changelog_release(
        &self,
        release: &Release,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let version = release.version.clone();
        let collapsed = self.changelog_collapsed.contains(&version);
        let is_current = version == changelog::current_version();
        let header_text = match &release.date {
            Some(date) => format!("{} · {}", release.version, date),
            None => release.version.clone(),
        };

        let mut container = div().flex().flex_col().gap(px(10.)).child(
            div()
                .id(("changelog-release", index))
                .flex()
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .child(
                    div()
                        .flex_none()
                        .w(px(12.))
                        .text_size(px(12.))
                        .text_color(rgb(theme::TEXT_DIM))
                        .child(if collapsed { "▸" } else { "▾" }),
                )
                .child(
                    div()
                        .text_size(px(20.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(theme::TEXT_BRIGHT))
                        .child(header_text),
                )
                .when(is_current, |element| {
                    element.child(
                        div()
                            .px(px(7.))
                            .py(px(1.))
                            .rounded_full()
                            .bg(rgb(theme::SELECTION))
                            .text_size(px(10.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ACCENT))
                            .child("当前版本"),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_changelog_release(&version, cx)
                })),
        );
        container = container.child(div().h(px(1.)).w_full().bg(rgb(theme::BORDER)));

        if collapsed {
            return container;
        }

        let mut item_index: u64 = 0;
        for section in &release.sections {
            let mut block = div().flex().flex_col().gap(px(6.));
            if !section.heading.is_empty() {
                block = block.child(
                    div()
                        .text_size(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme::TEXT_BRIGHT))
                        .child(section.heading.clone()),
                );
            }
            for item in &section.items {
                let id = (index as u64) * 10_000 + item_index;
                item_index += 1;
                block = block.child(self.render_changelog_item(item, id));
            }
            container = container.child(block);
        }
        container
    }

    /// Changelog overlay: backdrop + centered scrollable card.
    pub(super) fn render_changelog(&self, cx: &mut Context<Self>) -> Div {
        let releases = changelog::releases();
        let current = changelog::current_version();

        let content = div()
            .id("changelog-scroll")
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.changelog_scroll)
            .scrollbar_width(px(8.))
            .px(px(30.))
            .py(px(20.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(22.))
                    .children(releases.iter().enumerate().map(|(index, release)| {
                        self.render_changelog_release(release, index, cx)
                    })),
            );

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
                cx.listener(|this, _, _, cx| this.close_changelog(cx)),
            )
            .child(
                div()
                    .w(px(820.))
                    .h(relative(0.86))
                    .flex()
                    .flex_col()
                    .rounded(px(10.))
                    .bg(rgb(theme::POPUP))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px(px(24.))
                            .py(px(16.))
                            .border_b_1()
                            .border_color(rgb(theme::BORDER_SOFT))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .text_size(px(16.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(theme::TEXT_BRIGHT))
                                            .child("更新日志"),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded(px(4.))
                                            .bg(rgb(theme::FRAME))
                                            .text_size(px(11.))
                                            .text_color(rgb(theme::TEXT_MUTED))
                                            .child(format!("v{current}")),
                                    ),
                            )
                            .child(
                                div()
                                    .id("changelog-close-button")
                                    .size(px(28.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(6.))
                                    .text_size(px(14.))
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .cursor_pointer()
                                    .hover(|style| {
                                        style.bg(rgb(theme::HOVER)).text_color(rgb(theme::TEXT))
                                    })
                                    .child("✕")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_changelog(cx)
                                    })),
                            ),
                    )
                    .child(content),
            )
    }
}
