#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod github;
mod input;
mod omp;
mod theme;

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;

fn main() {
    application().run(|cx: &mut App| {
        cx.bind_keys(input::key_bindings());

        let bounds = Bounds::centered(None, size(px(1200.), px(780.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("OopsHelper".into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                window_min_size: Some(size(px(900.), px(560.))),
                ..Default::default()
            },
            |_window, cx| cx.new(app::OopsHelper::new),
        )
        .detach_and_log_err(cx);

        cx.activate(true);
    });
}
