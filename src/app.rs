use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{
    AnyWindowHandle, App, ClickEvent, Context, Div, Entity, FontWeight, MouseButton, ScrollHandle,
    Stateful, Window, WindowControlArea, div, point, prelude::*, px, rgb, rgba,
};
use serde::{Deserialize, Serialize};

use crate::github::{self, FetchResult, Issue};
use crate::input::TextInput;
use crate::omp::{self, RunControl, RunStatus};
use crate::publish::{self, PublishProgress, PublishRequest};
use crate::theme;

const PAGE_SIZE: u32 = 50;
const DEFAULT_REPO: &str = "object-1ve/OopsEditor";
/// Placeholder defaults used during early development; ignored when loading saved config.
const LEGACY_DEFAULT_REPOS: [&str; 1] = ["zed-industries/zed"];

fn initial_repo(saved: Option<String>) -> String {
    saved
        .and_then(|repo| github::normalize_repo(&repo))
        .filter(|repo| !LEGACY_DEFAULT_REPOS.contains(&repo.as_str()))
        .unwrap_or_else(|| DEFAULT_REPO.to_string())
}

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
    local_repo_dir: Option<String>,
    auto_dispatch: Option<bool>,
    auto_resume: Option<bool>,
}

#[derive(Serialize, Deserialize)]
struct PersistedRun {
    repo: String,
    number: u64,
    issue: Issue,
    repo_dir: String,
    status: RunStatus,
    session_id: Option<String>,
    output: String,
    #[serde(default)]
    final_answer: String,
    exit_code: Option<i32>,
    started_at: Option<String>,
    finished_at: Option<String>,
    log_path: Option<String>,
    #[serde(default)]
    publish_base: Option<String>,
    #[serde(default)]
    publish_commit: Option<String>,
    #[serde(default)]
    publish_tag: Option<String>,
    #[serde(default)]
    comment_id: Option<u64>,
    #[serde(default)]
    comment_url: Option<String>,
    #[serde(default)]
    commented_at: Option<String>,
    #[serde(default)]
    closed_at: Option<String>,
    #[serde(default)]
    publish_error: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct PersistedRuns {
    runs: Vec<PersistedRun>,
}

struct RunEntry {
    issue: Issue,
    repo_dir: PathBuf,
    status: RunStatus,
    session_id: Option<String>,
    output: String,
    final_answer: String,
    exit_code: Option<i32>,
    started_at: Option<String>,
    finished_at: Option<String>,
    log_path: Option<PathBuf>,
    control: Option<RunControl>,
    publish_base: Option<String>,
    publish_commit: Option<String>,
    publish_tag: Option<String>,
    comment_id: Option<u64>,
    comment_url: Option<String>,
    commented_at: Option<String>,
    closed_at: Option<String>,
    publish_error: Option<String>,
    publishing: bool,
}

impl RunEntry {
    fn queued(issue: Issue, repo_dir: PathBuf) -> Self {
        Self {
            issue,
            repo_dir,
            status: RunStatus::Queued,
            session_id: Some(omp::new_session_id()),
            output: String::new(),
            final_answer: String::new(),
            exit_code: None,
            started_at: None,
            finished_at: None,
            log_path: None,
            control: None,
            publish_base: None,
            publish_commit: None,
            publish_tag: None,
            comment_id: None,
            comment_url: None,
            commented_at: None,
            closed_at: None,
            publish_error: None,
            publishing: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PublishAction {
    Publish { close: bool },
    CloseOnly,
}

#[derive(Clone)]
struct PublishConfirm {
    repo: String,
    number: u64,
    action: PublishAction,
}

fn config_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|dir| dir.join("OopsHelper").join("config.json"))
}

fn runs_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|dir| dir.join("OopsHelper").join("runs.json"))
}

fn parse_persisted_runs(text: &str) -> Vec<(String, u64, RunEntry)> {
    let Ok(file) = serde_json::from_str::<PersistedRuns>(text) else {
        return Vec::new();
    };
    file.runs
        .into_iter()
        .map(|run| {
            // A run that was active when the app died is resumable on restart.
            let status = match run.status {
                RunStatus::Queued | RunStatus::Running => RunStatus::Paused,
                other => other,
            };
            let entry = RunEntry {
                issue: run.issue,
                repo_dir: PathBuf::from(run.repo_dir),
                status,
                session_id: run.session_id,
                output: run.output,
                final_answer: run.final_answer,
                exit_code: run.exit_code,
                started_at: run.started_at,
                finished_at: run.finished_at,
                log_path: run.log_path.map(PathBuf::from),
                control: None,
                publish_base: run.publish_base,
                publish_commit: run.publish_commit,
                publish_tag: run.publish_tag,
                comment_id: run.comment_id,
                comment_url: run.comment_url,
                commented_at: run.commented_at,
                closed_at: run.closed_at,
                publish_error: run.publish_error,
                publishing: false,
            };
            (run.repo, run.number, entry)
        })
        .collect()
}

fn load_persisted_runs() -> Vec<(String, u64, RunEntry)> {
    let Some(path) = runs_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_persisted_runs(&text)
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

fn sanitize_key(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn data_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|dir| dir.join("OopsHelper"))
        .unwrap_or_else(std::env::temp_dir)
}

fn artifact_paths(repo: &str, number: u64) -> (PathBuf, PathBuf) {
    let base = data_dir();
    let stem = format!("{}_issue-{number}", sanitize_key(repo));
    (
        base.join("prompts").join(format!("{stem}.md")),
        base.join("logs").join(format!("{stem}.log")),
    )
}

fn validate_local_repo(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err("请先在左侧填写本地仓库路径（Git 仓库根目录）".to_string());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_dir() {
        return Err(format!("本地仓库路径不存在：{trimmed}"));
    }
    if !path.join(".git").exists() {
        return Err(format!("该目录不是 Git 仓库（缺少 .git）：{trimmed}"));
    }
    Ok(path)
}

fn tail_lines(text: &str, max_lines: usize) -> Vec<String> {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..]
        .iter()
        .map(|line| {
            if line.chars().count() > 220 {
                let mut clipped: String = line.chars().take(220).collect();
                clipped.push('…');
                clipped
            } else {
                (*line).to_string()
            }
        })
        .collect()
}

fn short_hash(hash: &str) -> String {
    hash.chars().take(7).collect()
}

