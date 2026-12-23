//! Settings modal: left sidebar + main area.
//!
//! Tabs: Token (platform token persistence), 仓库 (configured repos), 拉取
//! (scheduled issue poll interval), 发版 (automatic release), 更新 (software
//! update), 关于 (version + changelog).

use gpui::{
    Context, Div, Entity, FontWeight, MouseButton, PathPromptOptions, div, prelude::*, px, rgb,
    rgba, svg,
};

use super::persistence::{
    append_poll_log, config_path, poll_log_path, resolve_local_git_repo, set_repo_dir,
};
use super::poll::{
    parse_poll_interval_secs, DEFAULT_POLL_INTERVAL_SECS, POLL_INTERVAL_MAX_SECS,
    POLL_INTERVAL_MIN_SECS,
};
use super::release::{
    format_release_time, now_unix_secs, parse_release_interval_secs, parse_release_min_commits,
    release_interval_remaining_secs, AUTO_RELEASE_COMMITS_MAX, AUTO_RELEASE_INTERVAL_MAX_SECS,
    AUTO_RELEASE_INTERVAL_MIN_SECS, AUTO_RELEASE_RETRY_SECS,
};
use super::token;
use super::widgets::{field_label, format_duration};
use super::{DEFAULT_REPO, OopsHelper};
use crate::changelog;
use crate::forge::{self, Platform};
use crate::input::TextInput;
use crate::omp;
use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum SettingsTab {
    #[default]
    Tokens,
    Repos,
    Omp,
    Polling,
    Release,
    Update,
    About,
}

impl SettingsTab {
    const ALL: [SettingsTab; 7] = [
        SettingsTab::Tokens,
        SettingsTab::Repos,
        SettingsTab::Omp,
        SettingsTab::Polling,
        SettingsTab::Release,
        SettingsTab::Update,
        SettingsTab::About,
    ];

    fn label(self) -> &'static str {
        match self {
            SettingsTab::Tokens => "Token",
            SettingsTab::Repos => "仓库",
            SettingsTab::Omp => "OMP",
            SettingsTab::Polling => "拉取",
            SettingsTab::Release => "发版",
            SettingsTab::Update => "更新",
            SettingsTab::About => "关于",
        }
    }

    fn title(self) -> &'static str {
        match self {
            SettingsTab::Tokens => "平台 Token",
            SettingsTab::Repos => "代码仓库",
            SettingsTab::Omp => "OMP 修复引擎",
            SettingsTab::Polling => "定时拉取",
            SettingsTab::Release => "自动发版",
            SettingsTab::Update => "软件更新",
            SettingsTab::About => "关于 OopsHelper",
        }
    }

    fn id(self) -> &'static str {
        match self {
            SettingsTab::Tokens => "settings-tab-tokens",
            SettingsTab::Repos => "settings-tab-repos",
            SettingsTab::Omp => "settings-tab-omp",
            SettingsTab::Polling => "settings-tab-polling",
            SettingsTab::Release => "settings-tab-release",
            SettingsTab::Update => "settings-tab-update",
            SettingsTab::About => "settings-tab-about",
        }
    }
}

