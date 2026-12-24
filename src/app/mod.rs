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
//! - `settings.rs`: settings modal (left sidebar: platform tokens, repos, update, about)
//! - `repo_path.rs`: on-demand local repo path prompt (manual input or directory picker)
//! - `update.rs`: in-app software update (check, download, cancel, apply on restart)
//! - `changelog.rs`: changelog overlay (bundled CHANGELOG.md, opened from settings)
//! - `shell.rs`: main layout, empty/loading/error states, status bar, `Render` impl
//! - `tests.rs`: unit tests

mod changelog;
mod detail;
mod issue_content;
mod markdown;
mod message;
mod persistence;
mod poll;
mod publish;
mod release;
mod repo_path;
mod runs;
mod settings;
mod shell;
mod sidebar;
#[cfg(test)]
mod tests;
mod titlebar;
mod token;
mod update;
mod widgets;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use gpui::{AnyWindowHandle, Context, Entity, ScrollHandle, Subscription, point, prelude::*, px};
use serde::{Deserialize, Serialize};

use crate::forge::{self, Issue, IssueComment, IssueNumber, Platform};
use crate::input::TextInput;
use crate::omp::{self, RunControl, RunStatus};
use crate::updater;

use self::persistence::{
    append_poll_log, load_config, load_persisted_runs, validate_local_repo,
};
use self::runs::{prune_queued_runs, sync_run_issue_states};
use self::poll::{clamp_poll_interval_secs, DEFAULT_POLL_INTERVAL_SECS};
use self::release::{
    normalize_release_interval_secs, normalize_release_min_commits,
    DEFAULT_AUTO_RELEASE_INTERVAL_SECS, DEFAULT_AUTO_RELEASE_MIN_COMMITS,
};
use self::issue_content::ImageState;
use self::message::Message;
use self::settings::SettingsTab;
use self::update::UpdateStage;
use self::widgets::{issue_matches, now_hms};

const PAGE_SIZE: u32 = 50;
const DEFAULT_REPO: &str = "object-1ve/OopsEditor";
/// Placeholder defaults used during early development; ignored when loading saved config.
const LEGACY_DEFAULT_REPOS: [&str; 1] = ["zed-industries/zed"];

/// Effective token: settings token first, then the platform env var.
fn resolve_token(saved: Option<&str>, env: Option<&str>) -> Option<String> {
    saved
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .or_else(|| env.map(str::trim).filter(|token| !token.is_empty()))
        .map(str::to_string)
}

fn initial_repo(saved: Option<String>) -> String {
    saved
        .and_then(|repo| forge::normalize_repo(&repo))
        .filter(|repo| !LEGACY_DEFAULT_REPOS.contains(&repo.as_str()))
        .unwrap_or_else(|| DEFAULT_REPO.to_string())
}

/// Load per-repo local clone directories, normalizing keys and migrating the
/// legacy single `local_repo_dir` into the active repo when needed.
fn normalize_repo_dirs(
    saved_dirs: Option<HashMap<String, String>>,
    legacy_local_dir: Option<&str>,
    current_repo: &str,
) -> HashMap<String, String> {
    let mut dirs = HashMap::new();
    if let Some(saved_dirs) = saved_dirs {
        for (repo, dir) in saved_dirs {
            if let Some(repo) = forge::normalize_repo(&repo) {
                let dir = dir.trim().to_string();
                if !dir.is_empty() {
                    dirs.insert(repo, dir);
                }
            }
        }
    }
    if let Some(legacy) = legacy_local_dir.map(str::trim).filter(|dir| !dir.is_empty()) {
        dirs.entry(current_repo.to_string())
            .or_insert_with(|| legacy.to_string());
    }
    dirs
}

/// Normalize per-repo polling switches: every configured repo gets a value
/// (default enabled) and removed repos are dropped.
fn normalize_repo_polling(
    saved: Option<HashMap<String, bool>>,
    repos: &[String],
) -> HashMap<String, bool> {
    let saved = saved.unwrap_or_default();
    repos
        .iter()
        .map(|repo| {
            (
                repo.clone(),
                saved.get(repo).copied().unwrap_or(true),
            )
        })
        .collect()
}