fn run_status_style(status: RunStatus) -> (&'static str, u32) {
    match status {
        RunStatus::Queued => ("排队中", theme::TEXT_MUTED),
        RunStatus::Running => ("omp 修复中", theme::ACCENT),
        RunStatus::Paused => ("已暂停 · 可继续", theme::PAUSED),
        RunStatus::Done => ("已修复", theme::OPEN),
        RunStatus::Failed => ("修复失败", theme::ERROR),
        RunStatus::Stopped => ("已停止", theme::TEXT_MUTED),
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

#[derive(Clone, Copy)]
enum WindowGlyph {
    Minimize,
    Maximize { restore: bool },
    Close,
}

fn window_button(
    id: &'static str,
    glyph: WindowGlyph,
    danger: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let mut button = div()
        .id(id)
        .occlude()
        .group(id)
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .text_color(rgb(theme::TEXT_MUTED))
        .cursor_pointer()
        .on_click(on_click);
    if danger {
        button = button
            .hover(|style| style.bg(rgb(theme::ERROR)).text_color(rgb(theme::ON_ACCENT)));
    } else {
        button = button
            .hover(|style| style.bg(rgb(theme::HOVER)).text_color(rgb(theme::TEXT)));
    }
    let hover_color = if danger {
        theme::ON_ACCENT
    } else {
        theme::TEXT
    };
    let icon: Div = match glyph {
        WindowGlyph::Minimize => div()
            .w(px(10.))
            .h(px(1.25))
            .rounded(px(0.625))
            .bg(rgb(theme::TEXT_MUTED))
            .group_hover(id, move |style| style.bg(rgb(hover_color))),
        WindowGlyph::Maximize { restore: false } => div()
            .size(px(10.))
            .rounded(px(1.))
            .border_1()
            .border_color(rgb(theme::TEXT_MUTED))
            .group_hover(id, move |style| style.border_color(rgb(hover_color))),
        WindowGlyph::Maximize { restore: true } => div()
            .relative()
            .size(px(10.))
            .child(
                div()
                    .absolute()
                    .right_0()
                    .top_0()
                    .size(px(7.5))
                    .rounded(px(1.))
                    .border_1()
                    .border_color(rgb(theme::TEXT_MUTED))
                    .group_hover(id, move |style| style.border_color(rgb(hover_color))),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .bottom_0()
                    .size(px(7.5))
                    .rounded(px(1.))
                    .border_1()
                    .border_color(rgb(theme::TEXT_MUTED))
                    .group_hover(id, move |style| style.border_color(rgb(hover_color))),
            ),
        WindowGlyph::Close => div()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.))
            .font_weight(FontWeight::NORMAL)
            .line_height(px(12.))
            .group_hover(id, move |style| style.text_color(rgb(hover_color)))
            .child("✕"),
    };
    button.child(icon)
}

#[cfg(windows)]
fn toggle_maximize(window: &mut Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if !window.is_maximized() {
        window.zoom_window();
        return;
    }
    if let Ok(handle) = window.window_handle()
        && let RawWindowHandle::Win32(win32) = handle.as_raw()
    {
        unsafe extern "system" {
            fn ShowWindowAsync(hwnd: *mut core::ffi::c_void, n_cmd_show: i32) -> i32;
        }
        const SW_RESTORE: i32 = 9;
        let hwnd = win32.hwnd.get() as *mut core::ffi::c_void;
        unsafe {
            ShowWindowAsync(hwnd, SW_RESTORE);
        }
    }
}

#[cfg(not(windows))]
fn toggle_maximize(window: &mut Window) {
    window.zoom_window();
}

pub struct OopsHelper {
    repo_input: Entity<TextInput>,
    token_input: Entity<TextInput>,
    filter_input: Entity<TextInput>,
    repo_dir_input: Entity<TextInput>,
    env_token: Option<String>,