fn checkbox(checked: bool) -> Div {
    div()
        .flex_none()
        .size(px(14.))
        .rounded(px(3.))
        .border_1()
        .border_color(if checked {
            rgb(theme::ACCENT_FILL)
        } else {
            rgb(theme::BORDER)
        })
        .bg(if checked {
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
        .child(if checked { "✓" } else { "" })
}

/// Validate the Settings → OMP path input. Empty means auto-detect; bare
/// command names are accepted, explicit paths must exist as files.
pub(super) fn parse_omp_program_input(text: &str) -> Result<String, String> {
    let trimmed = text.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if (trimmed.contains('/') || trimmed.contains('\\'))
        && !std::path::Path::new(trimmed).is_file()
    {
        return Err(format!("omp 可执行文件不存在：{trimmed}"));
    }
    Ok(trimmed.to_string())
}

impl OopsHelper {
    pub(super) fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.sync_token_inputs(cx);
        self.settings_repo_input
            .update(cx, |input, cx| input.set_content("", cx));
        self.sync_settings_dir_inputs(cx);
        self.sync_poll_interval_input(cx);
        self.sync_auto_release_inputs(cx);
        self.sync_omp_program_input(cx);
        self.settings_error = None;
        self.settings_open = true;
        cx.notify();
    }

    pub(super) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if !self.settings_open {
            return;
        }
        self.save_config(cx);
        self.settings_open = false;
        self.settings_error = None;
        self.sync_token_inputs(cx);
        self.sync_poll_interval_input(cx);
        self.sync_auto_release_inputs(cx);
        self.sync_omp_program_input(cx);
        cx.notify();
    }

    /// Reset the OMP path input to the currently saved value.
    fn sync_omp_program_input(&mut self, cx: &mut Context<Self>) {
        let text = self.omp_program_setting.clone();
        if self.omp_program_input.read(cx).content() != text {
            self.omp_program_input
                .update(cx, |input, cx| input.set_content(text, cx));
        }
    }

    /// Validate and apply the OMP path input; keeps the modal open on error.
    fn apply_omp_program_input(&mut self, cx: &mut Context<Self>) -> bool {
        let raw = self.omp_program_input.read(cx).content().trim().to_string();
        match parse_omp_program_input(&raw) {
            Ok(program) => {
                self.omp_program_setting = program.clone();
                self.omp_program = omp::effective_omp_program(Some(&program));
                self.settings_error = None;
                true
            }
            Err(message) => {
                self.settings_error = Some(message);
                cx.notify();
                false
            }
        }
    }

    /// Reset the poll interval input to the currently saved value.
    fn sync_poll_interval_input(&mut self, cx: &mut Context<Self>) {
        let text = self.poll_interval_secs.to_string();
        if self.poll_interval_input.read(cx).content() != text {
            self.poll_interval_input
                .update(cx, |input, cx| input.set_content(text, cx));
        }
    }

    /// Validate and apply the poll interval input; keeps the modal open on error.
    fn apply_poll_interval_input(&mut self, cx: &mut Context<Self>) -> bool {
        let raw = self.poll_interval_input.read(cx).content().trim().to_string();
        match parse_poll_interval_secs(&raw) {
            Ok(secs) => {
                if self.poll_interval_secs != secs {
                    append_poll_log(&format!(
                        "[SETTING] poll_interval={}s -> {secs}s",
                        self.poll_interval_secs
                    ));
                }
                self.poll_interval_secs = secs;
                for poll in self.repo_polls.values_mut() {
                    poll.failures = 0;
                    poll.error = None;
                }
                self.settings_error = None;
                true
            }
            Err(message) => {
                self.settings_error = Some(message);
                cx.notify();
                false
            }
        }
    }

    /// Reset the auto-release inputs to the currently saved values.
    fn sync_auto_release_inputs(&mut self, cx: &mut Context<Self>) {
        let interval = self.auto_release_interval_secs.to_string();
        if self.auto_release_interval_input.read(cx).content() != interval {
            self.auto_release_interval_input
                .update(cx, |input, cx| input.set_content(interval, cx));
        }
        let commits = self.auto_release_min_commits.to_string();
        if self.auto_release_commits_input.read(cx).content() != commits {
            self.auto_release_commits_input
                .update(cx, |input, cx| input.set_content(commits, cx));
        }
    }

    /// Validate and apply the auto-release inputs; keeps the modal open on error.
    fn apply_auto_release_inputs(&mut self, cx: &mut Context<Self>) -> bool {
        let interval_raw = self
            .auto_release_interval_input
            .read(cx)
            .content()
            .trim()
            .to_string();
        let commits_raw = self
            .auto_release_commits_input
            .read(cx)
            .content()
            .trim()
            .to_string();
        let interval = match parse_release_interval_secs(&interval_raw) {
            Ok(secs) => secs,
            Err(message) => {
                self.settings_error = Some(message);
                cx.notify();
                return false;
            }
        };
        let min_commits = match parse_release_min_commits(&commits_raw) {
            Ok(commits) => commits,
            Err(message) => {
                self.settings_error = Some(message);
                cx.notify();
                return false;
            }
        };
        if interval == 0 && min_commits == 0 {
            self.settings_error =
                Some("至少保留一个自动发版触发条件（间隔或待发布 commit 数）".to_string());
            cx.notify();
            return false;
        }
        self.auto_release_interval_secs = interval;
        self.auto_release_min_commits = min_commits;
        self.auto_release_error = None;
        self.auto_release_last_attempt = None;
        self.settings_error = None;
        true
    }

    fn sync_token_inputs(&mut self, cx: &mut Context<Self>) {
        for platform in Platform::ALL {
            let value = self
                .saved_tokens
                .get(&platform)
                .cloned()
                .unwrap_or_default();
            if let Some(input) = self.token_inputs.get(&platform).cloned() {
                input.update(cx, |input, cx| input.set_content(value, cx));
            }
        }
    }

    /// Ensure every configured repo has a Settings → 仓库 local path input.
    fn ensure_settings_dir_inputs(&mut self, cx: &mut Context<Self>) {
        let repos = self.repos.clone();
        self.settings_dir_inputs
            .retain(|repo, _| repos.contains(repo));
        for repo in repos {
            if self.settings_dir_inputs.contains_key(&repo) {
                continue;
            }
            let initial = self.repo_dirs.get(&repo).cloned().unwrap_or_default();
            let input = cx.new(|cx| {
                TextInput::new("本地仓库路径，如 D:\\repos\\my-repo", initial, cx)
            });
            let key = repo.clone();
            let subscription = cx.observe(&input, move |this, input, cx| {
                this.on_settings_dir_changed(&key, &input, cx);
            });
            self.settings_dir_inputs
                .insert(repo, (input, subscription));
        }
    }

    /// Refresh the Settings local path inputs from the authoritative `repo_dirs` map.
    fn sync_settings_dir_inputs(&mut self, cx: &mut Context<Self>) {
        self.ensure_settings_dir_inputs(cx);
        for repo in self.repos.clone() {
            let dir = self.repo_dirs.get(&repo).cloned().unwrap_or_default();
            let Some(input) = self
                .settings_dir_inputs
                .get(&repo)
                .map(|(input, _)| input.clone())
            else {
                continue;
            };
            if input.read(cx).content() != dir {
                input.update(cx, |input, cx| input.set_content(dir, cx));
            }
        }
    }

    fn on_settings_dir_changed(
        &mut self,
        repo: &str,
        input: &Entity<TextInput>,
        cx: &mut Context<Self>,
    ) {
        let dir = input.read(cx).content().trim().to_string();
        let previous = self.repo_dirs.get(repo).cloned().unwrap_or_default();
        if previous == dir {
            return;
        }
        set_repo_dir(&mut self.repo_dirs, repo, &dir);
    }

    pub(super) fn add_repo_from_settings(&mut self, cx: &mut Context<Self>) {
        let raw = self.settings_repo_input.read(cx).content().trim().to_string();
        let trimmed = raw.trim().trim_matches('"');
        // Pasting a local clone directory resolves the remote repo from Git.
        if !trimmed.is_empty() && std::path::Path::new(trimmed).is_dir() {
            match resolve_local_git_repo(trimmed) {
                Ok((repo, path)) => self.add_repo_with_dir(repo, path, cx),
                Err(message) => {
                    self.settings_error = Some(message);
                    cx.notify();
                }
            }
            return;
        }
        let Some(repo) = forge::normalize_repo(&raw) else {
            self.settings_error = Some(
                "仓库格式无效：请输入 owner/repo 或 GitHub / GitLab / Gitee 仓库 URL".to_string(),
            );
            cx.notify();
            return;
        };
        let added = !self.repos.contains(&repo);
        if added {
            self.repos.push(repo.clone());
            self.repo_polling.insert(repo.clone(), true);
        }
        self.ensure_settings_dir_inputs(cx);
        self.settings_repo_input
            .update(cx, |input, cx| input.set_content("", cx));
        self.settings_error = None;
        self.save_config(cx);
        if added {
            self.refresh_repo(repo, cx);
        }
        cx.notify();
    }

    /// Add (or update) a repo and bind its local Git clone directory.
    fn add_repo_with_dir(&mut self, repo: String, path: std::path::PathBuf, cx: &mut Context<Self>) {
        let dir = path.to_string_lossy().into_owned();
        let added = !self.repos.contains(&repo);
        if added {
            self.repos.push(repo.clone());
            self.repo_polling.insert(repo.clone(), true);
        }
        set_repo_dir(&mut self.repo_dirs, &repo, &dir);
        for ((run_repo, _), entry) in self.runs.iter_mut() {
            if run_repo == &repo {
                entry.repo_dir = path.clone();
            }
        }
        self.ensure_settings_dir_inputs(cx);
        if let Some((input, _)) = self.settings_dir_inputs.get(&repo) {
            if input.read(cx).content() != dir {
                input.update(cx, |input, cx| input.set_content(dir, cx));
            }
        }
        self.settings_repo_input
            .update(cx, |input, cx| input.set_content("", cx));
        self.settings_error = None;
        self.save_config(cx);
        if added {
            self.refresh_repo(repo, cx);
        }
        cx.notify();
    }

    /// Open the native directory picker and add the selected local Git repo
    /// using the repository found from its Git remote.
    pub(super) fn pick_settings_repo_directory(&mut self, cx: &mut Context<Self>) {
        if self.settings_repo_picking {
            return;
        }
        self.settings_repo_picking = true;
        self.settings_error = None;
        cx.notify();

        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择本地 Git 仓库目录".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |this, cx| {
                this.settings_repo_picking = false;
                if !this.settings_open {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            let raw = path.to_string_lossy().into_owned();
                            match resolve_local_git_repo(&raw) {
                                Ok((repo, path)) => this.add_repo_with_dir(repo, path, cx),
                                Err(message) => this.settings_error = Some(message),
                            }
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(err)) => {
                        this.settings_error = Some(format!("打开目录选择器失败：{err}"));
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn remove_repo(&mut self, repo: &str, cx: &mut Context<Self>) {
        self.repos.retain(|existing| existing != repo);
        self.repo_dirs.remove(repo);
        self.repo_polling.remove(repo);
        self.repo_polls.remove(repo);
        self.poll_etags.retain(|(repo_key, _), _| repo_key != repo);
        self.settings_dir_inputs.remove(repo);
        self.batch_selected
            .retain(|(selected_repo, _)| selected_repo != repo);
        if self
            .selected
            .as_ref()
            .is_some_and(|(selected_repo, _)| selected_repo == repo)
        {
            self.selected = None;
        }
        let added_fallback = if self.repos.is_empty() {
            self.repos.push(DEFAULT_REPO.to_string());
            true
        } else {
            false
        };
        self.ensure_settings_dir_inputs(cx);
        self.settings_error = None;
        if added_fallback {
            self.refresh(cx);
            return;
        }
        self.merge_persisted_issues();
        self.ensure_selection();
        self.ensure_selected_detail(cx);
        self.save_config(cx);
        cx.notify();
    }

    pub(super) fn save_settings(&mut self, cx: &mut Context<Self>) {
        if !self.apply_poll_interval_input(cx) {
            self.settings_tab = SettingsTab::Polling;
            cx.notify();
            return;
        }
        if !self.apply_auto_release_inputs(cx) {
            self.settings_tab = SettingsTab::Release;
            cx.notify();
            return;
        }
        if !self.apply_omp_program_input(cx) {
            self.settings_tab = SettingsTab::Omp;
            cx.notify();
            return;
        }
        for platform in Platform::ALL {
            let Some(input) = self.token_inputs.get(&platform).cloned() else {
                continue;
            };
            let raw = input.read(cx).content().trim().to_string();
            let previous = self
                .saved_tokens
                .get(&platform)
                .cloned()
                .unwrap_or_default();
            if raw == previous {
                continue;
            }
            // An explicit token change supersedes any CLI-fetched token.
            self.auto_tokens.remove(&platform);
            if raw.is_empty() {
                self.saved_tokens.remove(&platform);
            } else {
                self.saved_tokens.insert(platform, raw);
            }
        }
        self.poll_etags.clear();
        for poll in self.repo_polls.values_mut() {
            poll.failures = 0;
            poll.error = None;
            poll.last_attempt = None;
        }
        self.save_config(cx);
        self.settings_open = false;
        cx.notify();
    }

    fn config_hint() -> String {
        config_path()
            .map(|path| format!("保存位置：{}", path.to_string_lossy()))
            .unwrap_or_else(|| "无法确定配置目录".to_string())
    }

    fn render_settings_sidebar(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex_none()
            .w(px(190.))
            .h_full()
            .flex()
            .flex_col()
            .justify_between()
            .bg(rgb(theme::FRAME))
            .border_r_1()
            .border_color(rgb(theme::BORDER_SOFT))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .p(px(14.))
                    .child(
                        div()
                            .px(px(10.))
                            .pb(px(10.))
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_BRIGHT))
                            .child("设置"),
                    )
                    .children(SettingsTab::ALL.iter().map(|tab| {
                        let tab = *tab;
                        let active = self.settings_tab == tab;
                        let badge = tab == SettingsTab::Update && self.update_available();
                        div()
                            .id(tab.id())
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(6.))
                            .text_size(px(12.))
                            .cursor_pointer()
                            .when(active, |element| {
                                element
                                    .bg(rgb(theme::SELECTION))
                                    .text_color(rgb(theme::ACCENT))
                                    .font_weight(FontWeight::SEMIBOLD)
                            })
                            .when(!active, |element| {
                                element
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .hover(|style| {
                                        style
                                            .bg(rgb(theme::HOVER))
                                            .text_color(rgb(theme::TEXT))
                                    })
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.settings_tab = tab;
                                cx.notify();
                            }))
                            .child(tab.label())
                            .when(badge, |element| {
                                element.child(
                                    div()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(rgb(theme::ACCENT_FILL))
                                        .text_size(px(9.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(theme::ON_ACCENT))
                                        .child("新版本"),
                                )
                            })
                    })),
            )
            .child(
                div()
                    .px(px(24.))
                    .py(px(16.))
                    .text_size(px(10.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child(format!("OopsHelper v{}", changelog::current_version())),
            )
    }

    fn render_settings_main(&self, cx: &mut Context<Self>) -> Div {
        let content: Div = match self.settings_tab {
            SettingsTab::Tokens => self.render_settings_tokens(cx),
            SettingsTab::Repos => self.render_settings_repos(cx),
            SettingsTab::Omp => self.render_settings_omp(cx),
            SettingsTab::Polling => self.render_settings_polling(cx),
            SettingsTab::Release => self.render_settings_release(cx),
            SettingsTab::Update => self.render_settings_update_tab(cx),
            SettingsTab::About => self.render_settings_about(cx),
        };

        let footer: Div = if matches!(
            self.settings_tab,
            SettingsTab::Tokens
                | SettingsTab::Polling
                | SettingsTab::Release
                | SettingsTab::Omp
        ) {
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.))
                .child(
                    div()
                        .id("settings-cancel-button")
                        .px(px(12.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(rgb(theme::BORDER))
                        .bg(rgb(theme::CARD))
                        .text_size(px(12.))
                        .text_color(rgb(theme::TEXT_MUTED))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(theme::HOVER)))
                        .child("取消")
                        .on_click(cx.listener(|this, _, _, cx| this.close_settings(cx))),
                )
                .child(
                    div()
                        .id("settings-save-button")
                        .px(px(12.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(rgb(theme::ACCENT_FILL))
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme::ON_ACCENT))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
                        .child("保存")
                        .on_click(cx.listener(|this, _, _, cx| this.save_settings(cx))),
                )
        } else {
            div()
                .flex()
                .items_center()
                .justify_end()
                .child(
                    div()
                        .id("settings-close-button")
                        .px(px(14.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(rgb(theme::ACCENT_FILL))
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme::ON_ACCENT))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(theme::ACCENT_FILL_HOVER)))
                        .child("完成")
                        .on_click(cx.listener(|this, _, _, cx| this.close_settings(cx))),
                )
        };

        div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(22.))
                    .py(px(15.))
                    .border_b_1()
                    .border_color(rgb(theme::BORDER_SOFT))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::TEXT_BRIGHT))
                            .child(self.settings_tab.title()),
                    )
                    .child(
                        div()
                            .id("settings-close-icon")
                            .size(px(26.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .text_size(px(13.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .cursor_pointer()
                            .hover(|style| {
                                style.bg(rgb(theme::HOVER)).text_color(rgb(theme::TEXT))
                            })
                            .child("✕")
                            .on_click(cx.listener(|this, _, _, cx| this.close_settings(cx))),
                    ),
            )
            .child(
                div()
                    .id("settings-content")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .px(px(22.))
                    .py(px(18.))
                    .child(content),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(22.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(rgb(theme::BORDER_SOFT))
                    .child(footer),
            )
    }

    fn render_settings_tokens(&self, _cx: &mut Context<Self>) -> Div {
        let mut content = div().flex().flex_col().gap(px(14.)).child(
            div()
                .text_size(px(11.))
                .line_height(px(18.))
                .text_color(rgb(theme::TEXT_DIM))
                .child("Token 用于拉取 issue、发布回复、关闭 issue 和推送代码。各平台 Token 以明文保存在本机配置文件；留空时回退到对应环境变量，GitHub 还会自动尝试执行 gh auth token 获取，过期或失效时自动重新获取。"),
        );
        for platform in Platform::ALL {
            let env_name = platform.token_env();
            let cli_hint = token::cli_hint(platform);
            let env_hint = if self.auto_tokens.contains_key(&platform) {
                format!(
                    "已通过 {} 自动获取 Token；过期或失效时会自动重新获取。",
                    cli_hint.unwrap_or("CLI")
                )
            } else if self.env_tokens.contains_key(&platform) {
                format!("已检测到环境变量 {env_name}；此处留空时使用环境变量。")
            } else if let Some(cli) = cli_hint {
                format!("留空时回退到环境变量 {env_name}；未设置时自动执行 {cli} 获取，过期后自动刷新。")
            } else {
                format!("留空时回退到环境变量 {env_name}。")
            };
            let input = self.token_inputs.get(&platform).cloned();
            let mut section = div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(field_label(platform.token_label()));
            if let Some(input) = input {
                section = section.child(input);
            }
            content = content.child(
                section
                    .child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(18.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child(env_hint),
                    ),
            );
        }
        content.child(
            div()
                .text_size(px(10.))
                .text_color(rgb(theme::TEXT_DIM))
                .child(Self::config_hint()),
        )
    }

    fn render_settings_repos(&self, cx: &mut Context<Self>) -> Div {
        let picking = self.settings_repo_picking;
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(px(18.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child("配置多个 GitHub / GitLab / Gitee 仓库后，左侧 issue 列表会统一显示所有仓库的内容（每行标注仓库来源），无需逐个切换；每个仓库单独保存本地克隆路径与「定时拉取该仓库 issue」开关。可直接「选择本地仓库」从 Git 远程地址自动识别仓库，也可手动输入 owner/repo 或仓库 URL。未配置路径时，在派发修复、继续修复或发布时会弹窗让你输入或选择目录。开启「定时自动拉取」后只监听开关为开启的仓库。"),
            )
            .child(
                div()
                    .id("settings-repo-list")
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .max_h(px(280.))
                    .overflow_y_scroll()
                    .children(self.repos.iter().enumerate().map(|(index, repo)| {
                        let remove_target = repo.clone();
                        let poll_enabled = self.repo_polling_enabled(repo);
                        let poll_target = repo.clone();
                        let dir_input = self
                            .settings_dir_inputs
                            .get(repo)
                            .map(|(input, _)| input.clone());
                        let mut row = div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(6.))
                            .bg(rgb(theme::FRAME))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .min_w(px(0.))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(px(12.))
                                                    .text_color(rgb(theme::TEXT))
                                                    .child(repo.clone()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id(("settings-remove-repo", index))
                                            .flex_none()
                                            .px(px(6.))
                                            .py(px(2.))
                                            .rounded(px(4.))
                                            .text_size(px(11.))
                                            .text_color(rgb(theme::ERROR))
                                            .cursor_pointer()
                                            .hover(|style| style.bg(rgb(theme::HOVER)))
                                            .child("移除")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.remove_repo(&remove_target, cx)
                                            })),
                                    ),
                            );
                        row = row.child(
                            div()
                                .id(("settings-repo-polling", index))
                                .flex()
                                .items_center()
                                .gap(px(7.))
                                .px(px(2.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(|style| style.bg(rgb(theme::HOVER)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_repo_polling(&poll_target, cx)
                                }))
                                .child(checkbox(poll_enabled))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(rgb(theme::TEXT))
                                        .child("定时拉取该仓库 issue"),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(rgb(if poll_enabled {
                                            theme::OPEN
                                        } else {
                                            theme::TEXT_DIM
                                        }))
                                        .child(if poll_enabled { "已开启" } else { "已关闭" }),
                                ),
                        );
                        if let Some(input) = dir_input {
                            row = row.child(input);
                        }
                        row
                    })),
            )
            .child(self.settings_repo_input.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("settings-pick-repo-button")
                            .px(px(12.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgb(theme::BORDER))
                            .bg(rgb(theme::CARD))
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if picking {
                                theme::TEXT_DIM
                            } else {
                                theme::ACCENT
                            }))
                            .when(!picking, |element| {
                                element
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgb(theme::HOVER)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pick_settings_repo_directory(cx)
                                    }))
                            })
                            .child(if picking { "选择中…" } else { "选择本地仓库" }),
                    )
                    .child(
                        div()
                            .id("settings-add-repo-button")
                            .px(px(12.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgb(theme::ACCENT_FILL))
                            .bg(rgb(theme::CARD))
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ACCENT))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(theme::HOVER)))
                            .child("添加仓库")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.add_repo_from_settings(cx)
                            })),
                    ),
            )
            .when(self.settings_error.is_some(), |element| {
                element.child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(17.))
                        .text_color(rgb(theme::ERROR))
                        .child(self.settings_error.clone().unwrap_or_default()),
                )
            })
    }

    fn render_settings_omp(&self, _cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(px(18.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child("omp 用于自动修复 issue。填写 omp 可执行文件路径；留空时自动检测（环境变量 OMP_BIN → %LOCALAPPDATA%\\Tern\\omp\\bin\\omp.exe → PATH 中的 omp）。"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(field_label("OMP 可执行文件路径"))
                    .child(self.omp_program_input.clone())
                    .child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(18.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child("可填写绝对路径（如 C:\\Tools\\omp.exe）或命令名（如 omp）；修改后对新派发的任务生效。"),
                    ),
            )
            .child(
                div()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .bg(rgb(theme::FRAME))
                    .text_size(px(11.))
                    .line_height(px(17.))
                    .text_color(rgb(theme::TEXT_MUTED))
                    .child(format!("当前生效：{}", self.omp_program)),
            )
            .when(self.settings_error.is_some(), |element| {
                element.child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(17.))
                        .text_color(rgb(theme::ERROR))
                        .child(self.settings_error.clone().unwrap_or_default()),
                )
            })
    }

    fn render_settings_polling(&self, _cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(px(18.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child("开启左侧栏「定时自动拉取 issue」后，按此处设置的间隔增量拉取已开启「定时拉取该仓库 issue」的仓库（可在设置 → 仓库中逐仓库开关，统一按左侧状态筛选）；窗口失焦或最小化时仍按相同间隔拉取，连续失败会按仓库独立指数退避。"),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(px(18.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child(format!(
                        "每次定时/手动拉取都会追加记录到：{}（心跳、窗口切换与卡顿也会记录）",
                        poll_log_path().display()
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(field_label("拉取间隔（秒）"))
                    .child(self.poll_interval_input.clone())
                    .child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(18.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child(format!(
                                "默认 {} 秒，可配置 {}–{} 秒。",
                                DEFAULT_POLL_INTERVAL_SECS,
                                POLL_INTERVAL_MIN_SECS,
                                POLL_INTERVAL_MAX_SECS
                            )),
                    ),
            )
            .when(self.settings_error.is_some(), |element| {
                element.child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(17.))
                        .text_color(rgb(theme::ERROR))
                        .child(self.settings_error.clone().unwrap_or_default()),
                )
            })
    }

    fn render_settings_release(&self, cx: &mut Context<Self>) -> Div {
        let now = now_unix_secs();
        let mut status_lines = Vec::new();
        for repo in &self.repos {
            let pending = self.publishable_numbers_for_repo(repo).len();
            let last = self.last_release_at.get(repo).copied();
            let remaining =
                release_interval_remaining_secs(last, now, self.auto_release_interval_secs);
            let timing = match remaining {
                Some(0) => "已满足".to_string(),
                Some(secs) => format!("还需 {}", format_duration(secs)),
                None => "未启用".to_string(),
            };
            status_lines.push(format!(
                "{} · 待发布 {} 个 commit · 上次发版：{} · 时间条件：{}",
                repo,
                pending,
                format_release_time(last),
                timing
            ));
        }
        if self.auto_release_min_commits > 0 {
            status_lines.push(format!(
                "数量条件：任一仓库待发布达到 {} 个 commit",
                self.auto_release_min_commits
            ));
        } else {
            status_lines.push("数量条件：未启用".to_string());
        }

        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(px(18.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child(format!(
                        "开启后，任一已配置仓库存在已修复未发布的 issue 时，满足以下任一条件会自动批量发布该仓库（合并修复分支、推送主分支与 v* 标签、回复 issue）；发布失败会等待 {} 秒后再重试。",
                        AUTO_RELEASE_RETRY_SECS
                    )),
            )
            .child(
                div()
                    .id("auto-release-toggle")
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(4.))
                    .py(px(4.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(theme::HOVER)))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_release(cx)))
                    .child(checkbox(self.auto_release))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(theme::TEXT))
                            .child("开启自动发版"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(field_label("距上次发版间隔（秒，0 表示不按时间触发）"))
                    .child(self.auto_release_interval_input.clone())
                    .child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(18.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child(format!(
                                "可配置 0 或 {}–{} 秒；无历史发版记录时视为已到期。",
                                AUTO_RELEASE_INTERVAL_MIN_SECS, AUTO_RELEASE_INTERVAL_MAX_SECS
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(field_label("待发布 commit 数达到（0 表示不按数量触发）"))
                    .child(self.auto_release_commits_input.clone())
                    .child(
                        div()
                            .text_size(px(11.))
                            .line_height(px(18.))
                            .text_color(rgb(theme::TEXT_DIM))
                            .child(format!(
                                "每个已修复未发布的 issue 分支计 1 个待发布 commit，可配置 0 或 1–{}。",
                                AUTO_RELEASE_COMMITS_MAX
                            )),
                    ),
            )
            .child(
                div()
                    .id("auto-release-close-toggle")
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(4.))
                    .py(px(4.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(theme::HOVER)))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_release_close(cx)))
                    .child(checkbox(self.auto_release_close))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(theme::TEXT))
                            .child("自动发版后关闭对应 issue"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .bg(rgb(theme::FRAME))
                    .children(status_lines.into_iter().map(|line| {
                        div()
                            .text_size(px(11.))
                            .line_height(px(17.))
                            .text_color(rgb(theme::TEXT_MUTED))
                            .child(line)
                    }))
                    .when(self.auto_release_error.is_some(), |element| {
                        element.child(
                            div()
                                .text_size(px(11.))
                                .line_height(px(17.))
                                .text_color(rgb(theme::ERROR))
                                .child(format!(
                                    "上次自动发版失败：{}",
                                    self.auto_release_error.clone().unwrap_or_default()
                                )),
                        )
                    }),
            )
            .when(self.settings_error.is_some(), |element| {
                element.child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(17.))
                        .text_color(rgb(theme::ERROR))
                        .child(self.settings_error.clone().unwrap_or_default()),
                )
            })
    }

    fn render_settings_about(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(rgb(theme::FRAME))
                    .child(
                        svg()
                            .flex_none()
                            .data(crate::LOGO_SVG)
                            .size(px(32.))
                            .text_color(rgb(theme::TEXT_BRIGHT)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .min_w(px(0.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::TEXT_BRIGHT))
                                    .child("OopsHelper"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child(format!(
                                        "当前版本 v{} · 原生 GPUI GitHub / GitLab / Gitee Issues 客户端",
                                        changelog::current_version()
                                    )),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme::TEXT_MUTED))
                                    .child("更新日志"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme::TEXT_DIM))
                                    .child("查看各版本的新增功能与修复"),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-changelog-button")
                            .flex_none()
                            .px(px(12.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgb(theme::BORDER))
                            .bg(rgb(theme::CARD))
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::ACCENT))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(theme::HOVER)))
                            .child("查看更新日志")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_changelog(cx)
                            })),
                    ),
            )
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(rgb(theme::TEXT_DIM))
                    .child(Self::config_hint()),
            )
    }

    pub(super) fn render_settings(&self, cx: &mut Context<Self>) -> Div {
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
                cx.listener(|this, _, _, cx| this.close_settings(cx)),
            )
            .child(
                div()
                    .w(px(780.))
                    .h(px(560.))
                    .flex()
                    .flex_row()
                    .rounded(px(10.))
                    .overflow_hidden()
                    .bg(rgb(theme::POPUP))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.render_settings_sidebar(cx))
                    .child(self.render_settings_main(cx)),
            )
    }
}
