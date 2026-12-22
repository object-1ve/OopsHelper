#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod changelog;
mod forge;
mod input;
mod omp;
mod publish;
mod theme;
mod updater;

/// OopsHelper logo, embedded so the single executable ships with its icon.
pub(crate) const LOGO_SVG: &[u8] = include_bytes!("../assets/logo.svg");

use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_platform::application;

fn main() {
    // Swap-helper mode launched by a downloaded update: wait for the old
    // process, replace its executable and restart it, then exit.
    if let Some(args) = updater::parse_apply_args(std::env::args()) {
        if let Err(err) = updater::apply_update(&args) {
            updater::record_apply_error(&err);
        }
        return;
    }
    // Remove staged files from a completed update.
    updater::cleanup_update_dir();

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
                view.update(cx, |this, cx| {
                    this.set_window_active(window.is_window_active(), cx);
                    cx.observe_window_bounds(window, |_, _, cx| cx.notify())
                        .detach();
                    cx.observe_window_activation(window, |this, window, cx| {
                        this.set_window_active(window.is_window_active(), cx);
                    })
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