    omp_program: String,
    auto_dispatch: bool,
    auto_resume: bool,
    shutting_down: bool,
    allow_close: bool,
    window_handle: Option<AnyWindowHandle>,
    last_persist: Option<Instant>,
    dispatch_error: Option<String>,
    publish_confirm: Option<PublishConfirm>,
    runs: HashMap<(String, u64), RunEntry>,
    queue: VecDeque<(String, u64)>,
    active_run: Option<(String, u64)>,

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
        let repo = initial_repo(saved.repo);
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
            TextInput::new("owner/repo，如 object-1ve/OopsEditor", repo.clone(), cx)
        });
        let token_input = cx.new(|cx| {
            TextInput::new_secret("可选 · 仅本次会话 · 提高限流配额", "", cx)
        });
        let filter_input =
            cx.new(|cx| TextInput::new("筛选标题 / 编号 / 作者 / 标签", "", cx));
        let local_repo_dir = saved.local_repo_dir.unwrap_or_default();
        let auto_dispatch = saved.auto_dispatch.unwrap_or(false);
        let auto_resume = saved.auto_resume.unwrap_or(false);
        let repo_dir_input = cx.new(|cx| {
            TextInput::new("本地克隆路径，如 D:\\repos\\my-repo", local_repo_dir, cx)
        });
        cx.observe(&filter_input, |_, _, cx| cx.notify()).detach();

        let mut runs = HashMap::new();
        for (repo, number, entry) in load_persisted_runs() {
            runs.insert((repo, number), entry);
        }

        let mut this = Self {
            repo_input,
            token_input,
            filter_input,
            repo_dir_input,
            env_token,
            omp_program: omp::resolve_omp_program(),
            auto_dispatch,
            auto_resume,
            shutting_down: false,
            allow_close: false,
            window_handle: None,
            last_persist: None,
            dispatch_error: None,
            publish_confirm: None,
            runs,
            queue: VecDeque::new(),
            active_run: None,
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
        cx.on_app_quit(|this, cx| {
            this.begin_shutdown(cx);
            async {}
        })
        .detach();
        this.refresh(cx);
        if this.auto_resume {
            this.queue_paused_runs(cx);
        }
        this
    }

    pub fn set_window_handle(&mut self, handle: AnyWindowHandle) {
        self.window_handle = Some(handle);
    }

    /// Called from `on_window_should_close` / titlebar close. Returns true when
    /// the window may close right away; otherwise starts pausing active omp
    /// sessions and returns false until shutdown finishes.
    pub fn request_should_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.allow_close {
            return true;
        }
        if self.shutting_down {
            return false;
        }
        let has_active = self
            .runs
            .values()
            .any(|entry| entry.status.is_active())
            || !self.queue.is_empty();
        if !has_active {
            self.allow_close = true;
            self.persist_runs(true);
            return true;
        }
        self.begin_shutdown(cx);
        false
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.request_should_close(cx) {
            window.remove_window();
        }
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
        let local_repo_dir = self.repo_dir_input.read(cx).content().trim().to_string();
        let config = SavedConfig {
            repo: Some(self.repo.clone()),
            state: Some(self.state_filter.query().to_string()),
            local_repo_dir: (!local_repo_dir.is_empty()).then_some(local_repo_dir),
            auto_dispatch: Some(self.auto_dispatch),
            auto_resume: Some(self.auto_resume),
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&config) {
            let _ = std::fs::write(path, text);
        }
    }

    fn persist_runs(&mut self, force: bool) {
        if !force {
            if let Some(last) = self.last_persist {
                if last.elapsed() < Duration::from_secs(1) {
                    return;
                }
            }
        }
        self.last_persist = Some(Instant::now());
        let Some(path) = runs_path() else {
            return;
        };
        let mut runs: Vec<PersistedRun> = self
            .runs
            .iter()
            .map(|((repo, number), entry)| PersistedRun {
                repo: repo.clone(),
                number: *number,
                issue: entry.issue.clone(),
                repo_dir: entry.repo_dir.to_string_lossy().into_owned(),
                status: entry.status,
                session_id: entry.session_id.clone(),
                output: entry.output.clone(),
                final_answer: entry.final_answer.clone(),
                exit_code: entry.exit_code,
                started_at: entry.started_at.clone(),
                finished_at: entry.finished_at.clone(),
                log_path: entry
                    .log_path
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                publish_base: entry.publish_base.clone(),
                publish_commit: entry.publish_commit.clone(),
                publish_tag: entry.publish_tag.clone(),
                comment_id: entry.comment_id,
                comment_url: entry.comment_url.clone(),
                commented_at: entry.commented_at.clone(),
                closed_at: entry.closed_at.clone(),
                publish_error: entry.publish_error.clone(),
            })
            .collect();
        runs.sort_by(|a, b| (&a.repo, a.number).cmp(&(&b.repo, b.number)));
        let file = PersistedRuns { runs };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&file) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                if std::fs::rename(&tmp, &path).is_err() {
                    let _ = std::fs::remove_file(&path);
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        }
    }

    fn merge_persisted_issues(&mut self) {
        let repo = self.repo.clone();
        let persisted: Vec<Issue> = self
            .runs
            .iter()
            .filter(|((run_repo, _), entry)| {
                run_repo == &repo && matches!(entry.status, RunStatus::Paused | RunStatus::Queued | RunStatus::Running)
            })
            .map(|(_, entry)| entry.issue.clone())
            .collect();
        for issue in persisted {
            if !self.issues.iter().any(|existing| existing.number == issue.number) {
                self.issues.push(issue);
            }
        }
        let repo = self.repo.clone();
        self.issues.sort_by_key(|issue| {
            match self
                .runs
                .get(&(repo.clone(), issue.number))
                .map(|entry| entry.status)
            {
                Some(RunStatus::Paused) => 0,
                Some(RunStatus::Queued | RunStatus::Running) => 1,
                _ => 2,
            }
        });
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
        self.dispatch_error = None;
        self.publish_confirm = None;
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
                        this.merge_persisted_issues();
                        if !this
                            .issues
                            .iter()
                            .any(|issue| Some(issue.id) == this.selected_id)
                        {
                            this.selected_id = this.issues.first().map(|issue| issue.id);
                        }
                        this.last_loaded = Some(now_hms());
                        this.save_config(cx);
                        this.auto_dispatch_pending(cx);
                    }
                    Err(err) => {
                        this.error = Some(err);
                        this.merge_persisted_issues();
                        if this.selected_id.is_none() {
                            this.selected_id = this.issues.first().map(|issue| issue.id);
                        }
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
                        this.auto_dispatch_pending(cx);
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
        self.dispatch_error = None;
        self.publish_confirm = None;
        self.detail_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn current_repo_dir(&self, cx: &mut Context<Self>) -> Result<PathBuf, String> {
        let raw = self.repo_dir_input.read(cx).content().to_string();
        validate_local_repo(&raw)
    }

    fn toggle_auto_dispatch(&mut self, cx: &mut Context<Self>) {
        self.auto_dispatch = !self.auto_dispatch;
        if self.auto_dispatch {
            self.auto_dispatch_pending(cx);
        } else {
            self.dispatch_error = None;
        }
        self.save_config(cx);
        cx.notify();
    }

    fn toggle_auto_resume(&mut self, cx: &mut Context<Self>) {
        self.auto_resume = !self.auto_resume;
        if self.auto_resume {
            self.queue_paused_runs(cx);
        }
        self.save_config(cx);
        cx.notify();
    }

    /// Queue every paused run for automatic continuation (config: auto_resume).
    fn queue_paused_runs(&mut self, cx: &mut Context<Self>) {
        if self.shutting_down {
            return;
        }
        let mut keys: Vec<(String, u64)> = self
            .runs
            .iter()
            .filter(|(_, entry)| entry.status == RunStatus::Paused)
            .map(|(key, _)| key.clone())
            .collect();
        keys.sort();
        let mut added = 0usize;
        for key in keys {
            let Some(entry) = self.runs.get_mut(&key) else {
                continue;
            };
            if entry.status != RunStatus::Paused {
                continue;
            }
            if !entry.repo_dir.is_dir() || !entry.repo_dir.join(".git").exists() {
                continue;
            }
            entry.status = RunStatus::Queued;
            entry.finished_at = None;
            entry.exit_code = None;
            if !entry.output.is_empty() {
                entry.output.push('\n');
            }
            entry.output.push_str("[继续] 自动继续已暂停的 omp 会话");
            self.queue.push_back(key);
            added += 1;
        }
        if added > 0 {
            self.dispatch_error = None;
            self.persist_runs(true);
            self.pump_queue(cx);
        }
    }

    fn resume_issue(&mut self, number: u64, cx: &mut Context<Self>) {
        let key = (self.repo.clone(), number);
        let Some(entry) = self.runs.get_mut(&key) else {
            return;
        };
        if entry.status != RunStatus::Paused {
            return;
        }
        if !entry.repo_dir.is_dir() || !entry.repo_dir.join(".git").exists() {
            let message = format!("本地仓库路径无效：{}", entry.repo_dir.display());
            self.dispatch_error = Some(message);
            cx.notify();
            return;
        }
        entry.status = RunStatus::Queued;
        entry.finished_at = None;
        entry.exit_code = None;
        if !entry.output.is_empty() {
            entry.output.push('\n');
        }
        entry.output.push_str("[继续] 手动继续 omp 会话");
        self.queue.push_back(key);
        self.dispatch_error = None;
        self.persist_runs(true);
        self.pump_queue(cx);
        cx.notify();
    }

    /// Enqueue every currently loaded open issue that has no run yet (auto-dispatch mode).
    fn auto_dispatch_pending(&mut self, cx: &mut Context<Self>) {
        if !self.auto_dispatch || self.shutting_down {
            return;
        }
        let repo_dir = match self.current_repo_dir(cx) {
            Ok(dir) => dir,
            Err(message) => {
                self.dispatch_error = Some(format!("自动派发已暂停：{message}"));
                return;
            }
        };
        let repo = self.repo.clone();
        let candidates: Vec<Issue> = self
            .issues
            .iter()
            .filter(|issue| issue.state == "open")
            .cloned()
            .collect();
        let mut added = 0usize;
        for issue in candidates {
            let key = (repo.clone(), issue.number);
            if self.runs.contains_key(&key) {
                continue;
            }
            self.runs
                .insert(key.clone(), RunEntry::queued(issue, repo_dir.clone()));
            self.queue.push_back(key);
            added += 1;
        }
        if added > 0 {
            self.dispatch_error = None;
            self.persist_runs(true);
            self.pump_queue(cx);
        }
    }

    fn dispatch_issue(&mut self, number: u64, cx: &mut Context<Self>) {
        let Some(issue) = self
            .issues
            .iter()
            .find(|issue| issue.number == number)
            .cloned()
        else {
            return;
        };
        let key = (self.repo.clone(), number);
        match self.runs.get(&key).map(|entry| entry.status) {
            Some(RunStatus::Paused) => {
                self.resume_issue(number, cx);
                return;
            }
            Some(status) if status.is_active() => return,
            _ => {}
        }
        let repo_dir = match self.current_repo_dir(cx) {
            Ok(dir) => dir,
            Err(message) => {
                self.dispatch_error = Some(message);
                cx.notify();
                return;
            }
        };
        self.dispatch_error = None;
        self.runs.insert(key.clone(), RunEntry::queued(issue, repo_dir));
        self.queue.push_back(key);
        self.save_config(cx);
        self.persist_runs(true);
        self.pump_queue(cx);
        cx.notify();
    }

    fn pump_queue(&mut self, cx: &mut Context<Self>) {
        if self.active_run.is_some() || self.shutting_down {
            return;
        }
        let program = self.omp_program.clone();
        while let Some(key) = self.queue.pop_front() {
            let prepared = {
                let Some(entry) = self.runs.get_mut(&key) else {
                    continue;
                };
                if entry.status != RunStatus::Queued {
                    continue;
                }
                let (repo, number) = (key.0.clone(), key.1);
                let issue = entry.issue.clone();
                let repo_dir = entry.repo_dir.clone();
                let resume = entry.started_at.is_some();
                let session_id = entry
                    .session_id
                    .get_or_insert_with(omp::new_session_id)
                    .clone();
                let (prompt_path, log_path) = artifact_paths(&repo, number);
                let prompt = if resume {
                    omp::build_resume_prompt(&repo, &issue)
                } else {
                    omp::build_prompt(&repo, &issue)
                };

                if let Some(parent) = prompt_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Some(parent) = log_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(err) = std::fs::write(&prompt_path, &prompt) {
                    entry.status = RunStatus::Failed;
                    entry.output = format!("写入提示词文件失败：{err}");
                    entry.finished_at = Some(omp::hms_now());
                    continue;
                }

                let prior_output = resume.then(|| entry.output.clone());
                match omp::spawn_run(
                    &program,
                    &repo_dir,
                    &session_id,
                    &prompt,
                    Some(&log_path),
                    resume,
                    prior_output.as_deref(),
                ) {
                    Ok(control) => {
                        entry.status = RunStatus::Running;
                        if !resume {
                            entry.started_at = Some(omp::hms_now());
                        }
                        entry.exit_code = None;
                        entry.log_path = Some(log_path);
                        entry.control = Some(control.clone());
                        Some(control)
                    }
                    Err(err) => {
                        entry.status = RunStatus::Failed;
                        entry.output = err;
                        entry.finished_at = Some(omp::hms_now());
                        entry.control = None;
                        None
                    }
                }
            };

            if let Some(control) = prepared {
                self.active_run = Some(key.clone());
                self.spawn_poll_task(key, control, cx);
                self.persist_runs(true);
                cx.notify();
                return;
            }
        }
        self.persist_runs(false);
    }

    fn spawn_poll_task(
        &mut self,
        key: (String, u64),
        control: RunControl,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let snapshot = control.snapshot();
                let finished = !snapshot.status.is_active();
                let updated = this.update(cx, |this, cx| {
                    let shutting_down = this.shutting_down;
                    let mut changed = false;
                    if let Some(entry) = this.runs.get_mut(&key) {
                        let previous_status = entry.status;
                        let mut next_status = snapshot.status;
                        if shutting_down
                            && snapshot.status == RunStatus::Stopped
                            && previous_status == RunStatus::Running
                        {
                            next_status = RunStatus::Paused;
                        }
                        if entry.status != next_status {
                            entry.status = next_status;
                            changed = true;
                        }
                        if entry.output != snapshot.output {
                            entry.output = snapshot.output.clone();
                            changed = true;
                        }
                        if !snapshot.final_answer.is_empty()
                            && entry.final_answer != snapshot.final_answer
                        {
                            entry.final_answer = snapshot.final_answer.clone();
                            changed = true;
                        }
                        if entry.exit_code != snapshot.exit_code {
                            entry.exit_code = snapshot.exit_code;
                            changed = true;
                        }
                        if let Some(finished_at) = snapshot.finished_at.clone() {
                            if entry.finished_at.as_deref() != Some(finished_at.as_str()) {
                                entry.finished_at = Some(finished_at);
                                changed = true;
                            }
                        }
                    }
                    if finished {
                        this.active_run = None;
                        if shutting_down {
                            this.persist_runs(true);
                        } else {
                            this.persist_runs(true);
                            this.pump_queue(cx);
                        }
                    } else if changed {
                        this.persist_runs(false);
                    }
                    cx.notify();
                });
                if updated.is_err() || finished {
                    break;
                }
            }
        })
        .detach();
    }

    fn stop_run(&mut self, number: u64, cx: &mut Context<Self>) {
        let key = (self.repo.clone(), number);
        let Some(status) = self.runs.get(&key).map(|entry| entry.status) else {
            return;
        };
        match status {
            RunStatus::Queued => {
                if let Some(entry) = self.runs.get_mut(&key) {
                    entry.status = RunStatus::Stopped;
                    entry.finished_at = Some(omp::hms_now());
                }
                self.queue.retain(|queued| queued != &key);
                self.persist_runs(true);
                cx.notify();
            }
            RunStatus::Running => {
                if let Some(control) = self.runs.get(&key).and_then(|entry| entry.control.clone()) {
                    control.cancel();
                }
                self.persist_runs(true);
                cx.notify();
            }
            _ => {}
        }
    }

    fn publish_token_missing(&mut self, key: &(String, u64)) {
        if let Some(entry) = self.runs.get_mut(key) {
            entry.publish_error = Some(
                "发布需要 GitHub Token：请在左侧填写 Token 或设置 GITHUB_TOKEN 环境变量。"
                    .to_string(),
            );
        }
    }

    fn begin_publish(&mut self, number: u64, close: bool, cx: &mut Context<Self>) {
        let key = (self.repo.clone(), number);
        let Some(entry) = self.runs.get(&key) else {
            return;
        };
        if entry.status != RunStatus::Done || entry.publishing || entry.comment_url.is_some() {
            return;
        }
        if self.current_token(cx).is_none() {
            self.publish_token_missing(&key);
            cx.notify();
            return;
        }
        self.publish_confirm = Some(PublishConfirm {
            repo: key.0,
            number,
            action: PublishAction::Publish { close },
        });
        cx.notify();
    }

    fn begin_close_issue(&mut self, number: u64, cx: &mut Context<Self>) {
        let key = (self.repo.clone(), number);
        let Some(entry) = self.runs.get(&key) else {
            return;
        };
        if entry.publishing || entry.closed_at.is_some() {
            return;
        }
        if self.current_token(cx).is_none() {
            self.publish_token_missing(&key);
            cx.notify();
            return;
        }
        self.publish_confirm = Some(PublishConfirm {
            repo: key.0,
            number,
            action: PublishAction::CloseOnly,
        });
        cx.notify();
    }

    fn cancel_publish_confirm(&mut self, cx: &mut Context<Self>) {
        self.publish_confirm = None;
        cx.notify();
    }

    fn apply_publish_progress(&mut self, key: &(String, u64), progress: PublishProgress) {
        let mut closed = false;
        if let Some(entry) = self.runs.get_mut(key) {
            if let Some(base) = progress.base_branch {
                entry.publish_base = Some(base);
            }
            if let Some(commit) = progress.commit_hash {
                entry.publish_commit = Some(commit);
            }
            if let Some(tag) = progress.tag {
                entry.publish_tag = Some(tag);
            }
            if let Some(comment) = progress.comment {
                entry.comment_id = Some(comment.id);
                entry.comment_url = Some(comment.html_url);
                if entry.commented_at.is_none() {
                    entry.commented_at = Some(now_hms());
                }
            }
            if progress.closed {
                entry.closed_at = Some(now_hms());
                entry.issue.state = "closed".to_string();
                closed = true;
            }
        }
        if closed {
            if let Some(issue) = self.issues.iter_mut().find(|issue| issue.number == key.1) {
                issue.state = "closed".to_string();
            }
        }
    }

    /// Execute the confirmed publish / close action. GitHub writes and git
    /// pushes happen only here, after an explicit user confirmation.
    fn confirm_publish(&mut self, cx: &mut Context<Self>) {
        let Some(confirm) = self.publish_confirm.take() else {
            return;
        };
        let key = (confirm.repo.clone(), confirm.number);
        let Some(token) = self.current_token(cx) else {
            self.publish_token_missing(&key);
            cx.notify();
            return;
        };

        match confirm.action {
            PublishAction::CloseOnly => {
                let Some(entry) = self.runs.get(&key) else {
                    return;
                };
                if entry.publishing || entry.closed_at.is_some() {
                    return;
                }
                let (repo, number) = (confirm.repo.clone(), confirm.number);
                if let Some(entry) = self.runs.get_mut(&key) {
                    entry.publishing = true;
                    entry.publish_error = None;
                }
                self.persist_runs(true);
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_spawn(async move {
                            github::close_issue(&repo, number, &token)
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        match result {
                            Ok(()) => {
                                if let Some(entry) = this.runs.get_mut(&key) {
                                    entry.publishing = false;
                                }
                                this.apply_publish_progress(
                                    &key,
                                    PublishProgress {
                                        closed: true,
                                        ..Default::default()
                                    },
                                );
                            }
                            Err(err) => {
                                if let Some(entry) = this.runs.get_mut(&key) {
                                    entry.publishing = false;
                                    entry.publish_error = Some(err);
                                }
                            }
                        }
                        this.persist_runs(true);
                        cx.notify();
                    });
                })
                .detach();
            }
            PublishAction::Publish { close } => {
                let Some(entry) = self.runs.get(&key) else {
                    return;
                };
                if entry.status != RunStatus::Done
                    || entry.publishing
                    || entry.comment_url.is_some()
                {
                    return;
                }
                let repo = confirm.repo.clone();
                let number = confirm.number;
                let repo_dir = entry.repo_dir.clone();
                let final_answer = entry.final_answer.clone();
                let existing_comment_id = entry.comment_id;
                if let Some(entry) = self.runs.get_mut(&key) {
                    entry.publishing = true;
                    entry.publish_error = None;
                }
                self.persist_runs(true);
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_spawn(async move {
                            publish::publish(&PublishRequest {
                                repo: &repo,
                                number,
                                repo_dir: &repo_dir,
                                final_answer: &final_answer,
                                token: &token,
                                existing_comment_id,
                                close_issue: close,
                            })
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        match result {
                            Ok(outcome) => {
                                if let Some(entry) = this.runs.get_mut(&key) {
                                    entry.publishing = false;
                                }
                                this.apply_publish_progress(
                                    &key,
                                    PublishProgress {
                                        base_branch: Some(outcome.base_branch),
                                        commit_hash: Some(outcome.commit_hash),
                                        tag: Some(outcome.tag),
                                        comment: Some(outcome.comment),
                                        closed: outcome.closed,
                                    },
                                );
                                if let Some(entry) = this.runs.get_mut(&key) {
                                    entry.publish_error = None;
                                }
                            }
                            Err(err) => {
                                if let Some(entry) = this.runs.get_mut(&key) {
                                    entry.publishing = false;
                                }
                                this.apply_publish_progress(&key, err.progress);
                                if let Some(entry) = this.runs.get_mut(&key) {
                                    entry.publish_error = Some(err.message);
                                }
                            }
                        }
                        this.persist_runs(true);
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    /// Pause every active omp RPC session (abort + keep session on disk) before
    /// the window closes. Queued runs become paused immediately; running runs
    /// turn paused once omp acknowledges the abort and exits.
    fn begin_shutdown(&mut self, cx: &mut Context<Self>) {
        if self.allow_close {
            return;
        }
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;

        let queued_keys: Vec<(String, u64)> = self.queue.drain(..).collect();
        for key in queued_keys {
            if let Some(entry) = self.runs.get_mut(&key) {
                if entry.status == RunStatus::Queued {
                    entry.status = RunStatus::Paused;
                    entry.finished_at = Some(omp::hms_now());
                }
            }
        }

        let mut any_active = false;
        for entry in self.runs.values_mut() {
            match entry.status {
                RunStatus::Running => {
                    any_active = true;
                    if let Some(control) = entry.control.clone() {
                        control.pause();
                    }
                }
                RunStatus::Queued => {
                    entry.status = RunStatus::Paused;
                    entry.finished_at = Some(omp::hms_now());
                    any_active = true;
                }
                _ => {}
            }
        }
        self.persist_runs(true);
        cx.notify();

        if !any_active {
            self.allow_close = true;
            self.persist_runs(true);
            return;
        }

        cx.spawn(async move |this, cx| {
            let started = Instant::now();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let result = this.update(cx, |this, _| {
                    let active = this.runs.values().any(|entry| entry.status.is_active());
                    if !active || started.elapsed() >= Duration::from_millis(3200) {
                        for entry in this.runs.values_mut() {
                            if entry.status.is_active() {
                                if let Some(control) = entry.control.clone() {
                                    control.cancel();
                                }
                                entry.status = RunStatus::Paused;
                                if entry.finished_at.is_none() {
                                    entry.finished_at = Some(omp::hms_now());
                                }
                            }
                        }
                        this.active_run = None;
                        this.queue.clear();
                        this.allow_close = true;
                        this.persist_runs(true);
                        return Some(this.window_handle);
                    }
                    None
                });
                match result {
                    Ok(Some(handle)) => {
                        if let Some(handle) = handle {
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                        }
                        break;
                    }
                    Ok(None) => continue,
                    Err(_) => break,
                }
            }
        })
        .detach();
    }

    fn visible_issues<'a>(&'a self, cx: &mut Context<Self>) -> Vec<&'a Issue> {
        let query = self.filter_input.read(cx).content().trim().to_lowercase();
        self.issues
            .iter()
            .filter(|issue| issue_matches(issue, &query))
            .collect()
    }

    fn render_titlebar(&self, maximized: bool, cx: &mut Context<Self>) -> Div {
        div()
            .flex_none()
            .h(px(40.))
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
                    .pr(px(12.))
                    .child(window_button(
                        "titlebar-min",
                        WindowGlyph::Minimize,
                        false,
                        cx.listener(|_, _, window, _| window.minimize_window()),
                    ))
                    .child(window_button(
                        "titlebar-max",
                        WindowGlyph::Maximize { restore: maximized },
                        false,
                        cx.listener(|_, _, window, _| toggle_maximize(window)),
                    ))
                    .child(window_button(
                        "titlebar-close",
                        WindowGlyph::Close,
                        true,
                        cx.listener(|this, _, window, cx| this.request_close(window, cx)),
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
                            .child("Issue → omp 修复"),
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

        let auto_box = div()
            .flex_none()
            .size(px(14.))
            .rounded(px(3.))
            .border_1()
            .border_color(if self.auto_dispatch {
                rgb(theme::ACCENT_FILL)
            } else {
                rgb(theme::BORDER)
            })
            .bg(if self.auto_dispatch {
                rgb(theme::ACCENT_FILL)
            } else {
                rgb(theme::POPUP)
            })
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(10.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(theme::ON_ACCENT))
            .child(if self.auto_dispatch { "✓" } else { "" });

        let auto_row = div()
            .id("auto-dispatch-toggle")
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(4.))
            .py(px(4.))
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::HOVER)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_dispatch(cx)))
            .child(auto_box)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(theme::TEXT))
                    .child("自动派发 open issue 到 omp"),
            );

        let resume_box = div()
            .flex_none()
            .size(px(14.))
            .rounded(px(3.))
            .border_1()
            .border_color(if self.auto_resume {
                rgb(theme::ACCENT_FILL)
            } else {
                rgb(theme::BORDER)
            })
            .bg(if self.auto_resume {
                rgb(theme::ACCENT_FILL)
            } else {
                rgb(theme::POPUP)
            })
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(10.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(theme::ON_ACCENT))
            .child(if self.auto_resume { "✓" } else { "" });

        let resume_row = div()
            .id("auto-resume-toggle")
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(4.))
            .py(px(4.))
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::HOVER)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_resume(cx)))
            .child(resume_box)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(theme::TEXT))
                    .child("重启后自动继续已暂停任务"),
            );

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
            .child(self.filter_input.clone())
            .child(div().h(px(1.)).my(px(2.)).bg(rgb(theme::BORDER_SOFT)))
            .child(field_label("本地仓库路径（OMP 工作目录）"))
            .child(self.repo_dir_input.clone())
            .child(auto_row)
            .child(resume_row)
            .child(
                div()
                    .px(px(2.))
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(10.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child(format!("omp: {}", self.omp_program)),
            )
            .when(self.dispatch_error.is_some(), |element| {
                element.child(
                    div()
                        .px(px(2.))
                        .text_size(px(11.))
                        .line_height(px(16.))
                        .text_color(rgb(theme::ERROR))
                        .child(self.dispatch_error.clone().unwrap_or_default()),
                )
            });

        // Issue list.
        let list_content: Div = if visible.is_empty() {
            let message = if self.loading {
                "正在拉取 issues…"
            } else if self.issues.is_empty() {
                "没有可用 issue（PR 已过滤）。检查仓库名后点击刷新。"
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
                    let run_status = self
                        .runs
                        .get(&(self.repo.clone(), issue.number))
                        .map(|entry| entry.status);
                    let (run_label, run_color) = run_status
                        .map(run_status_style)
                        .unwrap_or(("", theme::TEXT_DIM));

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
                                }))
                                .when(run_status.is_some(), |element| {
                                    element.child(
                                        div()
                                            .flex_none()
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(run_color))
                                            .child(run_label),
                                    )
                                }),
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
            let issue_number = issue.number;
            let run_status = self
                .runs
                .get(&(self.repo.clone(), issue_number))
                .map(|entry| entry.status);
            let dispatch_label = match run_status {
                Some(RunStatus::Queued) => "排队中…",
                Some(RunStatus::Running) => "omp 修复中…",
                Some(RunStatus::Paused) => "继续修复",
                Some(_) => "重新派发",
                None => "交给 omp 修复",
            };
            let dispatch_disabled =
                matches!(run_status, Some(RunStatus::Queued | RunStatus::Running));
            let stop_visible =
                matches!(run_status, Some(RunStatus::Queued | RunStatus::Running));

            let mut dispatch_button = div()
                .id("dispatch-button")
                .flex_none()
                .px(px(10.))
                .py(px(5.))
                .rounded(px(6.))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD);
            if dispatch_disabled {
                dispatch_button = dispatch_button
                    .bg(rgb(theme::POPUP))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .text_color(rgb(theme::TEXT_MUTED));
            } else {
                dispatch_button = dispatch_button
                    .bg(rgb(theme::ACCENT_FILL))
                    .text_color(rgb(theme::ON_ACCENT))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.dispatch_issue(issue_number, cx)),
                    );
            }
            let dispatch_button = dispatch_button.child(dispatch_label);

            let stop_button = div()
                .id("stop-button")
                .flex_none()
                .px(px(10.))
                .py(px(5.))
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(theme::BORDER))
                .bg(rgb(theme::CARD))
                .text_size(px(12.))
                .text_color(rgb(theme::ERROR))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(theme::HOVER)))
                .child("停止")
                .on_click(cx.listener(move |this, _, _, cx| this.stop_run(issue_number, cx)));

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
                    .flex_none()
                    .ml(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .when(stop_visible, |element| element.child(stop_button))
                    .child(dispatch_button)
                    .child(
                        div()
                            .id("open-on-github")
                            .flex_none()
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
                                if let Some(url) =
                                    this.selected_issue().map(|issue| issue.html_url.clone())
                                {
                                    cx.open_url(&url);
                                }
                            })),
                    ),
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

    fn render_run_card(&self, issue: &Issue, cx: &mut Context<Self>) -> Div {
        let key = (self.repo.clone(), issue.number);
        let run = self.runs.get(&key);
        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(14.))
            .rounded(px(8.))
            .bg(rgb(theme::CARD))
            .border_1()
            .border_color(rgb(theme::BORDER_SOFT));

        let status_info = run.map(|entry| run_status_style(entry.status));
        let exit_info = run.and_then(|entry| entry.exit_code);
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child("OMP 自动修复"),
                    )
                    .when(status_info.is_some(), |element| {
                        let (label, color) = status_info.unwrap_or(("", theme::TEXT_MUTED));
                        element.child(
                            div()
                                .px(px(7.))
                                .py(px(1.))
                                .rounded_full()
                                .bg(rgba((color << 8) | 0x1F))
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(color))
                                .child(label),
                        )
                    }),
            )
            .when(exit_info.is_some(), |element| {
                let code = exit_info.unwrap_or(0);
                element.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(if code == 0 {
                            theme::OPEN
                        } else {
                            theme::ERROR
                        }))
                        .child(format!("退出码 {code}")),
                )
            });
        card = card.child(header);

        if let Some(entry) = run {
            let mut parts = vec![format!("分支 oopshelper/issue-{}", issue.number)];
            if entry.status == RunStatus::Queued {
                parts.push("排队等待本地 omp".to_string());
            } else {
                if let Some(started) = &entry.started_at {
                    parts.push(format!("开始 {started}"));
                }
                if let Some(finished) = &entry.finished_at {
                    parts.push(format!("结束 {finished}"));
                }
            }
            card = card.child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(parts.join(" · ")),
            );

            if entry.status == RunStatus::Paused {
                let issue_number = issue.number;
                card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(theme::PAUSED))
                                .child("omp 会话已暂停并保存在本地，可继续同一会话（重启后的自动继续由左侧开关控制）。"),
                        )
                        .child(
                            div()
                                .id(("resume-run-button", issue_number))
                                .flex_none()
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(px(6.))
                                .bg(rgb(theme::ACCENT_FILL))
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::ON_ACCENT))
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
                                .child("继续修复")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.resume_issue(issue_number, cx)
                                })),
                        ),
                );
            }

            let lines = tail_lines(&entry.output, 12);
            if lines.is_empty() {
                let placeholder = match entry.status {
                    RunStatus::Queued => "等待队列执行…",
                    RunStatus::Paused => "omp 会话已暂停，点击「继续修复」恢复同一会话。",
                    _ => "等待 omp RPC 输出…",
                };
                card = card.child(
                    div()
                        .w_full()
                        .p(px(10.))
                        .rounded(px(6.))
                        .bg(rgb(theme::FRAME))
                        .border_1()
                        .border_color(rgb(theme::BORDER_SOFT))
                        .text_size(px(11.))
                        .text_color(rgb(theme::TEXT_DIM))
                        .child(placeholder),
                );
            } else {
                card = card.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .p(px(10.))
                        .rounded(px(6.))
                        .bg(rgb(theme::FRAME))
                        .border_1()
                        .border_color(rgb(theme::BORDER_SOFT))
                        .font_family("Consolas")
                        .text_size(px(11.))
                        .line_height(px(17.))
                        .text_color(rgb(theme::TEXT))
                        .children(lines.into_iter().map(|line| div().w_full().child(line))),
                );
            }
            if let Some(log_path) = &entry.log_path {
                card = card.child(
                    div()
                        .text_size(px(10.))
                        .text_color(rgb(theme::TEXT_DIM))
                        .child(format!("完整日志：{}", log_path.to_string_lossy())),
                );
            }

            let publishable = entry.status == RunStatus::Done
                || entry.comment_url.is_some()
                || entry.closed_at.is_some();
            if publishable {
                let issue_number = issue.number;
                let confirm = self
                    .publish_confirm
                    .as_ref()
                    .filter(|confirm| confirm.repo == key.0 && confirm.number == issue_number)
                    .map(|confirm| confirm.action);
                let published = entry.comment_url.is_some();

                card = card.child(
                    div()
                        .h(px(1.))
                        .w_full()
                        .bg(rgb(theme::BORDER_SOFT))
                        .my(px(2.)),
                );
                card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child("发布到 GitHub"),
                        )
                        .when(published, |element| {
                            element.child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::OPEN))
                                    .child("已回复 Issue"),
                            )
                        })
                        .when(entry.publishing, |element| {
                            element.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme::ACCENT))
                                    .child("发布中…"),
                            )
                        }),
                );

                if !published {
                    card = card.child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(17.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(format!(
                                "发布时会把分支 oopshelper/issue-{issue_number} 合并到主分支并推送，创建并推送下一个 v* 标签（触发仓库的打包 Action），然后回复本 issue（附带 commit hash 与标签）。",
                            )),
                    );

                    let summary = entry.final_answer.trim();
                    let preview_lines: Vec<String> = if summary.is_empty() {
                        vec!["（omp 未返回文本总结，发布时将使用默认说明）".to_string()]
                    } else {
                        summary
                            .lines()
                            .take(8)
                            .map(|line| {
                                if line.chars().count() > 200 {
                                    let mut clipped: String = line.chars().take(200).collect();
                                    clipped.push('…');
                                    clipped
                                } else {
                                    line.to_string()
                                }
                            })
                            .collect()
                    };
                    card = card.child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .p(px(10.))
                            .rounded(px(6.))
                            .bg(rgb(theme::FRAME))
                            .border_1()
                            .border_color(rgb(theme::BORDER_SOFT))
                            .text_size(px(11.))
                            .line_height(px(17.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::TEXT_DIM))
                                    .child("回复内容预览（发布时自动补全 commit / tag）"),
                            )
                            .children(preview_lines.into_iter().map(|line| div().child(line))),
                    );

                    if !entry.publishing {
                        let publish_button = div()
                            .id(("publish-button", issue_number))
                            .px(px(10.))
                            .py(px(5.))
                            .rounded(px(6.))
                            .bg(rgb(theme::ACCENT_FILL))
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ON_ACCENT))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
                            .child("发布")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.begin_publish(issue_number, false, cx)
                            }));
                        let publish_close_button = div()
                            .id(("publish-close-button", issue_number))
                            .px(px(10.))
                            .py(px(5.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgb(theme::ACCENT_FILL))
                            .bg(rgb(theme::CARD))
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ACCENT))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(theme::HOVER)))
                            .child("发布并关闭 Issue")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.begin_publish(issue_number, true, cx)
                            }));
                        card = card.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(publish_button)
                                .child(publish_close_button),
                        );
                    }

                    if let Some(PublishAction::Publish { close }) = confirm {
                        card = card.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .p(px(10.))
                                .rounded(px(6.))
                                .bg(rgb(theme::POPUP))
                                .border_1()
                                .border_color(rgb(theme::ACCENT_FILL))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .line_height(px(18.))
                                        .text_color(rgb(theme::TEXT))
                                        .child(format!(
                                            "确认发布 issue #{issue_number}？将合并 oopshelper/issue-{issue_number} 到主分支、推送并创建 v* 标签（触发打包 Action）、回复本 issue{}。",
                                            if close { "，并关闭 issue" } else { "" }
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .id("confirm-publish-button")
                                                .px(px(10.))
                                                .py(px(5.))
                                                .rounded(px(6.))
                                                .bg(rgb(theme::ACCENT_FILL))
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(theme::ON_ACCENT))
                                                .cursor_pointer()
                                                .hover(|style| {
                                                    style.bg(rgb(theme::ACCENT_FILL_HOVER))
                                                })
                                                .child("确认发布")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.confirm_publish(cx)
                                                })),
                                        )
                                        .child(
                                            div()
                                                .id("cancel-publish-button")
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
                                                .child("取消")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.cancel_publish_confirm(cx)
                                                })),
                                        ),
                                ),
                        );
                    }
                } else {
                    let mut info_parts = Vec::new();
                    if let Some(base) = &entry.publish_base {
                        info_parts.push(format!("已合并到 {base}"));
                    }
                    if let Some(commit) = &entry.publish_commit {
                        info_parts.push(format!("提交 {}", short_hash(commit)));
                    }
                    if let Some(tag) = &entry.publish_tag {
                        info_parts.push(format!("标签 {tag}"));
                    }
                    if let Some(time) = &entry.commented_at {
                        info_parts.push(format!("回复于 {time}"));
                    }
                    if !info_parts.is_empty() {
                        card = card.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(theme::TEXT_MUTED))
                                .child(info_parts.join(" · ")),
                        );
                    }
                    if let Some(url) = &entry.comment_url {
                        let url = url.clone();
                        card = card.child(
                            div()
                                .id(("view-comment-button", issue_number))
                                .flex_none()
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(rgb(theme::BORDER))
                                .bg(rgb(theme::CARD))
                                .text_size(px(11.))
                                .text_color(rgb(theme::TEXT_MUTED))
                                .cursor_pointer()
                                .hover(|style| {
                                    style
                                        .bg(rgb(theme::HOVER))
                                        .text_color(rgb(theme::ACCENT))
                                })
                                .child("查看回复 ↗")
                                .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url))),
                        );
                    }
                    if let Some(closed_at) = &entry.closed_at {
                        card = card.child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(theme::CLOSED))
                                .child(format!("Issue 已关闭 · {closed_at}")),
                        );
                    } else if !entry.publishing {
                        card = card.child(
                            div()
                                .id(("close-issue-button", issue_number))
                                .flex_none()
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(rgb(theme::BORDER))
                                .bg(rgb(theme::CARD))
                                .text_size(px(12.))
                                .text_color(rgb(theme::CLOSED))
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(theme::HOVER)))
                                .child("关闭 Issue")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.begin_close_issue(issue_number, cx)
                                })),
                        );
                    }
                    if confirm == Some(PublishAction::CloseOnly) {
                        card = card.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .p(px(10.))
                                .rounded(px(6.))
                                .bg(rgb(theme::POPUP))
                                .border_1()
                                .border_color(rgb(theme::CLOSED))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(rgb(theme::TEXT))
                                        .child(format!("确认关闭 issue #{issue_number}？")),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .id("confirm-close-button")
                                                .px(px(10.))
                                                .py(px(5.))
                                                .rounded(px(6.))
                                                .bg(rgb(theme::CLOSED))
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(theme::ON_ACCENT))
                                                .cursor_pointer()
                                                .child("确认关闭")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.confirm_publish(cx)
                                                })),
                                        )
                                        .child(
                                            div()
                                                .id("cancel-close-button")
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
                                                .child("取消")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.cancel_publish_confirm(cx)
                                                })),
                                        ),
                                ),
                        );
                    }
                }

                if let Some(error) = &entry.publish_error {
                    card = card.child(
                        div()
                            .w_full()
                            .text_size(px(11.))
                            .line_height(px(17.))
                            .text_color(rgb(theme::ERROR))
                            .child(error.clone()),
                    );
                }
            }
        } else {
            if let Some(error) = &self.dispatch_error {
                card = card.child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(rgb(theme::ERROR))
                        .child(error.clone()),
                );
            }
            let repo_dir_text = self.repo_dir_input.read(cx).content().trim().to_string();
            let hint = if repo_dir_text.is_empty() {
                "尚未配置本地仓库。请在左侧填写 Git 仓库根目录，再点击右上角「交给 omp 修复」。"
                    .to_string()
            } else {
                format!(
                    "尚未派发。点击右上角「交给 omp 修复」后，omp 会在本地仓库创建并切换分支 oopshelper/issue-{} 进行修复（不会执行 git push）。",
                    issue.number
                )
            };
            card = card.child(
                div()
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(hint),
            );
        }

        card
    }

    fn render_detail(&self, issue: &Issue, cx: &mut Context<Self>) -> Div {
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
                    .child(self.render_run_card(issue, cx))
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
            if let Some((repo, number)) = &self.active_run {
                if repo == &self.repo {
                    parts.push(format!("omp RPC 修复中 #{number}"));
                }
            }
            if self.auto_dispatch {
                parts.push("自动派发 ON".to_string());
            }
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
                self.render_detail(issue, cx)
            } else {
                self.render_empty("选择一个 Issue", "从左侧列表选择 issue，查看正文、标签与时间信息。")
            }
        } else if self.issues.is_empty() {
            if self.loading {
                self.render_loading()
            } else {
                self.render_empty(
                    "没有可显示的 Issue",
                    "该仓库当前没有 issue（PR 已过滤）；可切换 Closed / All 或点击刷新。",
                )
            }
        } else if let Some(issue) = selected {
            self.render_detail(issue, cx)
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let maximized = window.is_maximized();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::FRAME))
            .text_color(rgb(theme::TEXT))
            .text_size(px(13.))
            .child(self.render_titlebar(maximized, cx))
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

    #[test]
    fn tail_lines_returns_bounded_tail() {
        let text = (0..20)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let lines = tail_lines(&text, 5);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "line 15");
        assert_eq!(lines[4], "line 19");
        assert!(tail_lines("", 5).is_empty());
    }

    #[test]
    fn initial_repo_defaults_to_oops_editor() {
        assert_eq!(initial_repo(None), "object-1ve/OopsEditor");
        assert_eq!(
            initial_repo(Some("zed-industries/zed".into())),
            "object-1ve/OopsEditor"
        );
        assert_eq!(
            initial_repo(Some("https://github.com/object-1ve/OopsEditor".into())),
            "object-1ve/OopsEditor"
        );
        assert_eq!(
            initial_repo(Some("https://github.com/foo/bar/".into())),
            "foo/bar"
        );
    }

    #[test]
    fn persisted_active_runs_become_paused_on_restart() {
        let issue = sample_issue();
        let text = serde_json::json!({
            "runs": [
                {
                    "repo": "o/r",
                    "number": 42,
                    "issue": issue,
                    "repo_dir": "D:/repo",
                    "status": "running",
                    "session_id": "11111111-1111-4111-8111-111111111111",
                    "output": "partial progress",
                    "exit_code": null,
                    "started_at": "10:00:00",
                    "finished_at": null,
                    "log_path": "D:/logs/r.log"
                },
                {
                    "repo": "o/r",
                    "number": 43,
                    "issue": issue,
                    "repo_dir": "D:/repo",
                    "status": "done",
                    "session_id": null,
                    "output": "finished",
                    "exit_code": 0,
                    "started_at": "10:00:00",
                    "finished_at": "10:05:00",
                    "log_path": null
                }
            ]
        })
        .to_string();
        let loaded = parse_persisted_runs(&text);
        assert_eq!(loaded.len(), 2);
        let (repo, number, running) = &loaded[0];
        assert_eq!(repo, "o/r");
        assert_eq!(*number, 42);
        assert_eq!(running.status, RunStatus::Paused);
        assert_eq!(
            running.session_id.as_deref(),
            Some("11111111-1111-4111-8111-111111111111")
        );
        assert_eq!(running.output, "partial progress");
        assert_eq!(running.log_path.as_deref(), Some(std::path::Path::new("D:/logs/r.log")));
        assert_eq!(loaded[1].2.status, RunStatus::Done);
        assert!(parse_persisted_runs("not json").is_empty());
    }

    #[test]
    fn persisted_publish_state_is_restored() {
        let issue = sample_issue();
        let text = serde_json::json!({
            "runs": [{
                "repo": "o/r",
                "number": 42,
                "issue": issue,
                "repo_dir": "D:/repo",
                "status": "done",
                "session_id": "11111111-1111-4111-8111-111111111111",
                "output": "log",
                "final_answer": "修复总结",
                "exit_code": 0,
                "started_at": "10:00:00",
                "finished_at": "10:05:00",
                "log_path": null,
                "publish_base": "main",
                "publish_commit": "cda6d61f13a9ea4416c97ec705d048403f2b7558",
                "publish_tag": "v0.2.35",
                "comment_id": 77,
                "comment_url": "https://github.com/o/r/issues/42#issuecomment-77",
                "commented_at": "10:06:00",
                "closed_at": "10:06:01",
                "publish_error": null
            }]
        })
        .to_string();
        let loaded = parse_persisted_runs(&text);
        assert_eq!(loaded.len(), 1);
        let entry = &loaded[0].2;
        assert_eq!(entry.final_answer, "修复总结");
        assert_eq!(entry.publish_base.as_deref(), Some("main"));
        assert_eq!(
            entry.publish_commit.as_deref(),
            Some("cda6d61f13a9ea4416c97ec705d048403f2b7558")
        );
        assert_eq!(entry.publish_tag.as_deref(), Some("v0.2.35"));
        assert_eq!(entry.comment_id, Some(77));
        assert_eq!(
            entry.comment_url.as_deref(),
            Some("https://github.com/o/r/issues/42#issuecomment-77")
        );
        assert_eq!(entry.commented_at.as_deref(), Some("10:06:00"));
        assert_eq!(entry.closed_at.as_deref(), Some("10:06:01"));
        assert!(!entry.publishing);
    }

    #[test]
    fn validates_local_repo_path() {
        assert!(validate_local_repo("").is_err());
        assert!(validate_local_repo("D:\\definitely-not-a-real-path-oopshelper").is_err());

        let dir = std::env::temp_dir().join(format!("oopshelper-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(validate_local_repo(dir.to_string_lossy().as_ref()).is_err());
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        let quoted = format!("\"{}\"", dir.to_string_lossy());
        assert_eq!(validate_local_repo(&quoted).unwrap(), dir);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