/// Normalize, dedupe and order configured repos; the active repo is always present.
fn normalize_repo_list(repos: Vec<String>, current: &str) -> Vec<String> {
    let mut normalized: Vec<String> = Vec::new();
    for repo in repos {
        if let Some(repo) = forge::normalize_repo(&repo) {
            if !normalized.contains(&repo) {
                normalized.push(repo);
            }
        }
    }
    if !normalized.iter().any(|repo| repo == current) {
        normalized.insert(0, current.to_string());
    }
    normalized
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
    /// Configured repositories (normalized `owner/repo`), switchable from the sidebar.
    #[serde(default)]
    repos: Option<Vec<String>>,
    state: Option<String>,
    local_repo_dir: Option<String>,
    /// Per-repo local clone directories, keyed by normalized `owner/repo`.
    #[serde(default)]
    repo_dirs: Option<HashMap<String, String>>,
    /// Per-repo scheduled issue polling switches, keyed by normalized repo
    /// (missing entries default to enabled).
    #[serde(default)]
    repo_polling: Option<HashMap<String, bool>>,
    auto_dispatch: Option<bool>,
    auto_resume: Option<bool>,
    #[serde(default)]
    auto_poll: Option<bool>,
    /// Active-window issue poll interval in seconds (10–3600, default 60).
    #[serde(default)]
    poll_interval_secs: Option<u64>,
    /// Automatic publish toggle and trigger conditions.
    #[serde(default)]
    auto_release: Option<bool>,
    #[serde(default)]
    auto_release_interval_secs: Option<u64>,
    #[serde(default)]
    auto_release_min_commits: Option<u64>,
    #[serde(default)]
    auto_release_close: Option<bool>,
    /// Unix timestamp of the last successful release per normalized repo.
    #[serde(default)]
    last_release_at: Option<HashMap<String, u64>>,
    /// GitHub token saved from the settings modal (stored as plain text in config.json).
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    gitlab_token: Option<String>,
    #[serde(default)]
    gitee_token: Option<String>,
    /// Configured omp executable path; empty/None means auto-detect.
    #[serde(default)]
    omp_program: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct PersistedRun {
    repo: String,
    number: IssueNumber,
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
    /// Total active running seconds, stored so the duration survives restarts.
    #[serde(default)]
    elapsed_secs: u64,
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
    /// Accumulated active running time of finished segments (seconds).
    elapsed_secs: u64,
    /// Start of the live running segment; folded into `elapsed_secs` when it ends.
    active_since: Option<Instant>,
    log_path: Option<PathBuf>,
    /// Scroll state for the omp session transcript panel.
    scroll: ScrollHandle,
    /// Session item keys whose details are expanded in the transcript.
    pub(super) expanded_session: HashSet<String>,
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
            elapsed_secs: 0,
            active_since: None,
            log_path: None,
            scroll: ScrollHandle::new(),
            expanded_session: HashSet::new(),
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

    /// Total active running time: finished segments plus the live segment.
    pub(super) fn total_elapsed_secs(&self) -> u64 {
        self.elapsed_secs
            + self
                .active_since
                .map(|since| since.elapsed().as_secs())
                .unwrap_or(0)
    }

    /// Start timing the live running segment (no-op if already timing).
    pub(super) fn start_timing(&mut self) {
        if self.active_since.is_none() {
            self.active_since = Some(Instant::now());
        }
    }

    /// Fold the live segment into `elapsed_secs` and stop timing.
    pub(super) fn finish_timing(&mut self) {
        if let Some(since) = self.active_since.take() {
            self.elapsed_secs += since.elapsed().as_secs();
        }
    }
}

/// Loaded replies/detail state for one issue in the right-hand content area.
#[derive(Default)]
struct IssueDetail {
    /// `Issue.updated_at` snapshot the current comments were fetched for.
    issue_updated_at: String,
    issue_comments: u32,
    loading: bool,
    loaded: bool,
    error: Option<String>,
    comments: Vec<IssueComment>,
}

/// Per-repository issue cache and polling state for the unified multi-repo list.
#[derive(Default)]
struct RepoPoll {
    issues: Vec<Issue>,
    last_attempt: Option<Instant>,
    failures: u32,
    error: Option<String>,
    generation: u64,
    loading: bool,
    loading_more: bool,
    has_more: bool,
    page: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PublishAction {
    Publish { close: bool },
    CloseOnly,
}

#[derive(Clone)]
struct PublishConfirm {
    /// `(repo, issue number)` pairs covered by this confirmation.
    keys: Vec<(String, IssueNumber)>,
    action: PublishAction,
    /// Batch confirms render as a modal overlay; single ones inline in the run card.
    batch: bool,
}

/// Action resumed after the user saves a missing local repo path.
#[derive(Clone)]
enum RepoPathAction {
    Dispatch { key: (String, IssueNumber) },
    Resume { key: (String, IssueNumber) },
    Publish { key: (String, IssueNumber), close: bool },
    BatchPublish { close: bool },
    AutoDispatch,
}

/// On-demand modal asking for the local Git clone directory of one repo.
#[derive(Clone)]
struct RepoPathPrompt {
    repo: String,
    action: RepoPathAction,
    error: Option<String>,
    picking: bool,
}

pub struct OopsHelper {
    token_inputs: HashMap<Platform, Entity<TextInput>>,
    filter_input: Entity<TextInput>,
    /// Input inside the on-demand local repo path modal.
    repo_path_input: Entity<TextInput>,
    repo_path_prompt: Option<RepoPathPrompt>,
    settings_repo_input: Entity<TextInput>,
    settings_repo_picking: bool,
    poll_interval_input: Entity<TextInput>,
    auto_release_interval_input: Entity<TextInput>,
    auto_release_commits_input: Entity<TextInput>,
    /// Per-repo local path inputs shown in Settings → 仓库, keyed by repo key.
    settings_dir_inputs: HashMap<String, (Entity<TextInput>, Subscription)>,
    env_tokens: HashMap<Platform, String>,
    saved_tokens: HashMap<Platform, String>,
    /// Tokens retrieved from the platform CLI (e.g. `gh auth token`), used when
    /// no token is configured or after a configured token expires.
    auto_tokens: HashMap<Platform, String>,
    settings_open: bool,
    settings_tab: SettingsTab,
    settings_error: Option<String>,
    changelog_open: bool,
    changelog_collapsed: HashSet<String>,
    update_stage: UpdateStage,
    update_cancel: Option<Arc<AtomicBool>>,
    update_generation: u64,
    update_apply_error: Option<String>,

    /// Effective omp executable used when spawning runs.
    omp_program: String,
    /// User-configured omp path (empty = auto-detect).
    omp_program_setting: String,
    omp_program_input: Entity<TextInput>,
    auto_dispatch: bool,
    auto_resume: bool,
    auto_poll: bool,
    poll_interval_secs: u64,
    auto_release: bool,
    auto_release_interval_secs: u64,
    auto_release_min_commits: u64,
    auto_release_close: bool,
    last_release_at: HashMap<String, u64>,
    auto_release_in_flight: bool,
    auto_release_last_attempt: Option<Instant>,
    auto_release_error: Option<String>,
    window_active: bool,
    poll_in_flight_repo: Option<String>,
    poll_etags: HashMap<(String, String), String>,
    repo_polls: HashMap<String, RepoPoll>,
    /// True while open issues are being re-fetched before dispatching the next
    /// queued run after a completed run.
    dispatch_refresh_in_flight: bool,
    shutting_down: bool,
    allow_close: bool,
    window_handle: Option<AnyWindowHandle>,
    last_persist: Option<Instant>,
    dispatch_error: Option<String>,
    /// Transient bottom message shown after actions such as copying a session ID.
    message: Option<Message>,
    publish_confirm: Option<PublishConfirm>,
    /// `(repo, issue number)` keys ticked in the sidebar for batch publish / close.
    batch_selected: HashSet<(String, IssueNumber)>,
    runs: HashMap<(String, IssueNumber), RunEntry>,
    queue: VecDeque<(String, IssueNumber)>,
    active_run: Option<(String, IssueNumber)>,
    /// Cached replies for the right-hand issue detail view.
    issue_details: HashMap<(String, IssueNumber), IssueDetail>,
    /// Downloaded/loading images keyed by URL for inline issue/reply rendering.
    images: HashMap<String, ImageState>,

    state_filter: StateFilter,
    repos: Vec<String>,
    repo_dirs: HashMap<String, String>,
    /// Scheduled issue polling switch per configured repo (default true).
    repo_polling: HashMap<String, bool>,
    selected: Option<(String, IssueNumber)>,

    error: Option<String>,
    last_loaded: Option<String>,

    list_scroll: ScrollHandle,
    detail_scroll: ScrollHandle,
    changelog_scroll: ScrollHandle,
}

impl OopsHelper {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let saved = load_config();
        let saved_repos = saved.repos.clone().unwrap_or_default();
        let repo = match saved.repo.clone() {
            Some(raw) => initial_repo(Some(raw)),
            None => saved_repos
                .iter()
                .find_map(|repo| forge::normalize_repo(repo))
                .unwrap_or_else(|| DEFAULT_REPO.to_string()),
        };
        let repos = normalize_repo_list(saved_repos, &repo);
        let repo_dirs =
            normalize_repo_dirs(saved.repo_dirs.clone(), saved.local_repo_dir.as_deref(), &repo);
        let repo_polling = normalize_repo_polling(saved.repo_polling.clone(), &repos);
        let state_filter = match saved.state.as_deref() {
            Some("closed") => StateFilter::Closed,
            Some("all") => StateFilter::All,
            _ => StateFilter::Open,
        };
        let mut env_tokens = HashMap::new();
        for platform in Platform::ALL {
            if let Ok(token) = std::env::var(platform.token_env()) {
                let token = token.trim().to_string();
                if !token.is_empty() {
                    env_tokens.insert(platform, token);
                }
            }
        }
        let mut saved_tokens = HashMap::new();
        let saved_values = [
            (Platform::GitHub, saved.token.as_deref()),
            (Platform::GitLab, saved.gitlab_token.as_deref()),
            (Platform::Gitee, saved.gitee_token.as_deref()),
        ];
        for (platform, value) in saved_values {
            if let Some(token) = value
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(str::to_string)
            {
                saved_tokens.insert(platform, token);
            }
        }

        let settings_repo_input = cx.new(|cx| {
            TextInput::new(
                "github.com/owner/repo、gitlab.com/owner/repo 或 gitee.com/owner/repo",
                "",
                cx,
            )
        });
        let mut token_inputs = HashMap::new();
        for platform in Platform::ALL {
            let value = saved_tokens.get(&platform).cloned().unwrap_or_default();
            let input = cx.new(|cx| {
                TextInput::new_secret(platform.token_placeholder(), value, cx)
            });
            token_inputs.insert(platform, input);
        }
        let filter_input =
            cx.new(|cx| TextInput::new("筛选标题 / 编号 / 作者 / 标签", "", cx));
        let auto_dispatch = saved.auto_dispatch.unwrap_or(false);
        let auto_resume = saved.auto_resume.unwrap_or(false);
        let auto_poll = saved.auto_poll.unwrap_or(false);
        let poll_interval_secs = saved
            .poll_interval_secs
            .map(clamp_poll_interval_secs)
            .unwrap_or(DEFAULT_POLL_INTERVAL_SECS);
        let auto_release = saved.auto_release.unwrap_or(false);
        let auto_release_interval_secs = saved
            .auto_release_interval_secs
            .map(normalize_release_interval_secs)
            .unwrap_or(DEFAULT_AUTO_RELEASE_INTERVAL_SECS);
        let auto_release_min_commits = saved
            .auto_release_min_commits
            .map(normalize_release_min_commits)
            .unwrap_or(DEFAULT_AUTO_RELEASE_MIN_COMMITS);
        let auto_release_close = saved.auto_release_close.unwrap_or(false);
        let last_release_at = saved.last_release_at.unwrap_or_default();
        let omp_program_setting = saved
            .omp_program
            .clone()
            .unwrap_or_default()
            .trim()
            .to_string();
        let omp_program = omp::effective_omp_program(Some(&omp_program_setting));
        let omp_program_input = cx.new(|cx| {
            TextInput::new(
                "omp 可执行文件路径，留空自动检测",
                omp_program_setting.clone(),
                cx,
            )
        });
        let repo_path_input = cx.new(|cx| {
            TextInput::new("本地仓库路径，如 D:\\repos\\my-repo", "", cx)
        });
        let poll_interval_input = cx.new(|cx| {
            TextInput::new(
                "拉取间隔（秒）",
                poll_interval_secs.to_string(),
                cx,
            )
        });
        let auto_release_interval_input = cx.new(|cx| {
            TextInput::new(
                "发版间隔（秒，0 表示不按时间触发）",
                auto_release_interval_secs.to_string(),
                cx,
            )
        });
        let auto_release_commits_input = cx.new(|cx| {
            TextInput::new(
                "待发布 commit 数（0 表示不按数量触发）",
                auto_release_min_commits.to_string(),
                cx,
            )
        });
        cx.observe(&filter_input, |_, _, cx| cx.notify()).detach();

        let mut runs = HashMap::new();
        for (repo, number, entry) in load_persisted_runs() {
            runs.insert((repo, number), entry);
        }

        let mut this = Self {
            token_inputs,
            filter_input,
            repo_path_input,
            repo_path_prompt: None,
            settings_repo_input,
            settings_repo_picking: false,
            poll_interval_input,
            auto_release_interval_input,
            auto_release_commits_input,
            settings_dir_inputs: HashMap::new(),
            env_tokens,
            saved_tokens,
            auto_tokens: HashMap::new(),
            settings_open: false,
            settings_tab: SettingsTab::default(),
            settings_error: None,
            changelog_open: false,
            changelog_collapsed: HashSet::new(),
            update_stage: UpdateStage::default(),
            update_cancel: None,
            update_generation: 0,
            update_apply_error: updater::take_apply_error(),
            omp_program,
            omp_program_setting,
            omp_program_input,
            auto_dispatch,
            auto_resume,
            auto_poll,
            poll_interval_secs,
            auto_release,
            auto_release_interval_secs,
            auto_release_min_commits,
            auto_release_close,
            last_release_at,
            auto_release_in_flight: false,
            auto_release_last_attempt: None,
            auto_release_error: None,
            window_active: true,
            poll_in_flight_repo: None,
            poll_etags: HashMap::new(),
            repo_polls: HashMap::new(),
            dispatch_refresh_in_flight: false,
            shutting_down: false,
            allow_close: false,
            window_handle: None,
            last_persist: None,
            dispatch_error: None,
            message: None,
            publish_confirm: None,
            batch_selected: HashSet::new(),
            runs,
            queue: VecDeque::new(),
            active_run: None,
            issue_details: HashMap::new(),
            images: HashMap::new(),
            state_filter,
            repos,
            repo_dirs,
            repo_polling,
            selected: None,
            error: None,
            last_loaded: None,
            list_scroll: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            changelog_scroll: ScrollHandle::new(),
        };
        cx.on_app_quit(|this, cx| {
            this.begin_shutdown(cx);
            async {}
        })
        .detach();
        this.merge_persisted_issues();
        this.refresh(cx);
        if this.auto_resume {
            this.queue_paused_runs(cx);
        }
        this.start_update_check(false, cx);
        this.start_poll_loop(cx);
        this
    }

    pub fn set_window_handle(&mut self, handle: AnyWindowHandle) {
        self.window_handle = Some(handle);
    }

    pub(super) fn is_selected(&self, repo: &str, number: &IssueNumber) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|(selected_repo, selected_number)| {
                selected_repo == repo && selected_number == number
            })
    }

    pub(super) fn total_issue_count(&self) -> usize {
        self.repos
            .iter()
            .filter_map(|repo| self.repo_polls.get(repo))
            .map(|poll| poll.issues.len())
            .sum()
    }

    pub(super) fn is_loading(&self) -> bool {
        self.repos.iter().any(|repo| {
            self.repo_polls
                .get(repo)
                .is_some_and(|poll| poll.loading)
        })
    }

    pub(super) fn is_loading_more(&self) -> bool {
        self.repos.iter().any(|repo| {
            self.repo_polls
                .get(repo)
                .is_some_and(|poll| poll.loading_more)
        })
    }

    pub(super) fn any_has_more(&self) -> bool {
        self.repos.iter().any(|repo| {
            self.repo_polls
                .get(repo)
                .is_some_and(|poll| poll.has_more)
        })
    }

    fn run_priority(&self, repo: &str, number: &IssueNumber) -> u8 {
        match self
            .runs
            .get(&(repo.to_string(), number.clone()))
            .map(|entry| entry.status)
        {
            Some(RunStatus::Paused) => 0,
            Some(RunStatus::Stopped | RunStatus::Queued | RunStatus::Running) => 1,
            _ => 2,
        }
    }

    /// All loaded issues across configured repos: paused/active runs first,
    /// then newest `updated_at` first.
    pub(super) fn all_issues(&self) -> Vec<(&str, &Issue)> {
        let mut items: Vec<(&str, &Issue)> = Vec::new();
        for repo in &self.repos {
            if let Some(poll) = self.repo_polls.get(repo) {
                for issue in &poll.issues {
                    items.push((repo.as_str(), issue));
                }
            }
        }
        items.sort_by(|(repo_a, issue_a), (repo_b, issue_b)| {
            let priority_a = self.run_priority(repo_a, &issue_a.number);
            let priority_b = self.run_priority(repo_b, &issue_b.number);
            priority_a
                .cmp(&priority_b)
                .then_with(|| issue_b.updated_at.cmp(&issue_a.updated_at))
        });
        items
    }

    pub(super) fn selected_issue(&self) -> Option<(&str, &Issue)> {
        let (repo, number) = self.selected.as_ref()?;
        let issue = self
            .repo_polls
            .get(repo)
            .and_then(|poll| poll.issues.iter().find(|issue| &issue.number == number))
            .or_else(|| {
                self.runs
                    .get(&(repo.clone(), number.clone()))
                    .map(|entry| &entry.issue)
            });
        issue.map(|issue| (repo.as_str(), issue))
    }

    /// Keep the current selection if it still exists; otherwise select the
    /// first issue of the unified list.
    pub(super) fn ensure_selection(&mut self) {
        if let Some((repo, number)) = &self.selected {
            let exists = self
                .repo_polls
                .get(repo)
                .is_some_and(|poll| poll.issues.iter().any(|issue| &issue.number == number));
            if exists {
                return;
            }
        }
        self.selected = self
            .all_issues()
            .first()
            .map(|(repo, issue)| (repo.to_string(), issue.number.clone()));
    }

    /// Validate and return the configured local clone directory for `repo`.
    pub(super) fn repo_dir_for(&self, repo: &str) -> Result<PathBuf, String> {
        let raw = self.repo_dirs.get(repo).cloned().unwrap_or_default();
        validate_local_repo(&raw).map_err(|message| format!("{repo}：{message}"))
    }

    /// Resolve the local clone directory for a run, preferring the configured
    /// per-repo path and falling back to the path stored on the run entry.
    pub(super) fn resolve_run_repo_dir(
        &mut self,
        key: &(String, IssueNumber),
    ) -> Result<PathBuf, String> {
        if let Ok(dir) = self.repo_dir_for(&key.0) {
            if let Some(entry) = self.runs.get_mut(key) {
                entry.repo_dir = dir.clone();
            }
            return Ok(dir);
        }
        if let Some(entry) = self.runs.get(key) {
            if entry.repo_dir.is_dir() && entry.repo_dir.join(".git").exists() {
                return Ok(entry.repo_dir.clone());
            }
        }
        Err(format!("未配置有效的本地仓库路径：{}", key.0))
    }

    pub(super) fn token_for_platform(&self, platform: Platform) -> Option<String> {
        token::resolve_effective_token(
            self.auto_tokens.get(&platform).map(String::as_str),
            self.saved_tokens.get(&platform).map(String::as_str),
            self.env_tokens.get(&platform).map(String::as_str),
        )
    }

    pub(super) fn current_token_for(&self, repo: &str) -> Option<String> {
        self.token_for_platform(Platform::from_repo(repo))
    }

    /// Refresh every configured repo with the active state filter. Re-entrant:
    /// each repo's generation increments so stale in-flight responses are
    /// discarded.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.dispatch_error = None;
        self.publish_confirm = None;
        self.selected = None;
        self.save_config(cx);
        self.list_scroll.set_offset(point(px(0.), px(0.)));
        self.detail_scroll.set_offset(point(px(0.), px(0.)));

        for repo in self.repos.clone() {
            self.refresh_repo(repo, cx);
        }
        cx.notify();
    }

    /// Reload page 1 of a single repo with the active state filter.
    pub(super) fn refresh_repo(&mut self, repo: String, cx: &mut Context<Self>) {
        let state = self.state_filter.query().to_string();
        let platform = Platform::from_repo(&repo);
        let token = self.current_token_for(&repo);
        self.poll_etags.remove(&(repo.clone(), state.clone()));
        let generation = {
            let poll = self.repo_polls.entry(repo.clone()).or_default();
            poll.generation = poll.generation.wrapping_add(1);
            poll.failures = 0;
            poll.error = None;
            poll.last_attempt = Some(Instant::now());
            poll.loading = true;
            poll.loading_more = false;
            poll.has_more = false;
            poll.page = 1;
            poll.issues.clear();
            poll.generation
        };
        self.merge_persisted_issues();
        self.ensure_selection();
        let started_at = Instant::now();
        append_poll_log(&format!(
            "[REFRESH START] repo={repo} state={state} window={} configured={}s",
            if self.window_active { "active" } else { "background" },
            self.poll_interval_secs,
        ));

        let repo_for_task = repo.clone();
        let state_for_task = state.clone();
        cx.spawn(async move |this, cx| {
            let (result, refreshed) = cx
                .background_spawn(async move {
                    token::with_token_refresh(
                        platform,
                        token,
                        token::cli_token,
                        |token| {
                            forge::fetch_issues(
                                &repo_for_task,
                                &state_for_task,
                                1,
                                PAGE_SIZE,
                                token,
                                None,
                                None,
                            )
                        },
                        |err| err.as_str(),
                    )
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if let Some(token) = refreshed {
                    this.auto_tokens.insert(platform, token);
                }
                let duration_ms = started_at.elapsed().as_millis();
                let current_generation = this.repo_polls.get(&repo).map(|poll| poll.generation);
                if current_generation != Some(generation) || !this.repos.contains(&repo) {
                    append_poll_log(&format!(
                        "[REFRESH DISCARD] repo={repo} state={state} reason=generation_or_repo_changed duration_ms={duration_ms}"
                    ));
                    return;
                }
                if let Some(poll) = this.repo_polls.get_mut(&repo) {
                    poll.loading = false;
                }
                if this.state_filter.query() != state {
                    append_poll_log(&format!(
                        "[REFRESH DISCARD] repo={repo} state={state} reason=state_filter_changed duration_ms={duration_ms}"
                    ));
                    cx.notify();
                    return;
                }
                match result {
                    Ok(data) => {
                        let incoming = data.issues.len();
                        let has_more = data.has_more;
                        let complete_open = state == "open" && !has_more;
                        let synced = sync_run_issue_states(
                            &mut this.runs,
                            &repo,
                            &data.issues,
                            complete_open,
                        );
                        let pruned = prune_queued_runs(
                            &mut this.runs,
                            &mut this.queue,
                            &repo,
                            &data.issues,
                            complete_open,
                        );
                        if let Some(etag) = data.etag.clone() {
                            this.poll_etags.insert((repo.clone(), state.clone()), etag);
                        }
                        if let Some(poll) = this.repo_polls.get_mut(&repo) {
                            poll.has_more = data.has_more;
                            poll.page = 1;
                            poll.issues = data.issues;
                            poll.error = None;
                            poll.failures = 0;
                        }
                        if pruned > 0 || synced {
                            this.persist_runs(true);
                        }
                        this.merge_persisted_issues();
                        this.ensure_selection();
                        this.ensure_selected_detail(cx);
                        this.last_loaded = Some(now_hms());
                        this.save_config(cx);
                        this.auto_dispatch_pending(cx);
                        let total = this
                            .repo_polls
                            .get(&repo)
                            .map_or(0, |poll| poll.issues.len());
                        append_poll_log(&format!(
                            "[REFRESH OK] repo={repo} state={state} status=200 duration_ms={duration_ms} incoming={incoming} has_more={has_more} total={total}"
                        ));
                    }
                    Err(err) => {
                        let safe_err = err.replace(['\r', '\n'], " ");
                        if let Some(poll) = this.repo_polls.get_mut(&repo) {
                            poll.error = Some(err);
                        }
                        this.merge_persisted_issues();
                        this.ensure_selection();
                        this.ensure_selected_detail(cx);
                        append_poll_log(&format!(
                            "[REFRESH ERR] repo={repo} state={state} duration_ms={duration_ms} error=\"{safe_err}\""
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        if self.is_loading() || self.is_loading_more() {
            return;
        }
        let state = self.state_filter.query().to_string();
        let targets: Vec<(String, u32, Option<String>, Platform)> = self
            .repos
            .iter()
            .filter_map(|repo| {
                let poll = self.repo_polls.get(repo)?;
                if !poll.has_more || poll.loading_more || poll.loading {
                    return None;
                }
                Some((
                    repo.clone(),
                    poll.page + 1,
                    self.current_token_for(repo),
                    Platform::from_repo(repo),
                ))
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        self.error = None;
        for (repo, next_page, token, platform) in targets {
            let Some(poll) = self.repo_polls.get_mut(&repo) else {
                continue;
            };
            poll.loading_more = true;
            let state_for_task = state.clone();
            let state_check = state.clone();
            let repo_for_task = repo.clone();
            cx.spawn(async move |this, cx| {
                let (result, refreshed) = cx
                    .background_spawn(async move {
                        token::with_token_refresh(
                            platform,
                            token,
                            token::cli_token,
                            |token| {
                                forge::fetch_issues(
                                    &repo_for_task,
                                    &state_for_task,
                                    next_page,
                                    PAGE_SIZE,
                                    token,
                                    None,
                                    None,
                                )
                            },
                            |err| err.as_str(),
                        )
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(token) = refreshed {
                        this.auto_tokens.insert(platform, token);
                    }
                    if this.state_filter.query() != state_check || !this.repos.contains(&repo) {
                        if let Some(poll) = this.repo_polls.get_mut(&repo) {
                            poll.loading_more = false;
                        }
                        cx.notify();
                        return;
                    }
                    if let Some(poll) = this.repo_polls.get_mut(&repo) {
                        poll.loading_more = false;
                        match result {
                            Ok(data) => {
                                poll.has_more = data.has_more;
                                poll.page = next_page;
                                for issue in data.issues {
                                    if !poll.issues.iter().any(|existing| existing.id == issue.id)
                                    {
                                        poll.issues.push(issue);
                                    }
                                }
                                poll.error = None;
                            }
                            Err(err) => {
                                poll.error = Some(err);
                            }
                        }
                    }
                    this.merge_persisted_issues();
                    this.ensure_selection();
                    this.ensure_selected_detail(cx);
                    this.last_loaded = Some(now_hms());
                    this.auto_dispatch_pending(cx);
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn set_state_filter(&mut self, filter: StateFilter, cx: &mut Context<Self>) {
        self.state_filter = filter;
        self.save_config(cx);
        self.refresh(cx);
    }

    fn select_issue(&mut self, repo: String, number: IssueNumber, cx: &mut Context<Self>) {
        self.selected = Some((repo, number));
        self.dispatch_error = None;
        self.publish_confirm = None;
        self.detail_scroll.set_offset(point(px(0.), px(0.)));
        self.ensure_selected_detail(cx);
        cx.notify();
    }

    pub(super) fn visible_issues<'a>(
        &'a self,
        cx: &mut Context<Self>,
    ) -> Vec<(&'a str, &'a Issue)> {
        let query = self.filter_input.read(cx).content().trim().to_lowercase();
        self.all_issues()
            .into_iter()
            .filter(|(repo, issue)| {
                query.is_empty()
                    || issue_matches(issue, &query)
                    || repo.to_lowercase().contains(&query)
            })
            .collect()
    }
}
