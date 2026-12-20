use std::path::PathBuf;

use gpui::{
    App, ClickEvent, Context, Div, Entity, FontWeight, MouseButton, ScrollHandle, Stateful, Window,
    WindowControlArea, div, point, prelude::*, px, rgb, rgba,
};
use serde::{Deserialize, Serialize};

use crate::github::{self, FetchResult, Issue};
use crate::input::TextInput;
use crate::theme;

const PAGE_SIZE: u32 = 50;
const DEFAULT_REPO: &str = "zed-industries/zed";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StateFilter {
    Open,
    Closed,
    All,
}

impl StateFilter {
    const ALL: [StateFilter; 3] = [StateFilter::Open, StateFilter::Closed, StateFilter::All];

    fn query(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::All => "all",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Closed => "Closed",
            Self::All => "All",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Open => 0,
            Self::Closed => 1,
            Self::All => 2,
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct SavedConfig {
    repo: Option<String>,
    state: Option<String>,
}

fn config_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|dir| dir.join("OopsHelper").join("config.json"))
}

fn load_config() -> SavedConfig {
    let Some(path) = config_path() else {
        return SavedConfig::default();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn now_hms() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

fn short_date(iso: &str) -> String {
    match iso.get(0..10) {
        Some(date) if date.len() == 10 => date.to_string(),
        _ => iso.to_string(),
    }
}

fn parse_hex_color(hex: &str) -> u32 {
    u32::from_str_radix(hex.trim().trim_start_matches('#'), 16)
        .ok()
        .filter(|value| *value <= 0xFF_FFFF)
        .unwrap_or(theme::TEXT_DIM)
}

fn readable_label_color(hex: u32) -> u32 {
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

fn issue_matches(issue: &Issue, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    if issue.title.to_lowercase().contains(query) {
        return true;
    }
    if issue.number.to_string().contains(query) || format!("#{}", issue.number).contains(query) {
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

fn field_label(text: &'static str) -> Div {
    div()
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme::TEXT_MUTED))
        .child(text)
}

fn state_dot(state: &str) -> Div {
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

fn state_badge(state: &str) -> Div {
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

fn window_button(
    id: &'static str,
    glyph: &'static str,
    area: WindowControlArea,
    danger: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .occlude()
        .window_control_area(area)
        .w(px(42.))
        .h(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(theme::TEXT_MUTED))
        .cursor_pointer()
        .hover(move |style| {
            if danger {
                style.bg(rgb(theme::ERROR)).text_color(rgb(theme::ON_ACCENT))
            } else {
                style.bg(rgb(theme::HOVER)).text_color(rgb(theme::TEXT))
            }
        })
        .active(|style| style.opacity(0.72))
        .on_click(on_click)
        .child(glyph)
}

pub struct OopsHelper {
    repo_input: Entity<TextInput>,
    token_input: Entity<TextInput>,
    filter_input: Entity<TextInput>,
    env_token: Option<String>,

    state_filter: StateFilter,
    repo: String,
    issues: Vec<Issue>,
    selected_id: Option<u64>,

    loading: bool,
    loading_more: bool,
    error: Option<String>,
    has_more: bool,
    page: u32,
    rate: Option<(u32, u32)>,
    last_loaded: Option<String>,

    list_scroll: ScrollHandle,
    detail_scroll: ScrollHandle,
}

impl OopsHelper {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let saved = load_config();
        let repo = saved
            .repo
            .filter(|repo| github::normalize_repo(repo).is_some())
            .unwrap_or_else(|| DEFAULT_REPO.to_string());
        let state_filter = match saved.state.as_deref() {
            Some("closed") => StateFilter::Closed,
            Some("all") => StateFilter::All,
            _ => StateFilter::Open,
        };
        let env_token = std::env::var("GITHUB_TOKEN")
            .ok()
            .map(|token| token.trim().to_string())
            .filter(|token| !token.is_empty());

        let repo_input = cx.new(|cx| {
            TextInput::new("owner/repo，如 zed-industries/zed", repo.clone(), cx)
        });
        let token_input = cx.new(|cx| {
            TextInput::new_secret("可选 · 仅本次会话 · 提高限流配额", "", cx)
        });
        let filter_input =
            cx.new(|cx| TextInput::new("筛选标题 / 编号 / 作者 / 标签", "", cx));
        cx.observe(&filter_input, |_, _, cx| cx.notify()).detach();

        let mut this = Self {
            repo_input,
            token_input,
            filter_input,
            env_token,
            state_filter,
            repo,
            issues: Vec::new(),
            selected_id: None,
            loading: false,
            loading_more: false,
            error: None,
            has_more: false,
            page: 1,
            rate: None,
            last_loaded: None,
            list_scroll: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
        };
        this.refresh(cx);
        this
    }

    fn selected_issue(&self) -> Option<&Issue> {
        let id = self.selected_id?;
        self.issues.iter().find(|issue| issue.id == id)
    }

    fn current_token(&self, cx: &mut Context<Self>) -> Option<String> {
        let token = self.token_input.read(cx).content().trim().to_string();
        if token.is_empty() {
            self.env_token.clone()
        } else {
            Some(token)
        }
    }

    fn apply_rate(&mut self, data: &FetchResult) {
        if let (Some(remaining), Some(limit)) = (data.rate_remaining, data.rate_limit) {
            self.rate = Some((remaining, limit));
        }
    }

    fn save_config(&self, cx: &mut Context<Self>) {
        let Some(path) = config_path() else {
            return;
        };
        let state_filter = self.state_filter;
        let _ = state_filter;
        let config = SavedConfig {
            repo: Some(self.repo.clone()),
            state: Some(self.state_filter.query().to_string()),
        };
        let _ = cx;
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&config) {
            let _ = std::fs::write(path, text);
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }

        let raw_repo = self.repo_input.read(cx).content().to_string();
        let Some(repo) = github::normalize_repo(&raw_repo) else {
            self.error = Some("请输入合法仓库，例如 owner/repo".to_string());
            cx.notify();
            return;
        };
        if raw_repo.trim() != repo {
            self.repo_input
                .update(cx, |input, cx| input.set_content(repo.clone(), cx));
        }

        let state = self.state_filter.query().to_string();
        let token = self.current_token(cx);

        self.repo = repo.clone();
        self.issues.clear();
        self.selected_id = None;
        self.error = None;
        self.loading = true;
        self.loading_more = false;
        self.has_more = false;
        self.page = 1;
        self.rate = None;
        self.list_scroll.set_offset(point(px(0.), px(0.)));
        self.detail_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();

        let repo_for_task = repo.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    github::fetch_issues(&repo_for_task, &state, 1, PAGE_SIZE, token.as_deref())
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok(data) => {
                        this.apply_rate(&data);
                        this.has_more = data.has_more;
                        this.page = 1;
                        this.issues = data.issues;
                        this.error = None;
                        if !this
                            .issues
                            .iter()
                            .any(|issue| Some(issue.id) == this.selected_id)
                        {
                            this.selected_id = this.issues.first().map(|issue| issue.id);
                        }
                        this.last_loaded = Some(now_hms());
                        this.save_config(cx);
                    }
                    Err(err) => {
                        this.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.loading_more || !self.has_more || self.repo.is_empty() {
            return;
        }
        let Some(repo) = github::normalize_repo(&self.repo) else {
            return;
        };
        let state = self.state_filter.query().to_string();
        let token = self.current_token(cx);
        let next_page = self.page + 1;

        self.loading_more = true;
        self.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    github::fetch_issues(&repo, &state, next_page, PAGE_SIZE, token.as_deref())
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.loading_more = false;
                match result {
                    Ok(data) => {
                        this.apply_rate(&data);
                        this.has_more = data.has_more;
                        this.page = next_page;
                        for issue in data.issues {
                            if !this.issues.iter().any(|existing| existing.id == issue.id) {
                                this.issues.push(issue);
                            }
                        }
                        this.last_loaded = Some(now_hms());
                    }
                    Err(err) => {
                        this.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_state_filter(&mut self, filter: StateFilter, cx: &mut Context<Self>) {
        if self.state_filter == filter {
            return;
        }
        self.state_filter = filter;
        self.save_config(cx);
        self.refresh(cx);
    }

    fn select_issue(&mut self, id: u64, cx: &mut Context<Self>) {
        self.selected_id = Some(id);
        self.detail_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn visible_issues<'a>(&'a self, cx: &mut Context<Self>) -> Vec<&'a Issue> {
        let query = self.filter_input.read(cx).content().trim().to_lowercase();
        self.issues
            .iter()
            .filter(|issue| issue_matches(issue, &query))
            .collect()
    }

    fn render_titlebar(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex_none()
            .h(px(38.))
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
                            .child("GitHub Issues"),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(2.))
                    .pr(px(6.))
                    .child(window_button(
                        "titlebar-min",
                        "—",
                        WindowControlArea::Min,
                        false,
                        cx.listener(|_, _, window, _| window.minimize_window()),
                    ))
                    .child(window_button(
                        "titlebar-max",
                        "□",
                        WindowControlArea::Max,
                        false,
                        cx.listener(|_, _, window, _| window.zoom_window()),
                    ))
                    .child(window_button(
                        "titlebar-close",
                        "✕",
                        WindowControlArea::Close,
                        true,
                        cx.listener(|_, _, window, _| window.remove_window()),
                    )),
            )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> Div {
        let visible = self.visible_issues(cx);
        let count_text = if self.loading && self.issues.is_empty() {
            "拉取中…".to_string()
        } else {
            format!("{} / {}", visible.len(), self.issues.len())
        };

        // Header with brand mark and refresh button.
        let header = div()
            .flex_none()
            .h(px(48.))
            .px(px(14.))
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(rgb(theme::BORDER_SOFT))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_BRIGHT))
                            .child(if self.repo.is_empty() {
                                "OopsHelper".to_string()
                            } else {
                                self.repo.clone()
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child("GitHub Issues"),
                    ),
            )
            .child(
                div()
                    .id("refresh-button")
                    .flex_none()
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .text_size(px(15.))
                    .text_color(if self.loading {
                        rgb(theme::TEXT_DIM)
                    } else {
                        rgb(theme::TEXT_MUTED)
                    })
                    .when(!self.loading, |element| {
                        element
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(theme::HOVER)).text_color(rgb(theme::ACCENT)))
                    })
                    .child("↻")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            );

        // Controls: repo, token, fetch button, state filter, local filter.
        let fetch_label = if self.loading { "拉取中…" } else { "拉取 Issues" };
        let fetch_button = div()
            .id("fetch-button")
            .w_full()
            .h(px(32.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .bg(if self.loading {
                rgb(theme::POPUP)
            } else {
                rgb(theme::ACCENT_FILL)
            })
            .text_size(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if self.loading {
                rgb(theme::TEXT_MUTED)
            } else {
                rgb(theme::ON_ACCENT)
            })
            .when(!self.loading, |element| {
                element
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
            })
            .child(fetch_label)
            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)));

        let state_tabs = div()
            .flex()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(7.))
            .bg(rgb(theme::FRAME))
            .border_1()
            .border_color(rgb(theme::BORDER_SOFT))
            .children(StateFilter::ALL.into_iter().map(|filter| {
                let active = self.state_filter == filter;
                div()
                    .id(("state-tab", filter.index()))
                    .flex_1()
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .text_size(px(12.))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if active {
                        rgb(theme::ACCENT)
                    } else {
                        rgb(theme::TEXT_MUTED)
                    })
                    .when(active, |element| element.bg(rgb(theme::SELECTION)))
                    .when(!active, |element| {
                        element
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(theme::HOVER)).text_color(rgb(theme::TEXT)))
                    })
                    .child(filter.label())
                    .on_click(cx.listener(move |this, _, _, cx| this.set_state_filter(filter, cx)))
            }));

        let token_label = if self.env_token.is_some()
            && self.token_input.read(cx).content().trim().is_empty()
        {
            "TOKEN（已读取环境变量 GITHUB_TOKEN）"
        } else {
            "TOKEN（可选 · 仅本次会话）"
        };

        let controls = div()
            .flex_none()
            .px(px(14.))
            .pt(px(12.))
            .pb(px(10.))
            .flex()
            .flex_col()
            .gap(px(7.))
            .child(field_label("仓库 REPOSITORY"))
            .child(self.repo_input.clone())
            .child(field_label(token_label))
            .child(self.token_input.clone())
            .child(div().h(px(2.)))
            .child(fetch_button)
            .child(div().h(px(2.)))
            .child(state_tabs)
            .child(self.filter_input.clone());

        // Issue list.
        let list_content: Div = if visible.is_empty() {
            let message = if self.loading {
                "正在拉取 issues…"
            } else if self.issues.is_empty() {
                "还没有内容。检查仓库名后点击刷新。"
            } else {
                "当前筛选没有匹配的 issue。"
            };
            div()
                .px(px(16.))
                .py(px(22.))
                .text_size(px(12.))
                .text_color(rgb(theme::TEXT_DIM))
                .child(message)
        } else {
            div().flex().flex_col().pb(px(6.)).children(
                visible.into_iter().map(|issue| {
                    let issue_id = issue.id;
                    let selected = self.selected_id == Some(issue_id);
                    let author = issue
                        .user
                        .as_ref()
                        .map(|user| user.login.as_str())
                        .unwrap_or("unknown");

                    div()
                        .id(("issue-row", issue.number))
                        .w_full()
                        .px(px(12.))
                        .py(px(9.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .cursor_pointer()
                        .when(selected, |element| element.bg(rgb(theme::SELECTION)))
                        .when(!selected, |element| {
                            element.hover(|style| style.bg(rgb(theme::HOVER)))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| this.select_issue(issue_id, cx)))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(7.))
                                .child(state_dot(&issue.state))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(px(11.))
                                        .text_color(if selected {
                                            rgb(theme::ACCENT)
                                        } else {
                                            rgb(theme::TEXT_DIM)
                                        })
                                        .child(format!("#{}", issue.number)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .truncate()
                                        .text_size(px(13.))
                                        .font_weight(if selected {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(rgb(theme::TEXT))
                                        .child(issue.title.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .pl(px(16.))
                                .text_size(px(11.))
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(format!("@{author}"))
                                .child("·")
                                .child(short_date(&issue.updated_at))
                                .when(issue.comments > 0, |element| {
                                    element.child(format!("· {} 评", issue.comments))
                                })
                                .children(issue.labels.iter().take(3).map(|label| {
                                    let color =
                                        parse_hex_color(label.color.as_deref().unwrap_or(""));
                                    div().size(px(6.)).rounded_full().bg(rgb(color))
                                })),
                        )
                }),
            )
        };

        let list_header = div()
            .flex_none()
            .px(px(14.))
            .pt(px(12.))
            .pb(px(6.))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(10.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("ISSUES"),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(count_text),
            );

        let list = div()
            .id("issue-list")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&self.list_scroll)
            .scrollbar_width(px(8.))
            .child(list_content);

        let load_more_footer = div().flex_none().p(px(10.)).border_t_1().border_color(rgb(theme::BORDER_SOFT)).child(
            div()
                .id("load-more-button")
                .w_full()
                .h(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(theme::BORDER))
                .bg(rgb(theme::POPUP))
                .text_size(px(12.))
                .text_color(if self.loading_more {
                    rgb(theme::TEXT_DIM)
                } else {
                    rgb(theme::ACCENT)
                })
                .when(!self.loading_more, |element| {
                    element.cursor_pointer().hover(|style| style.bg(rgb(theme::HOVER)))
                })
                .child(if self.loading_more {
                    "加载中…"
                } else {
                    "加载更多"
                })
                .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
        );

        div()
            .w(px(330.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(theme::CARD))
            .border_r_1()
            .border_color(rgb(theme::BORDER))
            .child(header)
            .child(controls)
            .child(
                div()
                    .h(px(1.))
                    .flex_none()
                    .mx(px(14.))
                    .bg(rgb(theme::BORDER_SOFT)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(list_header)
                    .child(list)
                    .when(self.has_more || self.loading_more, |element| {
                        element.child(load_more_footer)
                    }),
            )
    }

    fn render_top_bar(&self, selected: Option<&Issue>, cx: &mut Context<Self>) -> Div {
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

        if let Some(issue) = selected {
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
                    .id("open-on-github")
                    .flex_none()
                    .ml(px(12.))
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
                    .child("在 GitHub 打开 ↗")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(url) = this.selected_issue().map(|issue| issue.html_url.clone())
                        {
                            cx.open_url(&url);
                        }
                    })),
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
                            .child("GitHub Issues"),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(12.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child(format!("· {}", self.repo)),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child("GitHub REST API v3"),
            )
        }
    }

    fn render_detail(&self, issue: &Issue) -> Div {
        let author = issue
            .user
            .as_ref()
            .map(|user| user.login.as_str())
            .unwrap_or("unknown");

        let meta_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .text_size(px(12.))
            .text_color(rgb(theme::TEXT_MUTED))
            .child(state_badge(&issue.state))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme::TEXT))
                    .child(format!("@{author}")),
            )
            .child(format!("创建于 {}", short_date(&issue.created_at)))
            .child(format!("更新于 {}", short_date(&issue.updated_at)))
            .child(format!("{} 条评论", issue.comments));

        let labels_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .children(issue.labels.iter().map(|label| {
                let hex = parse_hex_color(label.color.as_deref().unwrap_or(""));
                div()
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(px(10.))
                    .bg(rgba((hex << 8) | 0x26))
                    .border_1()
                    .border_color(rgba((hex << 8) | 0x66))
                    .text_size(px(11.))
                    .text_color(rgb(readable_label_color(hex)))
                    .child(label.name.clone())
            }));

        let body = issue.body.as_deref().unwrap_or("").trim_end().to_string();
        let body_card = div()
            .w_full()
            .flex()
            .flex_col()
            .p(px(16.))
            .rounded(px(8.))
            .bg(rgb(theme::CARD))
            .border_1()
            .border_color(rgb(theme::BORDER_SOFT))
            .text_size(px(13.))
            .line_height(px(22.))
            .text_color(rgb(theme::TEXT))
            .when(body.is_empty(), |element| {
                element.child(
                    div()
                        .text_color(rgb(theme::TEXT_DIM))
                        .child("这个 issue 没有正文内容。"),
                )
            })
            .when(!body.is_empty(), |element| {
                element.children(body.lines().map(|line| {
                    if line.trim().is_empty() {
                        div().h(px(10.))
                    } else {
                        div().w_full().child(line.to_string())
                    }
                }))
            });

        div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .child(
                div()
                    .id("detail-scroll")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .track_scroll(&self.detail_scroll)
                    .scrollbar_width(px(10.))
                    .child(
                        div()
                            .w_full()
                            .px(px(28.))
                            .py(px(24.))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(
                        div()
                            .text_size(px(24.))
                            .line_height(px(32.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_BRIGHT))
                            .child(issue.title.clone()),
                    )
                    .child(meta_row)
                    .when(!issue.labels.is_empty(), |element| element.child(labels_row))
                    .child(div().h(px(1.)).w_full().bg(rgb(theme::BORDER)).my(px(2.)))
                    .child(body_card)
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme::TEXT_DIM))
                                    .child(issue.html_url.clone()),
                            ),
                    ),
            )
    }

    fn render_empty(&self, title: &str, hint: &str) -> Div {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .child(
                div()
                    .size(px(46.))
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(div().size(px(10.)).rounded_full().bg(rgb(theme::ACCENT))),
            )
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(title.to_string()),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child(hint.to_string()),
            )
    }

    fn render_loading(&self) -> Div {
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child("正在拉取 issues…"),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child(self.repo.clone()),
            )
    }

    fn render_error(&self, message: &str, cx: &mut Context<Self>) -> Div {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme::ERROR))
                    .child("拉取失败"),
            )
            .child(
                div()
                    .w(px(520.))
                    .text_size(px(12.))
                    .line_height(px(20.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .text_center()
                    .child(message.to_string()),
            )
            .child(
                div()
                    .id("retry-button")
                    .px(px(14.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(rgb(theme::POPUP))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .text_size(px(12.))
                    .text_color(rgb(theme::ACCENT))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(theme::HOVER)))
                    .child("重试")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
    }

    fn render_status_bar(&self, visible_count: usize) -> Div {
        let left = if self.loading {
            "正在拉取…".to_string()
        } else if self.loading_more {
            format!("{} · 正在加载更多…", self.repo)
        } else {
            format!("{} · {} 条可见 / {} 条已加载", self.repo, visible_count, self.issues.len())
        };

        let right = if let Some(error) = &self.error {
            div()
                .min_w(px(0.))
                .truncate()
                .text_color(rgb(theme::ERROR))
                .child(error.clone())
        } else {
            let mut parts = Vec::new();
            if let Some((remaining, limit)) = self.rate {
                parts.push(format!("API {remaining}/{limit}"));
            }
            if let Some(time) = &self.last_loaded {
                parts.push(format!("更新于 {time}"));
            }
            div().child(parts.join(" · "))
        };

        div()
            .flex_none()
            .h(px(26.))
            .px(px(14.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .bg(rgb(theme::CARD))
            .border_t_1()
            .border_color(rgb(theme::BORDER))
            .text_size(px(11.))
            .text_color(rgb(theme::TEXT_MUTED))
            .child(div().flex_none().child(left))
            .child(div().min_w(px(0.)).overflow_hidden().child(right))
    }

    fn render_main(&self, cx: &mut Context<Self>) -> Div {
        let selected = self.selected_issue();
        let visible_count = self.visible_issues(cx).len();

        let content: Div = if let Some(error) = self.error.as_deref() {
            if self.issues.is_empty() {
                self.render_error(error, cx)
            } else if let Some(issue) = selected {
                self.render_detail(issue)
            } else {
                self.render_empty("选择一个 Issue", "从左侧列表选择 issue，查看正文、标签与时间信息。")
            }
        } else if self.issues.is_empty() {
            if self.loading {
                self.render_loading()
            } else {
                self.render_empty(
                    "没有可显示的 Issue",
                    "试试切换 Open / Closed / All，或检查仓库名后点击刷新。",
                )
            }
        } else if let Some(issue) = selected {
            self.render_detail(issue)
        } else {
            self.render_empty("选择一个 Issue", "从左侧列表选择 issue，查看正文、标签与时间信息。")
        };

        div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::FRAME))
            .child(self.render_top_bar(selected, cx))
            .child(div().flex_1().min_h(px(0.)).flex().flex_col().child(content))
            .child(self.render_status_bar(visible_count))
    }
}

impl Render for OopsHelper {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::FRAME))
            .text_color(rgb(theme::TEXT))
            .text_size(px(13.))
            .child(self.render_titlebar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .flex()
                    .flex_row()
                    .child(self.render_sidebar(cx))
                    .child(self.render_main(cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_issue() -> Issue {
        Issue {
            id: 1,
            number: 42,
            title: "Crash on startup".into(),
            body: None,
            state: "open".into(),
            user: Some(github::User {
                login: "alice".into(),
            }),
            labels: vec![github::Label {
                name: "bug".into(),
                color: Some("d73a4a".into()),
            }],
            comments: 2,
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-02T00:00:00Z".into(),
            html_url: "https://github.com/o/r/issues/42".into(),
            pull_request: None,
        }
    }

    #[test]
    fn filter_matches_title_number_author_and_label() {
        let issue = sample_issue();
        assert!(issue_matches(&issue, ""));
        assert!(issue_matches(&issue, "crash"));
        assert!(issue_matches(&issue, "#42"));
        assert!(issue_matches(&issue, "42"));
        assert!(issue_matches(&issue, "alice"));
        assert!(issue_matches(&issue, "bug"));
        assert!(!issue_matches(&issue, "feature"));
    }

    #[test]
    fn light_label_colors_are_darkened_for_contrast() {
        assert_eq!(readable_label_color(0x1D76DB), 0x1D76DB);
        assert_eq!(readable_label_color(0x000000), 0x000000);
        assert!(readable_label_color(0xFFFFFF) < 0xFFFFFF);
    }

    #[test]
    fn short_date_keeps_only_the_date() {
        assert_eq!(short_date("2026-12-20T07:07:00Z"), "2026-12-20");
        assert_eq!(short_date(""), "");
    }
}
