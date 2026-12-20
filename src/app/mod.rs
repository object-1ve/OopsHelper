//! OopsHelper application: state, controller logic and GPUI views.
//!
//! Module layout:
//! - `mod.rs`: shared data structs, `OopsHelper` state, `new()`, issue fetching/filtering
//! - `persistence.rs`: config/runs load & save, artifact paths, repo validation
//! - `runs.rs`: omp dispatch queue, polling, stop/pause/resume, graceful shutdown
//! - `publish.rs`: merge/tag/push/reply/close publish actions
//! - `widgets.rs`: small shared UI and pure helper functions
//! - `titlebar.rs`: custom titlebar, window buttons, top action bar
//! - `sidebar.rs`: left sidebar (repo/filters/issue list)
//! - `detail.rs`: issue detail view and omp run card
//! - `settings.rs`: settings modal (GitHub token persistence)
//! - `shell.rs`: main layout, empty/loading/error states, status bar, `Render` impl
//! - `tests.rs`: unit tests

mod detail;
mod persistence;
mod publish;
mod runs;
mod settings;
mod shell;
mod sidebar;
#[cfg(test)]
mod tests;
mod titlebar;
mod widgets;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::Instant;

use gpui::{AnyWindowHandle, Context, Entity, ScrollHandle, point, prelude::*, px};
use serde::{Deserialize, Serialize};

use crate::github::{self, FetchResult, Issue};
use crate::input::TextInput;
use crate::omp::{self, RunControl, RunStatus};

use self::persistence::{load_config, load_persisted_runs, validate_local_repo};
use self::widgets::{issue_matches, now_hms};

const PAGE_SIZE: u32 = 50;
const DEFAULT_REPO: &str = "object-1ve/OopsEditor";
/// Placeholder defaults used during early development; ignored when loading saved config.
const LEGACY_DEFAULT_REPOS: [&str; 1] = ["zed-industries/zed"];

/// Effective GitHub token: settings token first, then the `GITHUB_TOKEN` env var.
fn resolve_token(saved: Option<&str>, env: Option<&str>) -> Option<String> {
    saved
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .or_else(|| env.map(str::trim).filter(|token| !token.is_empty()))
        .map(str::to_string)
}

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
    /// GitHub token saved from the settings modal (stored as plain text in config.json).
    #[serde(default)]
    token: Option<String>,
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

pub struct OopsHelper {
    repo_input: Entity<TextInput>,
    token_input: Entity<TextInput>,
    filter_input: Entity<TextInput>,
    repo_dir_input: Entity<TextInput>,
    env_token: Option<String>,
    saved_token: Option<String>,
    settings_open: bool,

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
        let saved_token = saved
            .token
            .as_deref()
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_string);

        let repo_input = cx.new(|cx| {
            TextInput::new("owner/repo，如 object-1ve/OopsEditor", repo.clone(), cx)
        });
        let token_input = cx.new(|cx| {
            TextInput::new_secret(
                "ghp_... 或 github_pat_...",
                saved_token.clone().unwrap_or_default(),
                cx,
            )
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
            saved_token,
            settings_open: false,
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

    pub(super) fn selected_issue(&self) -> Option<&Issue> {
        let id = self.selected_id?;
        self.issues.iter().find(|issue| issue.id == id)
    }

    pub(super) fn current_token(&self) -> Option<String> {
        resolve_token(self.saved_token.as_deref(), self.env_token.as_deref())
    }

    fn apply_rate(&mut self, data: &FetchResult) {
        if let (Some(remaining), Some(limit)) = (data.rate_remaining, data.rate_limit) {
            self.rate = Some((remaining, limit));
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
        let token = self.current_token();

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
        let token = self.current_token();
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

    pub(super) fn visible_issues<'a>(&'a self, cx: &mut Context<Self>) -> Vec<&'a Issue> {
        let query = self.filter_input.read(cx).content().trim().to_lowercase();
        self.issues
            .iter()
            .filter(|issue| issue_matches(issue, &query))
            .collect()
    }
}
