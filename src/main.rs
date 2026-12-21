#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod changelog;
mod github;
mod input;
mod omp;
mod publish;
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
            |window, cx| {
                let handle = window.window_handle();
                let view = cx.new(move |cx| {
                    let mut this = app::OopsHelper::new(cx);
                    this.set_window_handle(handle);
                    this
                });
                view.update(cx, |_, cx| {
                    cx.observe_window_bounds(window, |_, _, cx| cx.notify())
                        .detach();
                });
                let entity = view.clone();
                window.on_window_should_close(cx, move |_window, cx| {
                    entity.update(cx, |this, cx| this.request_should_close(cx))
                });
                view
            },
        )
        .detach_and_log_err(cx);

        cx.activate(true);
    });
}
