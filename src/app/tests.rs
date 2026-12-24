use super::persistence::{
    parse_persisted_runs, resolve_local_git_repo, set_repo_dir, validate_local_repo,
};
use super::poll::{
    clamp_poll_interval_secs, format_poll_countdown, is_rate_limit_error, merge_poll_issues,
    parse_poll_interval_secs, poll_interval_secs, poll_remaining_secs, poll_repo_due,
};
use super::release::{
    normalize_release_interval_secs, normalize_release_min_commits, parse_release_interval_secs,
    parse_release_min_commits, release_interval_remaining_secs, release_trigger,
    ReleaseTrigger, AUTO_RELEASE_COMMITS_MAX, AUTO_RELEASE_INTERVAL_MAX_SECS,
    AUTO_RELEASE_INTERVAL_MIN_SECS,
};
use super::settings::parse_omp_program_input;
use super::sidebar::issue_status_hints;
use super::token;
use super::widgets::{
    format_duration, format_duration_compact, issue_matches, readable_label_color, short_date,
};
use super::*;
use crate::forge::{Issue, IssueNumber, Label, User};
use crate::omp::RunStatus;
use crate::theme;

fn sample_issue() -> Issue {
    Issue {
        id: 1,
        number: IssueNumber::from(42),
        title: "Crash on startup".into(),
        body: None,
        state: "open".into(),
        user: Some(User {
            login: "alice".into(),
        }),
        labels: vec![Label {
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
fn durations_format_seconds_minutes_and_hours() {
    assert_eq!(format_duration(0), "0 秒");
    assert_eq!(format_duration(42), "42 秒");
    assert_eq!(format_duration(65), "1 分 05 秒");
    assert_eq!(format_duration(3661), "1 小时 01 分 01 秒");
    assert_eq!(format_duration_compact(0), "0秒");
    assert_eq!(format_duration_compact(42), "42秒");
    assert_eq!(format_duration_compact(65), "1分05秒");
    assert_eq!(format_duration_compact(3661), "1时01分");
}

#[test]
fn run_entry_accumulates_elapsed_time() {
    let mut entry = RunEntry::queued(sample_issue(), std::path::PathBuf::from("D:/repo"));
    assert_eq!(entry.total_elapsed_secs(), 0);

    entry.elapsed_secs = 10;
    entry.active_since = Some(std::time::Instant::now() - std::time::Duration::from_secs(5));
    assert!(entry.total_elapsed_secs() >= 15);

    entry.finish_timing();
    assert!(entry.elapsed_secs >= 15);
    assert!(entry.active_since.is_none());
    let frozen = entry.total_elapsed_secs();
    assert_eq!(frozen, entry.elapsed_secs);

    // Timing again adds on top of the accumulated total.
    entry.active_since = Some(std::time::Instant::now() - std::time::Duration::from_secs(3));
    assert!(entry.total_elapsed_secs() >= frozen + 3);
}

#[test]
fn persisted_elapsed_secs_roundtrips_and_backfills_legacy_runs() {
    let issue = sample_issue();
    let text = serde_json::json!({
        "runs": [
            {
                "repo": "o/r", "number": 42, "issue": issue, "repo_dir": "D:/repo",
                "status": "done", "session_id": null, "output": "ok", "exit_code": 0,
                "started_at": "10:00:00", "finished_at": "10:05:00", "elapsed_secs": 125,
                "log_path": null
            },
            {
                "repo": "o/r", "number": 43, "issue": issue, "repo_dir": "D:/repo",
                "status": "done", "session_id": null, "output": "ok", "exit_code": 0,
                "started_at": "10:00:00", "finished_at": "10:01:46",
                "log_path": null
            },
            {
                "repo": "o/r", "number": 44, "issue": issue, "repo_dir": "D:/repo",
                "status": "done", "session_id": null, "output": "[继续] 手动继续\nok", "exit_code": 0,
                "started_at": "10:00:00", "finished_at": "10:10:00",
                "log_path": null
            },
            {
                "repo": "o/r", "number": 45, "issue": issue, "repo_dir": "D:/repo",
                "status": "done", "session_id": null, "output": "ok", "exit_code": 0,
                "started_at": "23:59:30", "finished_at": "00:00:30",
                "log_path": null
            }
        ]
    })
    .to_string();
    let loaded = parse_persisted_runs(&text);
    assert_eq!(loaded.len(), 4);
    assert_eq!(loaded[0].2.elapsed_secs, 125);
    assert_eq!(loaded[1].2.elapsed_secs, 106);
    // Resumed legacy runs cannot be derived from timestamps alone.
    assert_eq!(loaded[2].2.elapsed_secs, 0);
    // Midnight crossing.
    assert_eq!(loaded[3].2.elapsed_secs, 60);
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
    assert_eq!(number.as_str(), "42");
    assert_eq!(running.status, RunStatus::Paused);
    assert_eq!(
        running.session_id.as_deref(),
        Some("11111111-1111-4111-8111-111111111111")
    );
    assert_eq!(running.output, "partial progress");
    assert_eq!(
        running.log_path.as_deref(),
        Some(std::path::Path::new("D:/logs/r.log"))
    );
    assert_eq!(loaded[1].2.status, RunStatus::Done);
    assert!(parse_persisted_runs("not json").is_empty());
}

#[test]
fn sidebar_issue_status_hints_cover_publish_and_close_states() {
    assert!(issue_status_hints("open", None).is_empty());
    assert_eq!(
        issue_status_hints("closed", None),
        vec![("已关闭", theme::CLOSED)]
    );

    let mut entry = RunEntry::queued(sample_issue(), std::path::PathBuf::from("D:/repo"));
    assert!(issue_status_hints("open", Some(&entry)).is_empty());

    entry.status = RunStatus::Done;
    assert_eq!(
        issue_status_hints("open", Some(&entry)),
        vec![("待发布", theme::PAUSED)]
    );

    entry.publishing = true;
    assert_eq!(
        issue_status_hints("open", Some(&entry)),
        vec![("发布中", theme::ACCENT)]
    );

    entry.publishing = false;
    entry.publish_error = Some("push failed".into());
    assert_eq!(
        issue_status_hints("open", Some(&entry)),
        vec![("发布失败", theme::ERROR)]
    );

    entry.publish_error = None;
    entry.publish_base = Some("main".into());
    entry.publish_commit = Some("abc1234".into());
    entry.comment_url = Some("https://github.com/o/r/issues/42#issuecomment-1".into());
    assert_eq!(
        issue_status_hints("open", Some(&entry)),
        vec![("已合并主分支", theme::OPEN)]
    );

    entry.closed_at = Some("10:06:01".into());
    assert_eq!(
        issue_status_hints("closed", Some(&entry)),
        vec![
            ("已合并主分支", theme::OPEN),
            ("已关闭", theme::CLOSED),
        ]
    );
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
fn token_prefers_settings_then_env() {
    assert_eq!(
        resolve_token(Some(" saved "), Some("env")),
        Some("saved".into())
    );
    assert_eq!(
        resolve_token(Some("   "), Some(" env ")),
        Some("env".into())
    );
    assert_eq!(resolve_token(None, Some("env")), Some("env".into()));
    assert_eq!(resolve_token(None, None), None);
}

#[test]
fn token_auto_overrides_saved_and_env() {
    assert_eq!(
        token::resolve_effective_token(Some(" auto "), Some("saved"), Some("env")),
        Some("auto".into())
    );
    assert_eq!(
        token::resolve_effective_token(Some("   "), Some(" saved "), Some("env")),
        Some("saved".into())
    );
    assert_eq!(
        token::resolve_effective_token(None, None, Some(" env ")),
        Some("env".into())
    );
    assert_eq!(token::resolve_effective_token(None, None, None), None);
}

#[test]
fn auth_errors_are_detected_but_other_errors_are_not() {
    assert!(token::is_auth_error("GitHub API 401：Bad credentials"));
    assert!(token::is_auth_error("GitLab API 401：Unauthorized"));
    assert!(token::is_auth_error(
        "git push 失败：fatal: Authentication failed for 'https://github.com/o/r.git'"
    ));
    assert!(token::is_auth_error("remote: Invalid username or token."));
    assert!(token::is_auth_error("remote: HTTP Basic: Access denied"));
    assert!(token::is_auth_error(
        "remote: Permission to o/r.git denied to alice."
    ));
    assert!(!token::is_auth_error(
        "GitHub API 403：API rate limit exceeded"
    ));
    assert!(!token::is_auth_error("GitHub API 404：Not Found"));
    assert!(!token::is_auth_error("网络请求失败：timed out"));
}

#[test]
fn cli_token_commands_are_platform_specific() {
    assert_eq!(token::cli_hint(Platform::GitHub), Some("gh auth token"));
    assert_eq!(token::cli_hint(Platform::GitLab), None);
    assert_eq!(token::cli_hint(Platform::Gitee), None);
    assert!(token::supports_cli(Platform::GitHub));
    assert!(!token::supports_cli(Platform::GitLab));
    assert!(!token::supports_cli(Platform::Gitee));
}

#[test]
fn token_refresh_retries_once_with_fresh_cli_token() {
    let mut seen = Vec::new();
    let mut cli_calls = 0;
    let (result, refreshed) = token::with_token_refresh::<(), String>(
        Platform::GitHub,
        Some("stale".into()),
        |_| {
            cli_calls += 1;
            Some("fresh".into())
        },
        |tok| {
            seen.push(tok.map(str::to_string));
            if tok == Some("fresh") {
                Ok(())
            } else {
                Err("GitHub API 401：Bad credentials".into())
            }
        },
        |err| err.as_str(),
    );
    assert!(result.is_ok());
    assert_eq!(refreshed.as_deref(), Some("fresh"));
    assert_eq!(cli_calls, 1);
    assert_eq!(
        seen,
        vec![Some("stale".to_string()), Some("fresh".to_string())]
    );
}

#[test]
fn token_refresh_skips_retry_when_cli_returns_same_token() {
    let mut attempts = 0;
    let (result, refreshed) = token::with_token_refresh::<(), String>(
        Platform::GitHub,
        Some("stale".into()),
        |_| Some("stale".into()),
        |_| {
            attempts += 1;
            Err("GitHub API 401：Bad credentials".into())
        },
        |err| err.as_str(),
    );
    assert!(result.is_err());
    assert_eq!(attempts, 1);
    assert_eq!(refreshed, None);
}

#[test]
fn token_refresh_uses_cli_when_no_token_configured() {
    let mut seen = None;
    let (result, refreshed) = token::with_token_refresh::<(), String>(
        Platform::GitHub,
        None,
        |_| Some("cli".into()),
        |tok| {
            seen = tok.map(str::to_string);
            Ok(())
        },
        |err| err.as_str(),
    );
    assert!(result.is_ok());
    assert_eq!(seen.as_deref(), Some("cli"));
    assert_eq!(refreshed.as_deref(), Some("cli"));
}

#[test]
fn token_refresh_ignores_non_auth_errors() {
    let mut cli_calls = 0;
    let (result, refreshed) = token::with_token_refresh::<(), String>(
        Platform::GitHub,
        Some("tok".into()),
        |_| {
            cli_calls += 1;
            Some("fresh".into())
        },
        |_| Err("GitHub API 404：Not Found".into()),
        |err| err.as_str(),
    );
    assert!(result.is_err());
    assert_eq!(cli_calls, 0);
    assert_eq!(refreshed, None);
}

#[test]
fn config_roundtrips_saved_token_and_keeps_old_configs() {
    let old: SavedConfig =
        serde_json::from_str(r#"{"repo":"o/r","auto_dispatch":false}"#).unwrap();
    assert_eq!(old.token, None);
    assert_eq!(old.repos, None);
    assert_eq!(old.auto_poll, None);
    assert_eq!(old.poll_interval_secs, None);
    assert_eq!(old.repo_polling, None);

    let mut repo_polling = std::collections::HashMap::new();
    repo_polling.insert("object-1ve/OopsLauncher".to_string(), false);
    repo_polling.insert("object-1ve/OopsEditor".to_string(), true);
    let mut dirs = std::collections::HashMap::new();
    dirs.insert(
        "object-1ve/OopsLauncher".to_string(),
        "D:\\repos\\OopsLauncher".to_string(),
    );
    let mut last_release_at = std::collections::HashMap::new();
    last_release_at.insert("object-1ve/OopsEditor".to_string(), 1_700_000_000u64);
    let config = SavedConfig {
        token: Some("ghp_test".into()),
        gitlab_token: Some("glpat_test".into()),
        gitee_token: Some("gitee_test".into()),
        auto_poll: Some(true),
        poll_interval_secs: Some(120),
        auto_release: Some(true),
        auto_release_interval_secs: Some(7200),
        auto_release_min_commits: Some(3),
        auto_release_close: Some(true),
        last_release_at: Some(last_release_at),
        omp_program: Some("C:\\Tools\\omp.exe".into()),
        repos: Some(vec![
            "object-1ve/OopsEditor".into(),
            "object-1ve/OopsLauncher".into(),
        ]),
        repo_dirs: Some(dirs),
        repo_polling: Some(repo_polling),
        ..Default::default()
    };
    let text = serde_json::to_string(&config).unwrap();
    let back: SavedConfig = serde_json::from_str(&text).unwrap();
    assert_eq!(back.token.as_deref(), Some("ghp_test"));
    assert_eq!(back.gitlab_token.as_deref(), Some("glpat_test"));
    assert_eq!(back.gitee_token.as_deref(), Some("gitee_test"));
    assert_eq!(back.auto_poll, Some(true));
    assert_eq!(back.poll_interval_secs, Some(120));
    assert_eq!(back.auto_release, Some(true));
    assert_eq!(back.auto_release_interval_secs, Some(7200));
    assert_eq!(back.auto_release_min_commits, Some(3));
    assert_eq!(back.auto_release_close, Some(true));
    assert_eq!(back.omp_program.as_deref(), Some("C:\\Tools\\omp.exe"));
    assert_eq!(
        back.last_release_at
            .as_ref()
            .and_then(|map| map.get("object-1ve/OopsEditor")),
        Some(&1_700_000_000)
    );
    assert_eq!(
        back.repos,
        Some(vec![
            "object-1ve/OopsEditor".to_string(),
            "object-1ve/OopsLauncher".to_string()
        ])
    );
    assert_eq!(
        back.repo_dirs
            .as_ref()
            .and_then(|dirs| dirs.get("object-1ve/OopsLauncher"))
            .map(String::as_str),
        Some("D:\\repos\\OopsLauncher")
    );
    assert_eq!(
        back.repo_polling
            .as_ref()
            .and_then(|map| map.get("object-1ve/OopsLauncher")),
        Some(&false)
    );
    assert_eq!(
        back.repo_polling
            .as_ref()
            .and_then(|map| map.get("object-1ve/OopsEditor")),
        Some(&true)
    );
}

#[test]
fn repo_polling_normalizes_defaults_and_drops_removed_repos() {
    let mut saved = std::collections::HashMap::new();
    saved.insert("object-1ve/OopsLauncher".to_string(), false);
    saved.insert("removed/repo".to_string(), false);
    let repos = vec![
        "object-1ve/OopsLauncher".to_string(),
        "object-1ve/OopsEditor".to_string(),
    ];
    let polling = normalize_repo_polling(Some(saved), &repos);
    assert_eq!(polling.len(), 2);
    assert_eq!(polling.get("object-1ve/OopsLauncher"), Some(&false));
    assert_eq!(polling.get("object-1ve/OopsEditor"), Some(&true));
    assert!(!polling.contains_key("removed/repo"));

    let defaults = normalize_repo_polling(None, &repos);
    assert_eq!(defaults.len(), 2);
    assert!(defaults.values().all(|enabled| *enabled));
}

#[test]
fn repo_dirs_normalize_and_migrate_legacy_dir() {
    let mut saved = std::collections::HashMap::new();
    saved.insert(
        "https://github.com/object-1ve/OopsLauncher".to_string(),
        " D:\\oops_try\\OopsLauncher ".to_string(),
    );
    saved.insert(String::new(), "ignored".to_string());
    let dirs = normalize_repo_dirs(
        Some(saved),
        Some("D:\\oops_try\\OopsEditor"),
        "object-1ve/OopsEditor",
    );
    assert_eq!(
        dirs.get("object-1ve/OopsLauncher").map(String::as_str),
        Some("D:\\oops_try\\OopsLauncher")
    );
    assert_eq!(
        dirs.get("object-1ve/OopsEditor").map(String::as_str),
        Some("D:\\oops_try\\OopsEditor")
    );
    assert_eq!(dirs.len(), 2);

    // An existing per-repo entry wins over the legacy single field.
    let mut saved = std::collections::HashMap::new();
    saved.insert("object-1ve/OopsEditor".to_string(), "D:\\new".to_string());
    let dirs = normalize_repo_dirs(Some(saved), Some("D:\\legacy"), "object-1ve/OopsEditor");
    assert_eq!(
        dirs.get("object-1ve/OopsEditor").map(String::as_str),
        Some("D:\\new")
    );
}

#[test]
fn resolve_local_git_repo_reads_remote_url() {
    fn git(dir: &std::path::Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?} failed");
    }
    let root = std::env::temp_dir().join(format!(
        "oopshelper-local-repo-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "--quiet"]);

    let missing_remote = resolve_local_git_repo(&root.to_string_lossy()).unwrap_err();
    assert!(missing_remote.contains("未配置远程仓库"), "{missing_remote}");

    git(
        &root,
        &["remote", "add", "origin", "git@github.com:object-1ve/OopsEditor.git"],
    );
    let (repo, path) = resolve_local_git_repo(&root.to_string_lossy()).unwrap();
    assert_eq!(repo, "object-1ve/OopsEditor");
    assert_eq!(path, root);

    git(
        &root,
        &[
            "remote",
            "set-url",
            "origin",
            "ssh://git@gitlab.com/group/sub/repo.git",
        ],
    );
    let (repo, _) = resolve_local_git_repo(&root.to_string_lossy()).unwrap();
    assert_eq!(repo, "gitlab.com/group/sub/repo");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn set_repo_dir_trims_updates_and_removes_blank_entries() {
    let mut dirs = std::collections::HashMap::new();
    set_repo_dir(&mut dirs, "object-1ve/OopsEditor", " D:\\oops_try\\OopsEditor ");
    assert_eq!(
        dirs.get("object-1ve/OopsEditor").map(String::as_str),
        Some("D:\\oops_try\\OopsEditor")
    );
    set_repo_dir(&mut dirs, "object-1ve/OopsEditor", "D:\\new");
    assert_eq!(
        dirs.get("object-1ve/OopsEditor").map(String::as_str),
        Some("D:\\new")
    );
    set_repo_dir(&mut dirs, "object-1ve/OopsEditor", "   ");
    assert!(dirs.is_empty());
}

#[test]
fn repo_list_normalizes_dedupes_and_includes_current() {
    let repos = normalize_repo_list(
        vec![
            "https://github.com/object-1ve/OopsLauncher".into(),
            "object-1ve/OopsEditor/".into(),
            "object-1ve/OopsLauncher".into(),
            "https://gitlab.com/group/project".into(),
            "https://gitee.com/owner/repo".into(),
            "not a repo".into(),
        ],
        "object-1ve/OopsEditor",
    );
    assert!(repos.contains(&"gitlab.com/group/project".to_string()));
    assert!(repos.contains(&"gitee.com/owner/repo".to_string()));
    assert_eq!(
        repos,
        vec![
            "object-1ve/OopsLauncher".to_string(),
            "object-1ve/OopsEditor".to_string(),
            "gitlab.com/group/project".to_string(),
            "gitee.com/owner/repo".to_string()
        ]
    );

    let repos = normalize_repo_list(
        vec!["https://github.com/object-1ve/OopsLauncher".into()],
        "object-1ve/OopsEditor",
    );
    assert_eq!(repos[0], "object-1ve/OopsEditor");
    assert!(repos.contains(&"object-1ve/OopsLauncher".to_string()));
}

fn issue_with(id: u64, state: &str, updated_at: &str) -> Issue {
    let mut issue = sample_issue();
    issue.id = id;
    issue.number = IssueNumber::from(id);
    issue.state = state.into();
    issue.updated_at = updated_at.into();
    issue
}

#[test]
fn poll_interval_backs_off() {
    assert_eq!(poll_interval_secs(0, 60), 60);
    assert_eq!(poll_interval_secs(1, 60), 120);
    assert_eq!(poll_interval_secs(2, 60), 240);
    assert_eq!(poll_interval_secs(3, 60), 480);
    assert_eq!(poll_interval_secs(4, 60), 900);
    assert_eq!(poll_interval_secs(5, 60), 900);
    // Foreground and background share the same cadence.
    assert_eq!(poll_interval_secs(0, 600), 600);
    assert_eq!(poll_interval_secs(1, 600), 900);
}

#[test]
fn poll_interval_uses_configured_seconds_and_clamps_range() {
    assert_eq!(poll_interval_secs(0, 30), 30);
    assert_eq!(poll_interval_secs(1, 30), 60);
    assert_eq!(poll_interval_secs(0, 600), 600);
    assert_eq!(poll_interval_secs(4, 600), 900);
    assert_eq!(poll_interval_secs(4, 3600), 3600);
    assert_eq!(poll_interval_secs(0, 1), 10);
    assert_eq!(poll_interval_secs(0, 9999), 3600);
    assert_eq!(clamp_poll_interval_secs(0), 10);
    assert_eq!(clamp_poll_interval_secs(3601), 3600);
}

#[test]
fn poll_repo_due_handles_never_polled_and_backoff() {
    use std::time::Duration;
    assert!(poll_repo_due(None, 0, 60));
    assert!(!poll_repo_due(Some(Duration::from_secs(59)), 0, 60));
    assert!(poll_repo_due(Some(Duration::from_secs(60)), 0, 60));
    // No background slowdown: a 600s interval is due at 600s.
    assert!(!poll_repo_due(Some(Duration::from_secs(599)), 0, 600));
    assert!(poll_repo_due(Some(Duration::from_secs(600)), 0, 600));
    // Failures back off independently per repo.
    assert!(!poll_repo_due(Some(Duration::from_secs(60)), 1, 60));
    assert!(poll_repo_due(Some(Duration::from_secs(120)), 1, 60));
}

#[test]
fn poll_interval_input_parses_seconds_and_rejects_invalid_values() {
    assert_eq!(parse_poll_interval_secs(" 120 "), Ok(120));
    assert_eq!(parse_poll_interval_secs("10"), Ok(10));
    assert_eq!(parse_poll_interval_secs("3600"), Ok(3600));
    assert!(parse_poll_interval_secs("9").is_err());
    assert!(parse_poll_interval_secs("3601").is_err());
    assert!(parse_poll_interval_secs("").is_err());
    assert!(parse_poll_interval_secs("abc").is_err());
    assert!(parse_poll_interval_secs("1.5").is_err());
}

#[test]
fn poll_remaining_rounds_up_and_clamps_at_zero() {
    use std::time::Duration;
    assert_eq!(poll_remaining_secs(Duration::ZERO, 60), 60);
    assert_eq!(poll_remaining_secs(Duration::from_millis(1), 60), 60);
    assert_eq!(poll_remaining_secs(Duration::from_millis(1500), 60), 59);
    assert_eq!(poll_remaining_secs(Duration::from_millis(59_500), 60), 1);
    assert_eq!(poll_remaining_secs(Duration::from_secs(60), 60), 0);
    assert_eq!(poll_remaining_secs(Duration::from_secs(120), 60), 0);
    assert_eq!(poll_remaining_secs(Duration::from_secs(5), 10), 5);
}

#[test]
fn poll_countdown_labels_cover_waiting_due_and_in_flight() {
    assert_eq!(format_poll_countdown(42, false), "42 秒后");
    assert_eq!(format_poll_countdown(1, false), "1 秒后");
    assert_eq!(format_poll_countdown(0, false), "即将拉取");
    assert_eq!(format_poll_countdown(42, true), "正在拉取…");
}

#[test]
fn rate_limit_errors_are_classified() {
    assert!(is_rate_limit_error("GitHub API 403：API rate limit exceeded"));
    assert!(is_rate_limit_error("GitLab API 429：Too Many Requests"));
    assert!(is_rate_limit_error("可能触发了 GitHub 未认证限流"));
    assert!(!is_rate_limit_error("网络请求失败：connection refused"));
}

#[test]
fn sync_run_issue_states_marks_absent_open_runs_closed_on_complete_fetch() {
    use super::runs::sync_run_issue_states;
    use std::path::PathBuf;

    let key = |number: u64| ("o/r".to_string(), IssueNumber::from(number));
    let mut runs = HashMap::new();
    let mut paused =
        RunEntry::queued(issue_with(1, "open", "2026-01-02T00:00:00Z"), PathBuf::from("D:/repo"));
    paused.status = RunStatus::Paused;
    runs.insert(key(1), paused);
    let mut stopped =
        RunEntry::queued(issue_with(2, "open", "2026-01-02T00:00:00Z"), PathBuf::from("D:/repo"));
    stopped.status = RunStatus::Stopped;
    runs.insert(key(2), stopped);
    let mut other =
        RunEntry::queued(issue_with(3, "open", "2026-01-02T00:00:00Z"), PathBuf::from("D:/repo"));
    other.status = RunStatus::Paused;
    runs.insert(("o/other".to_string(), IssueNumber::from(3)), other);

    // Incremental (incomplete) fetch updates present issues but does not mark
    // absent ones closed.
    let fresh = vec![issue_with(1, "open", "2026-01-03T00:00:00Z")];
    assert!(sync_run_issue_states(&mut runs, "o/r", &fresh, false));
    assert_eq!(
        runs.get(&key(1)).unwrap().issue.updated_at,
        "2026-01-03T00:00:00Z"
    );
    assert_eq!(runs.get(&key(2)).unwrap().issue.state, "open");
    assert!(!sync_run_issue_states(&mut runs, "o/r", &fresh, false));

    // Complete open list: #2 disappeared, so its stopped run is marked closed.
    assert!(sync_run_issue_states(&mut runs, "o/r", &fresh, true));
    assert_eq!(runs.get(&key(2)).unwrap().issue.state, "closed");
    assert_eq!(
        runs.get(&("o/other".to_string(), IssueNumber::from(3)))
            .unwrap()
            .issue
            .state,
        "open"
    );
    assert!(!sync_run_issue_states(&mut runs, "o/r", &fresh, true));

    // Explicitly closed issue from a closed/all fetch updates the snapshot.
    let closed = vec![issue_with(1, "closed", "2026-01-04T00:00:00Z")];
    assert!(sync_run_issue_states(&mut runs, "o/r", &closed, false));
    assert_eq!(runs.get(&key(1)).unwrap().issue.state, "closed");
}

#[test]
fn merge_poll_issues_upserts_filters_and_sorts() {
    let mut open = vec![
        issue_with(1, "open", "2026-01-02T00:00:00Z"),
        issue_with(2, "open", "2026-01-02T01:00:00Z"),
    ];
    let updated_closed = issue_with(2, "closed", "2026-01-02T02:00:00Z");
    let created = issue_with(3, "open", "2026-01-02T03:00:00Z");
    merge_poll_issues(
        &mut open,
        vec![updated_closed.clone(), created.clone()],
        "open",
    );
    assert_eq!(open.iter().map(|issue| issue.id).collect::<Vec<_>>(), vec![3, 1]);

    let mut all = vec![
        issue_with(1, "open", "2026-01-02T00:00:00Z"),
        issue_with(2, "open", "2026-01-02T01:00:00Z"),
    ];
    merge_poll_issues(&mut all, vec![updated_closed, created], "all");
    assert_eq!(all.iter().map(|issue| issue.id).collect::<Vec<_>>(), vec![3, 2, 1]);
    assert_eq!(all[1].state, "closed");
}

#[test]
fn paused_and_stopped_runs_are_resumable() {
    use super::runs::is_resumable;
    assert!(is_resumable(RunStatus::Paused));
    assert!(is_resumable(RunStatus::Stopped));
    assert!(!is_resumable(RunStatus::Queued));
    assert!(!is_resumable(RunStatus::Running));
    assert!(!is_resumable(RunStatus::Done));
    assert!(!is_resumable(RunStatus::Failed));
}

#[test]
fn issue_numbers_order_numerically_with_alphanumeric_last() {
    let mut numbers = vec![
        IssueNumber::from("10"),
        IssueNumber::from("I2"),
        IssueNumber::from("2"),
        IssueNumber::from("1"),
        IssueNumber::from("I10"),
        IssueNumber::from(12u64),
    ];
    numbers.sort();
    assert_eq!(
        numbers.iter().map(IssueNumber::as_str).collect::<Vec<_>>(),
        vec!["1", "2", "10", "12", "I10", "I2"]
    );
}

#[test]
fn pending_open_issues_filters_closed_and_existing_runs_and_sorts() {
    use super::runs::pending_open_issues;
    let mut issues = vec![
        issue_with(10, "open", "2026-01-02T00:00:00Z"),
        issue_with(2, "closed", "2026-01-02T00:00:00Z"),
        issue_with(3, "open", "2026-01-02T00:00:00Z"),
        issue_with(1, "open", "2026-01-02T00:00:00Z"),
    ];
    issues.push(issue_with(7, "open", "2026-01-02T00:00:00Z"));
    let pending = pending_open_issues(&issues, |number| number.as_str() == "3");
    assert_eq!(
        pending
            .iter()
            .map(|issue| issue.number.as_str())
            .collect::<Vec<_>>(),
        vec!["1", "7", "10"]
    );
}

#[test]
fn prune_queued_runs_drops_closed_and_missing_issues() {
    use super::runs::prune_queued_runs;
    use std::collections::VecDeque;
    use std::path::PathBuf;

    let key = |number: u64| ("o/r".to_string(), IssueNumber::from(number));
    let mut runs = HashMap::new();
    let mut queue = VecDeque::new();
    for number in [1, 2, 3, 4] {
        runs.insert(
            key(number),
            RunEntry::queued(
                issue_with(number, "open", "2026-01-02T00:00:00Z"),
                PathBuf::from("D:/repo"),
            ),
        );
        queue.push_back(key(number));
    }
    // Paused runs are resumable sessions, not auto-dispatch candidates.
    runs.get_mut(&key(4)).unwrap().status = RunStatus::Paused;
    queue.retain(|queued| queued != &key(4));

    // Incremental update: only #2 is explicitly reported closed.
    let fresh = vec![
        issue_with(2, "closed", "2026-01-03T00:00:00Z"),
        issue_with(1, "open", "2026-01-03T00:00:00Z"),
    ];
    assert_eq!(
        prune_queued_runs(&mut runs, &mut queue, "o/r", &fresh, false),
        1
    );
    assert!(!runs.contains_key(&key(2)));
    assert!(!queue.contains(&key(2)));
    assert_eq!(
        runs.get(&key(1)).unwrap().issue.updated_at,
        "2026-01-03T00:00:00Z"
    );

    // Complete open list: #3 disappeared (closed), #1 stays, paused #4 untouched.
    let complete = vec![issue_with(1, "open", "2026-01-04T00:00:00Z")];
    assert_eq!(
        prune_queued_runs(&mut runs, &mut queue, "o/r", &complete, true),
        1
    );
    assert!(runs.contains_key(&key(1)));
    assert!(!runs.contains_key(&key(3)));
    assert!(runs.contains_key(&key(4)));
    assert_eq!(queue, VecDeque::from([key(1)]));
}

#[test]
fn auto_dispatch_queue_keeps_smaller_issue_ids_first() {
    use super::runs::enqueue_ordered;
    let mut queue = std::collections::VecDeque::new();
    enqueue_ordered(&mut queue, ("o/r".into(), IssueNumber::from(10)));
    enqueue_ordered(&mut queue, ("o/r".into(), IssueNumber::from(2)));
    enqueue_ordered(&mut queue, ("o/r".into(), IssueNumber::from(3)));
    enqueue_ordered(&mut queue, ("o/r".into(), IssueNumber::from(1)));
    enqueue_ordered(&mut queue, ("o/other".into(), IssueNumber::from(5)));
    enqueue_ordered(&mut queue, ("o/r".into(), IssueNumber::from(20)));
    let ordered: Vec<(String, String)> = queue
        .into_iter()
        .map(|(repo, number)| (repo, number.to_string()))
        .collect();
    assert_eq!(
        ordered,
        vec![
            ("o/r".to_string(), "1".to_string()),
            ("o/r".to_string(), "2".to_string()),
            ("o/r".to_string(), "3".to_string()),
            ("o/r".to_string(), "10".to_string()),
            ("o/other".to_string(), "5".to_string()),
            ("o/r".to_string(), "20".to_string()),
        ]
    );
}

#[test]
fn auto_release_inputs_parse_and_clamp() {
    assert_eq!(parse_release_interval_secs(" 120 "), Ok(120));
    assert_eq!(parse_release_interval_secs("0"), Ok(0));
    assert_eq!(
        parse_release_interval_secs(&AUTO_RELEASE_INTERVAL_MIN_SECS.to_string()),
        Ok(AUTO_RELEASE_INTERVAL_MIN_SECS)
    );
    assert_eq!(
        parse_release_interval_secs(&AUTO_RELEASE_INTERVAL_MAX_SECS.to_string()),
        Ok(AUTO_RELEASE_INTERVAL_MAX_SECS)
    );
    assert!(parse_release_interval_secs("59").is_err());
    assert!(parse_release_interval_secs("2592001").is_err());
    assert!(parse_release_interval_secs("").is_err());
    assert!(parse_release_interval_secs("-1").is_err());

    assert_eq!(parse_release_min_commits("0"), Ok(0));
    assert_eq!(parse_release_min_commits("3"), Ok(3));
    assert_eq!(
        parse_release_min_commits(&AUTO_RELEASE_COMMITS_MAX.to_string()),
        Ok(AUTO_RELEASE_COMMITS_MAX)
    );
    assert!(parse_release_min_commits("1001").is_err());
    assert!(parse_release_min_commits("").is_err());
    assert!(parse_release_min_commits("abc").is_err());

    assert_eq!(normalize_release_interval_secs(0), 0);
    assert_eq!(
        normalize_release_interval_secs(1),
        AUTO_RELEASE_INTERVAL_MIN_SECS
    );
    assert_eq!(
        normalize_release_interval_secs(u64::MAX),
        AUTO_RELEASE_INTERVAL_MAX_SECS
    );
    assert_eq!(normalize_release_min_commits(5000), AUTO_RELEASE_COMMITS_MAX);
}

#[test]
fn auto_release_trigger_uses_interval_or_commit_count() {
    // Disabled or nothing to publish never triggers.
    assert_eq!(release_trigger(false, 5, None, 10_000, 60, 1), None);
    assert_eq!(release_trigger(true, 0, None, 10_000, 60, 1), None);

    // Commit threshold triggers immediately.
    assert_eq!(
        release_trigger(true, 3, Some(9_990), 10_000, 3600, 3),
        Some(ReleaseTrigger::Commits)
    );
    // Below the commit threshold: interval triggers once elapsed.
    assert_eq!(
        release_trigger(true, 2, Some(9_990), 10_000, 3600, 3),
        None
    );
    assert_eq!(
        release_trigger(true, 2, Some(10_000 - 3600), 10_000, 3600, 3),
        Some(ReleaseTrigger::Interval)
    );
    // No release history counts as interval-due.
    assert_eq!(
        release_trigger(true, 1, None, 10_000, 3600, 3),
        Some(ReleaseTrigger::Interval)
    );
    // Zero disables each condition independently.
    assert_eq!(release_trigger(true, 1, Some(9_999), 10_000, 0, 3), None);
    assert_eq!(
        release_trigger(true, 1, Some(6_400), 10_000, 3600, 0),
        Some(ReleaseTrigger::Interval)
    );
    assert_eq!(release_trigger(true, 1, Some(10_000), 10_000, 0, 0), None);

    assert_eq!(
        release_interval_remaining_secs(Some(9_000), 10_000, 3600),
        Some(2600)
    );
    assert_eq!(
        release_interval_remaining_secs(Some(1_000), 10_000, 3600),
        Some(0)
    );
    assert_eq!(release_interval_remaining_secs(None, 10_000, 3600), Some(0));
    assert_eq!(release_interval_remaining_secs(None, 10_000, 0), None);
}

#[test]
fn omp_program_input_accepts_empty_command_and_existing_path() {
    assert_eq!(parse_omp_program_input("   "), Ok(String::new()));
    assert_eq!(parse_omp_program_input(" omp "), Ok("omp".to_string()));
    assert_eq!(parse_omp_program_input("\"omp\""), Ok("omp".to_string()));
    assert!(parse_omp_program_input("D:\\definitely-missing-omp.exe").is_err());

    let file = std::env::temp_dir().join(format!(
        "oopshelper-omp-test-{}.exe",
        std::process::id()
    ));
    std::fs::write(&file, b"fake").unwrap();
    let quoted = format!("\"{}\"", file.to_string_lossy());
    assert_eq!(
        parse_omp_program_input(&quoted),
        Ok(file.to_string_lossy().into_owned())
    );
    let _ = std::fs::remove_file(&file);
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
