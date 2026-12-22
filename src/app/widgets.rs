//! Small shared UI and pure helper functions for the app views.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, Div, FontWeight, SharedString, bounce, div, ease_in_out, prelude::*,
    px, rgb, rgba,
};

use crate::forge::Issue;
use crate::omp::RunStatus;
use crate::theme;

pub(super) fn now_hms() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

pub(super) fn short_date(iso: &str) -> String {
    match iso.get(0..10) {
        Some(date) if date.len() == 10 => date.to_string(),
        _ => iso.to_string(),
    }
}

pub(super) fn short_hash(hash: &str) -> String {
    hash.chars().take(7).collect()
}

/// Human-readable duration: `42 秒`, `1 分 05 秒`, `1 小时 02 分 03 秒`.
pub(super) fn format_duration(secs: u64) -> String {
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    if hours > 0 {
        format!("{hours} 小时 {minutes:02} 分 {seconds:02} 秒")
    } else if minutes > 0 {
        format!("{minutes} 分 {seconds:02} 秒")
    } else {
        format!("{seconds} 秒")
    }
}

/// Compact duration for dense rows: `42秒`, `1分05秒`, `1时02分`.
pub(super) fn format_duration_compact(secs: u64) -> String {
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    if hours > 0 {
        format!("{hours}时{minutes:02}分")
    } else if minutes > 0 {
        format!("{minutes}分{seconds:02}秒")
    } else {
        format!("{seconds}秒")
    }
}

pub(super) fn run_status_style(status: RunStatus) -> (&'static str, u32) {
    match status {
        RunStatus::Queued => ("排队中", theme::TEXT_MUTED),
        RunStatus::Running => ("omp 修复中", theme::ACCENT),
        RunStatus::Paused => ("已暂停 · 可继续", theme::PAUSED),
        RunStatus::Done => ("已修复", theme::OPEN),
        RunStatus::Failed => ("修复失败", theme::ERROR),
        RunStatus::Stopped => ("已停止 · 可继续", theme::TEXT_MUTED),
    }
}

pub(super) fn parse_hex_color(hex: &str) -> u32 {
    u32::from_str_radix(hex.trim().trim_start_matches('#'), 16)
        .ok()
        .filter(|value| *value <= 0xFF_FFFF)
        .unwrap_or(theme::TEXT_DIM)
}

pub(super) fn readable_label_color(hex: u32) -> u32 {
    let r = ((hex >> 16) & 0xFF) as f32;
    let g = ((hex >> 8) & 0xFF) as f32;
    let b = (hex & 0xFF) as f32;
    let luminance = (0.299 * r + 0.587 * g + 0.114 * b) / 255.0;
    if luminance <= 0.58 {
        return hex;
    }
    // Darken light GitHub label colors so they stay legible on the light surface.
    let mix = |channel: f32| -> u32 {
        (channel * 0.52).round().clamp(0.0, 255.0) as u32
    };
    (mix(r) << 16) | (mix(g) << 8) | mix(b)
}

pub(super) fn issue_matches(issue: &Issue, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    if issue.title.to_lowercase().contains(query) {
        return true;
    }
    let number = issue.number.as_str().to_lowercase();
    if number.contains(query) || format!("#{number}").contains(query) {
        return true;
    }
    if issue
        .user
        .as_ref()
        .is_some_and(|user| user.login.to_lowercase().contains(query))
    {
        return true;
    }
    issue
        .labels
        .iter()
        .any(|label| label.name.to_lowercase().contains(query))
}

pub(super) fn field_label(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme::TEXT_MUTED))
        .child(text.into())
}

pub(super) fn state_dot(state: &str) -> Div {
    let color = if state == "open" {
        theme::OPEN
    } else {
        theme::CLOSED
    };
    div()
        .flex_none()
        .size(px(9.))
        .rounded_full()
        .border_1()
        .border_color(rgb(color))
        .flex()
        .items_center()
        .justify_center()
        .child(div().size(px(3.)).rounded_full().bg(rgb(color)))
}

/// Subtle black↔white breathing dot shown in the status bar to signal the app
/// is alive. The border keeps the white phase visible on the light surface.
pub(super) fn breathing_dot() -> impl IntoElement {
    const DARK: u32 = theme::TEXT;
    const LIGHT: u32 = 0xFFFFFF;
    let mix = move |t: f32, shift: u32| {
        let from = ((DARK >> shift) & 0xFF) as f32;
        let to = ((LIGHT >> shift) & 0xFF) as f32;
        ((from + (to - from) * t).round() as u32) << shift
    };
    div()
        .flex_none()
        .size(px(7.))
        .rounded_full()
        .border_1()
        .border_color(rgb(theme::BORDER))
        .bg(rgb(DARK))
        .with_animation(
            "status-breathing-dot",
            Animation::new(Duration::from_millis(2200))
                .repeat()
                .with_easing(bounce(ease_in_out)),
            move |dot, delta| {
                let color = mix(delta, 16) | mix(delta, 8) | mix(delta, 0);
                dot.bg(rgb(color))
            },
        )
}

/// Compact colored status tag used in dense lists (sidebar issue rows).
pub(super) fn status_chip(label: &'static str, color: u32) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(rgba((color << 8) | 0x1F))
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .child(label)
}

pub(super) fn state_badge(state: &str) -> Div {
    let (label, color) = if state == "open" {
        ("Open", theme::OPEN)
    } else {
        ("Closed", theme::CLOSED)
    };
    div()
        .flex()
        .items_center()
        .gap(px(5.))
        .px(px(8.))
        .py(px(2.))
        .rounded_full()
        .bg(rgba((color << 8) | 0x22))
        .border_1()
        .border_color(rgba((color << 8) | 0x55))
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .child(state_dot(state))
        .child(label)
}
