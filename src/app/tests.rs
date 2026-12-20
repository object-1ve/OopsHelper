use super::persistence::{parse_persisted_runs, validate_local_repo};
use super::widgets::{issue_matches, readable_label_color, short_date, tail_lines};
use super::*;
use crate::github::{Issue, Label, User};
use crate::omp::RunStatus;

fn sample_issue() -> Issue {
    Issue {
        id: 1,
        number: 42,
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
    assert_eq!(
        running.log_path.as_deref(),
        Some(std::path::Path::new("D:/logs/r.log"))
    );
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
fn config_roundtrips_saved_token_and_keeps_old_configs() {
    let old: SavedConfig =
        serde_json::from_str(r#"{"repo":"o/r","auto_dispatch":false}"#).unwrap();
    assert_eq!(old.token, None);

    let config = SavedConfig {
        token: Some("ghp_test".into()),
        ..Default::default()
    };
    let text = serde_json::to_string(&config).unwrap();
    let back: SavedConfig = serde_json::from_str(&text).unwrap();
    assert_eq!(back.token.as_deref(), Some("ghp_test"));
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
